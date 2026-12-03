//! Raft replicated key-value store (milestone M4).
//!
//! Five servers keep a replicated log of client commands. One of them is the
//! **leader**: it accepts commands, appends them to its log and copies them to
//! the others. Once a majority has stored an entry of the leader's current
//! term, the entry is **committed** and every server applies it, in log order,
//! to its own key-value map. If the leader goes quiet, a follower's election
//! timer fires and it asks the others to vote for it in a new **term**.
//!
//! - [`node`]: one server (election, replication, persistence, the KV map).
//! - [`invariants`]: the four Raft safety properties, checked after every event.
//! - [`linearizability`]: the clients' view, checked once at the end of a run.
//!
//! Clients are scenario operations sent to a random server. A server that is
//! not the leader answers `NotLeader`; the client does not retry, so many
//! operations end that way. That is fine: what matters is that nothing a
//! client was told is ever contradicted.

pub mod invariants;
pub mod linearizability;
mod node;
#[cfg(test)]
mod tests;

use evocation_core::rng::{self, Domain};
use evocation_core::{
    AppSpec, ClientId, ClientOp, Duration, Event, Failure, Fault, NodeId, Outcome, RequestId,
    RunReport, Scenario, Simulation, Time, TimedFault,
};
pub use node::RaftNode;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

// ----- what travels over the network -----

/// A client command.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    Get {
        key: String,
    },
    Put {
        key: String,
        value: String,
    },
    /// Set `key` to `new` only if its current value is `expected`
    /// (`None`: the key must be absent).
    Cas {
        key: String,
        expected: Option<String>,
        new: String,
    },
}

/// The answer to a client command.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Response {
    /// The value read by a `Get` (`None`: the key is absent).
    Value(Option<String>),
    /// A `Put`, or a `Cas` that matched.
    Ok,
    /// A `Cas` that did not match, with the value it found.
    CasFailed { current: Option<String> },
    /// This server is not the leader and did **not** append the command.
    /// `hint` is the leader it last heard from, if any.
    NotLeader { hint: Option<NodeId> },
}

/// What a log entry asks the state machine to do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Command {
    /// Appended by every new leader, so it can commit entries of its own term.
    Noop,
    Client {
        id: RequestId,
        request: Request,
    },
}

/// One log entry. Log indexes start at 1; index `i` is `log[i - 1]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The term of the leader that created it.
    pub term: u64,
    pub command: Command,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Msg {
    /// Candidate to all: vote for me in `term`. `last_index` and `last_term`
    /// describe its log, so voters can refuse a candidate that is behind.
    RequestVote {
        term: u64,
        last_index: u64,
        last_term: u64,
    },
    Vote {
        term: u64,
        granted: bool,
    },
    /// Leader to follower: entries after `prev_index`, which must hold an entry
    /// of `prev_term`. Empty `entries` is a heartbeat.
    AppendEntries {
        term: u64,
        prev_index: u64,
        prev_term: u64,
        entries: Vec<Entry>,
        commit: u64,
        /// With `lease_reads`: the heartbeat round this message belongs to,
        /// echoed in the reply. Left out of the JSON when `None`, so every
        /// other variant sends exactly what it sent before.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        round: Option<u64>,
    },
    /// Follower to leader. On success, `matched` is the last index the
    /// follower now holds in agreement with the leader.
    Appended {
        term: u64,
        success: bool,
        matched: u64,
        /// The `round` of the AppendEntries this answers (see above).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        round: Option<u64>,
    },
}

