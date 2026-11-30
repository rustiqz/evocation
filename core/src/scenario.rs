//! A scenario is everything that will happen *to* the cluster, as plain data.
//! Shrinking works by deleting items from it and running again.

use crate::id::{ClientId, NodeId};
use crate::net::NetConfig;
use crate::rng::{self, Domain};
use crate::time::{Duration, Time};
use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};

/// Something bad. Each fault carries its own end, so deleting it deletes all of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Fault {
    /// Kill a node, then restart it. Ignored if it is already down.
    Crash { node: NodeId, down_for: Duration },
    /// Crash a node, erase its whole disk (durable data and pending writes),
    /// then restart it after `down_for` under the same identity: a replaced
    /// disk or a wiped data directory. Raft assumes this never happens, so
    /// correct servers may break. Ignored if the node is already down.
    /// `with_random_faults` never generates it.
    Amnesia { node: NodeId, down_for: Duration },
    /// For `duration`, the node's disk lies: `fsync` returns as usual but saves
    /// nothing, so the writes stay pending and a crash can lose them (the 2018
    /// Postgres "fsyncgate"). The next honest `fsync` saves them. Ignored if
    /// the node is down. `with_random_faults` never generates it.
    LyingDisk { node: NodeId, duration: Duration },
    /// Copy the node's durable disk state, as a backup or VM snapshot would.
    /// Nothing else happens and the node does not notice. Works on a down
    /// node too (its disk is still there). Never randomly generated.
    DiskSnapshot { node: NodeId },
    /// Restore the node from its last `DiskSnapshot`: crash it as `Crash`
    /// does, replace its durable state with the snapshot, restart it after
    /// `down_for` under the same identity. Ignored without a snapshot or if
    /// the node is down. Never randomly generated.
    Rollback { node: NodeId, down_for: Duration },
    /// Fail-slow hardware (a dying disk, a bad network card): for `duration`,
    /// every message to or from the node takes `factor` times its normal
    /// delay. The node stays up and notices nothing else. A `factor` of 0 is
    /// ignored, and so is a node that does not exist. Never randomly
    /// generated.
    SlowNode {
        node: NodeId,
        duration: Duration,
        factor: u32,
    },
    /// Freeze a node (think GC pause). Its events wait. Ignored if down or paused.
    Pause { node: NodeId, duration: Duration },
    /// Cut `group` off from all other nodes, in both directions.
    Partition {
        group: Vec<NodeId>,
        duration: Duration,
    },
    /// Cut one direction of one link.
    CutLink {
        from: NodeId,
        to: NodeId,
        duration: Duration,
    },
    /// Make a node's clock jump and/or run fast or slow, permanently.
    ClockSkew {
        node: NodeId,
        jump_us: i64,
        rate_ppm: u32,
    },
    /// Temporarily replace the network behaviour (a "storm").
    SetNet {
        config: NetConfig,
        duration: Duration,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimedFault {
    pub at: Time,
    pub fault: Fault,
}

/// One request a client will send.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientOp<R> {
    pub at: Time,
    pub client: ClientId,
    pub node: NodeId,
    pub request: R,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scenario<R> {
    pub seed: u64,
    pub nodes: u32,
    /// The run ends at this virtual time.
    pub deadline: Time,
    /// Livelock guard: stop after this many events.
    pub max_events: u64,
    pub net: NetConfig,
    /// On crash, keep a random prefix of unsynced writes instead of none.
    pub torn_writes: bool,
    pub faults: Vec<TimedFault>,
    pub ops: Vec<ClientOp<R>>,
}

impl<R> Scenario<R> {
    /// A quiet scenario: no faults, no client operations.
    pub fn new(seed: u64, nodes: u32, deadline: Time) -> Self {
        Scenario {
            seed,
            nodes,
            deadline,
            max_events: 100_000,
            net: NetConfig::default(),
            torn_writes: false,
            faults: Vec::new(),
            ops: Vec::new(),
        }
    }

    /// Add `count` random faults derived from the seed, in time order.
    /// Never `Amnesia` or `LyingDisk`: a scenario must opt in to those
    /// explicitly.
    pub fn with_random_faults(self, count: u32) -> Self {
        self.add_random_faults(count, None)
    }

    /// Swarm testing (Groce et al., 2012): like [`Self::with_random_faults`],
    /// but the seed also picks which fault kinds are on and how many faults
    /// there are ([`Swarm::of`]). A run that is not drowned in every kind of
    /// fault at once reaches some bugs far more often. Uses only the `Swarm`
    /// random domain, so no other draw changes.
    pub fn with_swarm_faults(self) -> Self {
        let swarm = Swarm::of(self.seed, self.nodes);
        self.add_random_faults(swarm.count, Some(&swarm.kinds))
    }

    /// Fault `i` comes from its own stream: `(Scenario, i, 0)` normally, or
    /// `(Swarm, i, 1)` with a swarm's `kinds`, from which its kind is drawn.
    fn add_random_faults(mut self, count: u32, kinds: Option<&[FaultKind]>) -> Self {
        assert!(self.nodes > 0, "a cluster needs at least one node");
        for i in 0..count {
            let mut r = match kinds {
                None => rng::stream(self.seed, Domain::Scenario, i as u64, 0),
                Some(_) => rng::stream(self.seed, Domain::Swarm, i as u64, 1),
            };
            let at = Time(rng::between(&mut r, 0, self.deadline.0));
            let node = NodeId(rng::between(&mut r, 0, self.nodes as u64 - 1) as u32);
            // Between 10 ms and 2 s: long enough to expire timeouts and leases.
            let duration = Duration(rng::between(&mut r, 10_000, 2_000_000));
            let kind = match kinds {
                None => match rng::between(&mut r, 0, 5) {
                    0 => FaultKind::Crash,
                    1 => FaultKind::Pause,
                    2 => FaultKind::Partition,
                    // A link needs two different nodes. With one node the
                    // fault falls through to a network storm.
                    3 if self.nodes > 1 => FaultKind::CutLink,
                    4 => FaultKind::ClockSkew,
                    _ => FaultKind::SetNet,
                },
                Some(kinds) => kinds[rng::between(&mut r, 0, kinds.len() as u64 - 1) as usize],
            };
            let fault = self.random_fault(&mut r, kind, node, duration);
            self.faults.push(TimedFault { at, fault });
        }
        self.faults.sort_by_key(|f| f.at); // stable: ties keep generation order
        self
    }

    /// The rest of one random fault of `kind`, drawn from `r`.
    fn random_fault(
        &self,
        r: &mut ChaCha8Rng,
        kind: FaultKind,
        node: NodeId,
        duration: Duration,
    ) -> Fault {
        match kind {
            FaultKind::Crash => Fault::Crash {
                node,
                down_for: duration,
            },
            FaultKind::Pause => Fault::Pause { node, duration },
            FaultKind::Partition => {
                // Each other node joins this node's side with a coin flip.
                let group = (0..self.nodes)
                    .map(NodeId)
                    .filter(|&n| n == node || rng::chance(r, 300_000))
                    .collect();
                Fault::Partition { group, duration }
            }
            FaultKind::CutLink => {
                // Step 1..n-1 places along the ring, so `to` is never `node`.
                let step = rng::between(r, 1, self.nodes as u64 - 1) as u32;
                let to = NodeId((node.0 + step) % self.nodes);
                Fault::CutLink {
                    from: node,
                    to,
                    duration,
                }
            }
            FaultKind::ClockSkew => Fault::ClockSkew {
                node,
                jump_us: rng::between(r, 0, 1_000_000) as i64 - 500_000,
                rate_ppm: rng::between(r, 800_000, 1_200_000) as u32,
            },
            FaultKind::SetNet => Fault::SetNet {
                config: NetConfig {
                    delay_max: Duration(self.net.delay_max.0.saturating_mul(10)),
                    drop_ppm: 200_000,
                    dup_ppm: 100_000,
                    ..self.net
                },
                duration,
            },
        }
    }
}

/// The six fault kinds the random generators draw from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FaultKind {
    Crash,
    Pause,
    Partition,
    CutLink,
    ClockSkew,
    SetNet,
}

