//! A scenario is everything that will happen *to* the cluster, as plain data.
//! Shrinking works by deleting items from it and running again.

use crate::id::{ClientId, NodeId};
use crate::net::NetConfig;
use crate::rng::{self, Domain};
use crate::time::{Duration, Time};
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
    /// Never `Amnesia`: a scenario must opt in to that fault explicitly.
    pub fn with_random_faults(mut self, count: u32) -> Self {
        assert!(self.nodes > 0, "a cluster needs at least one node");
        for i in 0..count {
            let mut r = rng::stream(self.seed, Domain::Scenario, i as u64, 0);
            let at = Time(rng::between(&mut r, 0, self.deadline.0));
            let node = NodeId(rng::between(&mut r, 0, self.nodes as u64 - 1) as u32);
            // Between 10 ms and 2 s: long enough to expire timeouts and leases.
            let duration = Duration(rng::between(&mut r, 10_000, 2_000_000));
            let fault = match rng::between(&mut r, 0, 5) {
                0 => Fault::Crash {
                    node,
                    down_for: duration,
                },
                1 => Fault::Pause { node, duration },
                2 => {
                    // Each other node joins this node's side with a coin flip.
                    let group = (0..self.nodes)
                        .map(NodeId)
                        .filter(|&n| n == node || rng::chance(&mut r, 300_000))
                        .collect();
                    Fault::Partition { group, duration }
                }
                // A link needs two different nodes. With one node this arm is
                // skipped and the fault falls through to a network storm.
                3 if self.nodes > 1 => {
                    // Step 1..n-1 places along the ring, so `to` is never `node`.
                    let step = rng::between(&mut r, 1, self.nodes as u64 - 1) as u32;
                    let to = NodeId((node.0 + step) % self.nodes);
                    Fault::CutLink {
                        from: node,
                        to,
                        duration,
                    }
                }
                4 => Fault::ClockSkew {
                    node,
                    jump_us: rng::between(&mut r, 0, 1_000_000) as i64 - 500_000,
                    rate_ppm: rng::between(&mut r, 800_000, 1_200_000) as u32,
                },
                _ => Fault::SetNet {
                    config: NetConfig {
                        delay_max: Duration(self.net.delay_max.0.saturating_mul(10)),
                        drop_ppm: 200_000,
                        dup_ppm: 100_000,
                        ..self.net
                    },
                    duration,
                },
            };
            self.faults.push(TimedFault { at, fault });
        }
        self.faults.sort_by_key(|f| f.at); // stable: ties keep generation order
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