impl Msg {
    fn term(&self) -> u64 {
        match *self {
            Msg::RequestVote { term, .. }
            | Msg::Vote { term, .. }
            | Msg::AppendEntries { term, .. }
            | Msg::Appended { term, .. } => term,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Timer {
    /// No word from a leader: start an election.
    Election,
    /// Leader: time to send heartbeats (and any missing entries).
    Heartbeat,
}

// ----- deliberate bugs, for tests -----

/// Each flag breaks one rule of Raft. All are off in the `correct` variant;
/// tests turn them on to prove that the invariants and checks would notice.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Bugs {
    /// Grant a vote even after voting for someone else in the same term.
    pub vote_twice: bool,
    /// Grant a vote without checking that the candidate's log is up to date.
    pub skip_vote_log_check: bool,
    /// Accept entries without checking the entry at `prev_index`.
    pub skip_prev_check: bool,
    /// Apply entries to the KV map as soon as they arrive, before commit.
    pub apply_uncommitted: bool,
    /// Write state to disk but never fsync it.
    pub skip_fsync: bool,
    /// On restart, reload term and log but forget whom we voted for.
    pub forget_vote_on_restart: bool,
    /// Follower: commit up to `min(leader commit, our last index)` instead of
    /// the last index the leader vouched for, which can commit stale entries.
    pub commit_unvouched: bool,
    /// Leader: act on `Appended` replies from older terms too.
    pub accept_stale_appended: bool,
    /// Keep our vote when we adopt a newer term (a liveness bug: we can never
    /// vote again, so elections may stall forever; safety is unaffected).
    pub keep_vote_on_new_term: bool,
    /// A server that believes it is leader answers a `Get` at once from its
    /// own applied map, without appending it to the log. The logs stay
    /// correct, so the four invariants cannot see it; only the clients can.
    /// Shipped as variant `stale-reads`.
    pub stale_reads: bool,
    /// Lease-based reads (Raft dissertation, section 6.4.1). A leader whose
    /// heartbeat round was acknowledged by a majority holds a lease, timed on
    /// its own clock, and answers a `Get` from its applied map while it
    /// holds. Followers refuse votes for a minimum election timeout after
    /// hearing from a leader, so no rival can win during the lease. Correct
    /// only while clocks drift less than `MAX_DRIFT`; the `ClockSkew` faults
    /// break that assumption. Shipped as variant `lease-reads`.
    pub lease_reads: bool,
    /// Leader: commit an entry of an older term as soon as a majority stores
    /// it, the mistake of the Raft paper's Figure 8 (section 5.4.2). A later
    /// leader can still overwrite such an entry. Random seeds almost never
    /// hit the schedule; `scenarios/figure-8.json` builds it by hand.
    /// Shipped as variant `figure-8`.
    pub commit_old_terms_by_count: bool,
}

// ----- the AppSpec front door -----

/// Five servers: a majority survives two failures.
const NODES: u32 = 5;
/// Ten seconds of virtual time per run.
const DEADLINE: Time = Time(10_000_000);
/// Random faults per scenario (same generator as the lock service).
const FAULTS: u32 = 12;
/// Random client operations per scenario.
const OPS: u64 = 100;
/// Clients issuing them.
const CLIENTS: u64 = 4;
/// A few keys, so operations collide.
const KEYS: [&str; 3] = ["a", "b", "c"];
/// A `Cas` expects one of this many most recent values written to its key
/// (or absence, if nothing was written yet).
const CAS_LOOKBACK: u64 = 3;

/// Limits that keep hostile scenario files cheap.
const MAX_NODES: u32 = 16;
const MAX_EVENTS: u64 = 200_000;

/// `correct` first: it is the default.
const VARIANTS: [&str; 7] = [
    "correct",
    STALE_READS,
    AMNESIA,
    LYING_FSYNC,
    FIGURE_8,
    ROLLBACK,
    LEASE_READS,
];
const STALE_READS: &str = "stale-reads";
/// Correct servers, plus faults that wipe a server's disk.
const AMNESIA: &str = "amnesia";
/// Amnesia faults added to the normal scenario in variant `amnesia`.
const AMNESIA_FAULTS: u64 = 6;
/// Correct servers, plus disks that confirm an fsync without saving.
const LYING_FSYNC: &str = "lying-fsync";
/// Lying-disk windows (each with its power cut) in variant `lying-fsync`.
const LYING_WINDOWS: u64 = 8;
/// Leaders commit entries of older terms by counting copies.
const FIGURE_8: &str = "figure-8";
/// Leaders answer reads from a clock-timed lease (`lease_reads`).
const LEASE_READS: &str = "lease-reads";
/// Correct servers, restored now and then from an old snapshot of their disk.
const ROLLBACK: &str = "rollback";
/// Snapshot-and-rollback pairs in variant `rollback`.
const ROLLBACK_PAIRS: u64 = 12;
/// Time from a snapshot to its rollback, in microseconds.
const ROLLBACK_GAP: (u64, u64) = (1_000_000, 5_000_000);

/// A scenario for `seed`: five servers, torn writes, 12 random faults and 100
/// random client operations over ten seconds.
///
/// Every random draw has its own stream, keyed `(i, k)` in the scenario
/// domain: fault `i` uses `(i, 0)`, op `i` uses `(i, 1)`, the `Cas` look-back
/// of op `i` uses `(i, 2)`, Amnesia fault `i` (see [`with_amnesia`]) uses
/// `(i, 3)`, lying-disk window `i` (see [`with_lying_disks`]) uses `(i, 4)`
/// snapshot-and-rollback pair `i` (see [`with_rollbacks`]) uses `(i, 5)`
/// and, in the fail-slow test only, slow window `i` uses `(i, 6)`. So no stream is shared and adding one kind of item leaves the
/// others unchanged. Swarm mode draws its random faults from the separate
/// `Swarm` domain instead (see [`scenario_with`]). Tests use this name.
#[cfg(test)]
fn generate_scenario(seed: u64) -> Scenario<Request> {
    scenario_with(seed, false)
}

/// The scenario for `seed`, with the 12 random faults, or in swarm mode a
/// seed-chosen mix and number of them. The ops are the same either way.
fn scenario_with(seed: u64, swarm: bool) -> Scenario<Request> {
    let mut scenario = Scenario::new(seed, NODES, DEADLINE);
    scenario.torn_writes = true;
    let mut scenario = if swarm {
        scenario.with_swarm_faults()
    } else {
        scenario.with_random_faults(FAULTS)
    };

    // First draw when, who, where, which key and what kind of operation.
    let mut drafts: Vec<(u64, ClientOp<()>, String, u64)> = (0..OPS)
        .map(|i| {
            let mut r = rng::stream(seed, Domain::Scenario, i, 1);
            let op = ClientOp {
                at: Time(rng::between(&mut r, 0, DEADLINE.0)),
                client: ClientId(rng::between(&mut r, 0, CLIENTS - 1) as u32),
                node: NodeId(rng::between(&mut r, 0, NODES as u64 - 1) as u32),
                request: (),
            };
            let key = KEYS[rng::between(&mut r, 0, KEYS.len() as u64 - 1) as usize].to_string();
            (i, op, key, rng::between(&mut r, 0, 2))
        })
        .collect();
    drafts.sort_by_key(|(i, op, ..)| (op.at, *i));

    // Then build the requests in time order. A `Cas` expects one of the last
    // few values written to its key, so a fair share of them can succeed.
    let mut written: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (i, op, key, kind) in drafts {
        let value = format!("v{i}");
        let request = match kind {
            0 => Request::Get { key },
            1 => {
                written.entry(key.clone()).or_default().push(value.clone());
                Request::Put { key, value }
            }
            _ => {
                let history = written.entry(key.clone()).or_default();
                let mut r = rng::stream(seed, Domain::Scenario, i, 2);
                let back = rng::between(&mut r, 1, CAS_LOOKBACK.min(history.len() as u64).max(1));
                let expected = history
                    .len()
                    .checked_sub(back as usize)
                    .map(|j| history[j].clone());
                history.push(value.clone());
                Request::Cas {
                    key,
                    expected,
                    new: value,
                }
            }
        };
        scenario.ops.push(ClientOp {
            at: op.at,
            client: op.client,
            node: op.node,
            request,
        });
    }
    scenario
}

/// Add `count` Amnesia faults to a scenario, each at a random time on a random
/// node, down for 10 ms to 2 s (like the other faults). They come from their
/// own streams (key `(i, 3)`), so the normal faults and the ops are exactly
/// those of the plain scenario for the seed.
fn with_amnesia(mut scenario: Scenario<Request>, count: u64) -> Scenario<Request> {
    for i in 0..count {
        let mut r = rng::stream(scenario.seed, Domain::Scenario, i, 3);
        let at = Time(rng::between(&mut r, 0, scenario.deadline.0));
        let node = NodeId(rng::between(&mut r, 0, scenario.nodes as u64 - 1) as u32);
        let down_for = Duration(rng::between(&mut r, 10_000, 2_000_000));
        scenario.faults.push(TimedFault {
            at,
            fault: Fault::Amnesia { node, down_for },
        });
    }
    scenario.faults.sort_by_key(|f| f.at); // stable: at a tie the normal fault goes first
    scenario
}

/// Add `count` lying-disk windows to a scenario. Each starts at a random
/// time on a random node and lasts 10 ms to 2 s; somewhere inside it the
/// same node loses power (a `Crash`, down for 10 ms to 2 s), the moment
/// the lie hides. Their own streams (key `(i, 4)`) leave the normal faults
/// and the ops unchanged.
fn with_lying_disks(mut scenario: Scenario<Request>, count: u64) -> Scenario<Request> {
    for i in 0..count {
        let mut r = rng::stream(scenario.seed, Domain::Scenario, i, 4);
        let at = rng::between(&mut r, 0, scenario.deadline.0);
        let node = NodeId(rng::between(&mut r, 0, scenario.nodes as u64 - 1) as u32);
        let duration = rng::between(&mut r, 10_000, 2_000_000);
        let crash_after = rng::between(&mut r, 0, duration - 1);
        let down_for = Duration(rng::between(&mut r, 10_000, 2_000_000));
        scenario.faults.push(TimedFault {
            at: Time(at),
            fault: Fault::LyingDisk {
                node,
                duration: Duration(duration),
            },
        });
        scenario.faults.push(TimedFault {
            at: Time(at + crash_after),
            fault: Fault::Crash { node, down_for },
        });
    }
    scenario.faults.sort_by_key(|f| f.at); // stable: the window opens before its crash
    scenario
}

/// Add `count` snapshot-and-rollback pairs: a `DiskSnapshot` of a random node
/// at a random time, and `gap` microseconds later (drawn from `gap`) a
/// `Rollback` of the same node, down for 10 ms to 2 s. Their own streams
/// (key `(i, 5)`) leave the normal faults and the ops unchanged.
fn with_rollbacks(
    mut scenario: Scenario<Request>,
    count: u64,
    gap: (u64, u64),
) -> Scenario<Request> {
    for i in 0..count {
        let mut r = rng::stream(scenario.seed, Domain::Scenario, i, 5);
        let at = rng::between(&mut r, 0, scenario.deadline.0);
        let node = NodeId(rng::between(&mut r, 0, scenario.nodes as u64 - 1) as u32);
        let after = rng::between(&mut r, gap.0, gap.1);
        let down_for = Duration(rng::between(&mut r, 10_000, 2_000_000));
        scenario.faults.push(TimedFault {
            at: Time(at),
            fault: Fault::DiskSnapshot { node },
        });
        scenario.faults.push(TimedFault {
            at: Time(at + after),
            fault: Fault::Rollback { node, down_for },
        });
    }
    scenario.faults.sort_by_key(|f| f.at); // stable: ties keep generation order
    scenario
}

/// The scenario of a variant for a seed: the plain one, plus Amnesia faults
/// for `amnesia`, lying-disk windows for `lying-fsync` or snapshot-and-rollback
/// pairs for `rollback`. Swarm mode changes
/// only the random faults; these are added the same way.
fn scenario_of(variant: &str, seed: u64, swarm: bool) -> Scenario<Request> {
    let scenario = scenario_with(seed, swarm);
    match variant {
        AMNESIA => with_amnesia(scenario, AMNESIA_FAULTS),
        LYING_FSYNC => with_lying_disks(scenario, LYING_WINDOWS),
        ROLLBACK => with_rollbacks(scenario, ROLLBACK_PAIRS, ROLLBACK_GAP),
        _ => scenario,
    }
}

/// The bugs of a variant.
fn bugs_of(variant: &str) -> Result<Bugs, String> {
    match variant {
        // `amnesia`, `lying-fsync` and `rollback` run the correct servers:
        // only the environment is broken.
        "correct" | AMNESIA | LYING_FSYNC | ROLLBACK => Ok(Bugs::default()),
        STALE_READS => Ok(Bugs {
            stale_reads: true,
            ..Bugs::default()
        }),
        LEASE_READS => Ok(Bugs {
            lease_reads: true,
            ..Bugs::default()
        }),
        FIGURE_8 => Ok(Bugs {
            commit_old_terms_by_count: true,
            ..Bugs::default()
        }),
        _ => Err(format!(
            "unknown variant '{variant}' (expected one of: {})",
            VARIANTS.join(", ")
        )),
    }
}

/// `correct`, `stale-reads`, `figure-8` and `lease-reads` get the same
/// scenario for a seed;
/// `amnesia`, `lying-fsync` and `rollback` get that scenario plus their own
/// extra faults.
fn generate(variant: &str, seed: u64) -> Result<String, String> {
    bugs_of(variant)?;
    serde_json::to_string(&scenario_of(variant, seed, false)).map_err(|e| e.to_string())
}

fn generate_swarm(variant: &str, seed: u64) -> Result<String, String> {
    bugs_of(variant)?;
    serde_json::to_string(&scenario_of(variant, seed, true)).map_err(|e| e.to_string())
}

/// Build the cluster with its four invariants. Rejects scenarios it cannot
/// run, so that no scenario JSON can cause a panic.
fn simulation(bugs: Bugs, scenario: Scenario<Request>) -> Result<Simulation<RaftNode>, String> {
    if !(1..=MAX_NODES).contains(&scenario.nodes) {
        return Err(format!(
            "raft-kv needs 1 to {MAX_NODES} nodes, got {}",
            scenario.nodes
        ));
    }
    if scenario.max_events > MAX_EVENTS {
        return Err(format!(
            "max_events {} is above the limit of {MAX_EVENTS}",
            scenario.max_events
        ));
    }
    let mut sim = Simulation::new(scenario, move |id, peers| RaftNode::new(id, peers, bugs));
    invariants::add_all(&mut sim);
    Ok(sim)
}

/// Run to the end. If the run completed with the invariants intact, check
/// the client history too. A failure there is reported like an invariant
/// violation found after the last event, and the caller gets the trace event
/// to log (`run_with` logs it; `check_with` has no trace to keep).
fn run_and_check_history(sim: &mut Simulation<RaftNode>) -> (Outcome, Option<Event>) {
    let outcome = sim.run();
    if outcome != Outcome::Completed {
        return (outcome, None);
    }
    match linearizability::check_history(sim.history()) {
        Ok(()) => (outcome, None),
        Err((invariant, message)) => (
            Outcome::Violation {
                invariant: invariant.to_string(),
                event_index: sim.trace().entries.len(),
                time: sim.now(),
                message: message.clone(),
            },
            Some(Event::Violation {
                invariant: invariant.to_string(),
                message,
            }),
        ),
    }
}

/// Run a built simulation and report it, with its trace.
fn report_of(mut sim: Simulation<RaftNode>) -> RunReport {
    let (outcome, violation) = run_and_check_history(&mut sim);
    let time = sim.now();
    let mut trace = sim.into_trace();
    if let Some(event) = violation {
        trace.entries.push(evocation_core::Entry { time, event });
    }
    RunReport {
        outcome,
        trace_hash: trace.hash(),
        trace,
    }
}

fn run_with(bugs: Bugs, scenario: Scenario<Request>) -> Result<RunReport, String> {
    Ok(report_of(simulation(bugs, scenario)?))
}

fn check_with(bugs: Bugs, scenario: Scenario<Request>) -> Result<Outcome, String> {
    Ok(run_and_check_history(&mut simulation(bugs, scenario)?).0)
}

fn parse(scenario_json: &str) -> Result<Scenario<Request>, String> {
    serde_json::from_str(scenario_json).map_err(|e| format!("bad scenario: {e}"))
}

fn run(variant: &str, scenario_json: &str) -> Result<RunReport, String> {
    run_with(bugs_of(variant)?, parse(scenario_json)?)
}

fn check(variant: &str, scenario_json: &str) -> Result<Outcome, String> {
    check_with(bugs_of(variant)?, parse(scenario_json)?)
}

fn shrink_with(bugs: Bugs, scenario: &Scenario<Request>) -> Result<Scenario<Request>, String> {
    let outcome = check_with(bugs, scenario.clone())?;
    if Failure::of(&outcome).is_none() {
        return Err(format!(
            "the scenario does not fail an invariant (outcome: {outcome:?}), so there is nothing to shrink"
        ));
    }
    // Shrinking only deletes faults and ops and lowers the deadline, so every
    // candidate is as valid as the input.
    evocation_core::shrink(scenario, |candidate| {
        Failure::of(&check_with(bugs, candidate.clone()).ok()?)
    })
}

fn shrink(variant: &str, scenario_json: &str) -> Result<String, String> {
    let small = shrink_with(bugs_of(variant)?, &parse(scenario_json)?)?;
    serde_json::to_string(&small).map_err(|e| e.to_string())
}

/// Build the servers of `variant` for a runtime outside the simulator (the
/// real cluster, R9.1). `amnesia`, `lying-fsync` and `rollback` build correct
/// servers: their bugs are faults of the environment.
pub fn node_factory(variant: &str) -> Result<impl Fn(NodeId, &[NodeId]) -> RaftNode, String> {
    let bugs = bugs_of(variant)?;
    Ok(move |id, peers: &[NodeId]| RaftNode::new(id, peers, bugs))
}

pub fn app() -> AppSpec {
    AppSpec {
        name: "raft-kv",
        description: "Raft replicated key-value store (get, put, cas) with the four safety invariants and a linearizability check",
        variants: &VARIANTS,
        generate,
        generate_swarm,
        run,
        check,
        shrink,
    }
}