impl FaultKind {
    pub const ALL: [FaultKind; 6] = [
        FaultKind::Crash,
        FaultKind::Pause,
        FaultKind::Partition,
        FaultKind::CutLink,
        FaultKind::ClockSkew,
        FaultKind::SetNet,
    ];
}

impl Fault {
    /// The kind, for faults the random generators can produce; `None` for
    /// `Amnesia`, `LyingDisk`, `DiskSnapshot`, `Rollback` and `SlowNode`,
    /// which an app adds explicitly.
    pub fn random_kind(&self) -> Option<FaultKind> {
        match self {
            Fault::Crash { .. } => Some(FaultKind::Crash),
            Fault::Pause { .. } => Some(FaultKind::Pause),
            Fault::Partition { .. } => Some(FaultKind::Partition),
            Fault::CutLink { .. } => Some(FaultKind::CutLink),
            Fault::ClockSkew { .. } => Some(FaultKind::ClockSkew),
            Fault::SetNet { .. } => Some(FaultKind::SetNet),
            Fault::Amnesia { .. }
            | Fault::LyingDisk { .. }
            | Fault::DiskSnapshot { .. }
            | Fault::Rollback { .. }
            | Fault::SlowNode { .. } => None,
        }
    }
}

/// Fault counts a swarm seed picks from.
pub const SWARM_COUNTS: [u32; 4] = [6, 12, 24, 48];

/// What one swarm seed turns on: a non-empty subset of the fault kinds and a
/// fault count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Swarm {
    /// In [`FaultKind::ALL`] order.
    pub kinds: Vec<FaultKind>,
    pub count: u32,
}

impl Swarm {
    /// Drawn from stream `(Swarm, 0, 0)`. Every non-empty subset of the usable
    /// kinds is equally likely (`CutLink` needs two nodes), and so is every
    /// count in [`SWARM_COUNTS`].
    pub fn of(seed: u64, nodes: u32) -> Swarm {
        let usable: Vec<FaultKind> = FaultKind::ALL
            .into_iter()
            .filter(|&k| k != FaultKind::CutLink || nodes > 1)
            .collect();
        let mut r = rng::stream(seed, Domain::Swarm, 0, 0);
        // One bit per usable kind; zero (nothing on) is never drawn.
        let mask = rng::between(&mut r, 1, (1 << usable.len()) - 1);
        let kinds = usable
            .into_iter()
            .enumerate()
            .filter(|&(bit, _)| mask & (1 << bit) != 0)
            .map(|(_, kind)| kind)
            .collect();
        let count = SWARM_COUNTS[rng::between(&mut r, 0, SWARM_COUNTS.len() as u64 - 1) as usize];
        Swarm { kinds, count }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_swarm_is_deterministic_and_uses_only_the_kinds_it_picked() {
        let mut subsets = std::collections::BTreeSet::new();
        let mut counts = std::collections::BTreeSet::new();
        for seed in 0..500 {
            let swarm = Swarm::of(seed, 5);
            assert!(!swarm.kinds.is_empty());
            assert!(SWARM_COUNTS.contains(&swarm.count));
            let s = Scenario::<()>::new(seed, 5, Time(10_000_000)).with_swarm_faults();
            let again = Scenario::<()>::new(seed, 5, Time(10_000_000)).with_swarm_faults();
            assert_eq!(s, again, "seed {seed}");
            assert_eq!(s.faults.len() as u32, swarm.count);
            for f in &s.faults {
                let kind = f.fault.random_kind().unwrap();
                assert!(swarm.kinds.contains(&kind), "seed {seed}: {f:?}");
            }
            subsets.insert(swarm.kinds);
            counts.insert(swarm.count);
        }
        // Seeds really vary the mix: all 63 subsets and all 4 counts occur.
        assert_eq!(subsets.len(), 63);
        assert_eq!(counts.len(), SWARM_COUNTS.len());
    }

    #[test]
    fn a_one_node_swarm_never_cuts_a_link() {
        for seed in 0..200 {
            assert!(!Swarm::of(seed, 1).kinds.contains(&FaultKind::CutLink));
            let s = Scenario::<()>::new(seed, 1, Time(10_000_000)).with_swarm_faults();
            assert!(
                s.faults
                    .iter()
                    .all(|f| f.fault.random_kind() != Some(FaultKind::CutLink))
            );
        }
    }

    #[test]
    fn random_cut_links_connect_two_different_nodes() {
        for nodes in 1..=4 {
            for seed in 0..50 {
                let s = Scenario::<()>::new(seed, nodes, Time(10_000_000)).with_random_faults(20);
                for f in &s.faults {
                    if let Fault::CutLink { from, to, .. } = f.fault {
                        assert_ne!(from, to, "seed {seed}, {nodes} nodes");
                    }
                }
            }
        }
    }
}
