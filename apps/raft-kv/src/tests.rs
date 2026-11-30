//! Tests for Raft KV. Many read the trace, because it records exactly what
//! each server did and when.

use super::*;
use crate::invariants::{ELECTION_SAFETY, LEADER_COMPLETENESS, LOG_MATCHING, STATE_MACHINE_SAFETY};
use evocation_core::{Endpoint, Invariant, Node, Trace, World};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const CORRECT: Bugs = Bugs {
    vote_twice: false,
    skip_vote_log_check: false,
    skip_prev_check: false,
    apply_uncommitted: false,
    skip_fsync: false,
    forget_vote_on_restart: false,
    commit_unvouched: false,
    accept_stale_appended: false,
    keep_vote_on_new_term: false,
    stale_reads: false,
    lease_reads: false,
    commit_old_terms_by_count: false,
};

/// Run the generated scenario for `seed` with these bugs, keeping the trace.
fn report(bugs: Bugs, seed: u64) -> RunReport {
    run_with(bugs, generate_scenario(seed)).unwrap()
}

/// A scenario with no faults and the generated client operations, plus one
/// quiet second after the last operation so every command can settle.
fn calm(seed: u64) -> Scenario<Request> {
    let mut scenario = generate_scenario(seed);
    scenario.faults.clear();
    scenario.deadline = Time(DEADLINE.0 + 1_000_000);
    scenario
}

/// The invariant a run violated, if any.
fn violated(outcome: &Outcome) -> Option<&str> {
    match outcome {
        Outcome::Violation { invariant, .. } => Some(invariant),
        _ => None,
    }
}

/// Run `scenario` to the end and hand back the simulation, for inspection.
fn finished(bugs: Bugs, scenario: Scenario<Request>) -> (Outcome, Simulation<RaftNode>) {
    let mut sim = simulation(bugs, scenario).unwrap();
    let outcome = sim.run();
    (outcome, sim)
}

/// Facts about one run, read from its trace.
#[derive(Default, Debug)]
struct Stats {
    /// Distinct (term, leader) pairs seen in `State` events.
    leaders: BTreeSet<(u64, u32)>,
    /// Crashes of a server whose last logged role was leader.
    leader_crashes: usize,
    /// Operations answered with a result (not `NotLeader`).
    completed: usize,
    not_leader: usize,
    /// Answered `Cas` operations: matched, and not.
    cas_ok: usize,
    cas_failed: usize,
}

fn stats(trace: &Trace) -> Stats {
    let mut s = Stats::default();
    let mut role: BTreeMap<NodeId, String> = BTreeMap::new();
    let mut cas: BTreeSet<RequestId> = BTreeSet::new();
    for entry in &trace.entries {
        match &entry.event {
            Event::Invoke { id, request, .. } if request.get("Cas").is_some() => {
                cas.insert(*id);
            }
            Event::State { node, state } => {
                let r = state["role"].as_str().unwrap().to_string();
                if r == "leader" {
                    s.leaders.insert((state["term"].as_u64().unwrap(), node.0));
                }
                role.insert(*node, r);
            }
            Event::Crash { node } => {
                if role.remove(node).as_deref() == Some("leader") {
                    s.leader_crashes += 1;
                }
            }
            Event::Return { id, response } => {
                if response.get("NotLeader").is_some() {
                    s.not_leader += 1;
                } else {
                    s.completed += 1;
                    if cas.contains(id) {
                        s.cas_ok += usize::from(response == "Ok");
                        s.cas_failed += usize::from(response.get("CasFailed").is_some());
                    }
                }
            }
            _ => {}
        }
    }
    s
}

/// The leader logged most recently before time `at`, from `State` events.
fn leader_before(trace: &Trace, at: Time) -> Option<NodeId> {
    let mut leader = None;
    for e in trace.entries.iter().take_while(|e| e.time < at) {
        match &e.event {
            Event::State { node, state } if state["role"] == "leader" => leader = Some(*node),
            Event::State { node, .. } | Event::Crash { node } if leader == Some(*node) => {
                leader = None;
            }
            _ => {}
        }
    }
    leader
}

// ----- election and replication -----

#[test]
fn without_faults_one_leader_is_elected_and_keeps_its_term() {
    for seed in 0..20 {
        let (outcome, sim) = finished(CORRECT, calm(seed));
        assert_eq!(outcome, Outcome::Completed, "seed {seed}");
        let s = stats(sim.trace());
        assert_eq!(s.leaders.len(), 1, "seed {seed}: {:?}", s.leaders);
        // Elected well within the first second.
        let first = sim
            .trace()
            .entries
            .iter()
            .find(|e| matches!(&e.event, Event::State { state, .. } if state["role"] == "leader"))
            .unwrap();
        assert!(
            first.time < Time(1_000_000),
            "seed {seed}: {:?}",
            first.time
        );
    }
}

#[test]
fn without_faults_every_server_ends_with_the_same_log_and_map() {
    for seed in 0..20 {
        let (_, sim) = finished(CORRECT, calm(seed));
        let nodes: Vec<&RaftNode> = (0..NODES).map(|i| sim.node(NodeId(i)).unwrap()).collect();
        let leader = nodes.iter().find(|n| n.is_leader()).unwrap();
        // Something was replicated: the no-op plus the leader's client commands.
        assert!(leader.log().len() > 1, "seed {seed}");
        for n in &nodes {
            assert_eq!(n.log(), leader.log(), "seed {seed}");
            assert_eq!(n.kv(), leader.kv(), "seed {seed}");
            assert_eq!(n.applied(), leader.log().len() as u64, "seed {seed}");
        }
        // Every command sent to the leader was answered with a result; every
        // other one with NotLeader (no faults, so nothing stays pending).
        let s = stats(sim.trace());
        assert_eq!(s.completed + s.not_leader, OPS as usize, "seed {seed}");
        assert!(s.completed > 0, "seed {seed}");
    }
}

#[test]
fn results_match_a_sequential_map_applied_in_log_order() {
    // Replay the leader's log against a plain map: every answer a client got
    // must be what that map says at that point in the log.
    for seed in 0..20 {
        let (_, sim) = finished(CORRECT, calm(seed));
        let leader = (0..NODES)
            .map(|i| sim.node(NodeId(i)).unwrap())
            .find(|n| n.is_leader())
            .unwrap();
        let mut map = BTreeMap::new();
        let expected: BTreeMap<u64, Response> = leader
            .log()
            .iter()
            .filter_map(|e| match &e.command {
                Command::Client { id, request } => Some((id.op, node::execute(&mut map, request))),
                Command::Noop => None,
            })
            .collect();
        for op in sim.history() {
            match &op.returned {
                Some((_, Response::NotLeader { .. })) | None => {}
                Some((_, response)) => assert_eq!(Some(response), expected.get(&op.id.op)),
            }
        }
    }
}

#[test]
fn a_crashed_leader_is_replaced_and_catches_up_after_restart() {
    let mut checked = 0;
    for seed in 0..10 {
        // Who leads at 2 s without faults? Up to then the faulty run is the same.
        let quiet = run_with(CORRECT, calm(seed)).unwrap();
        let Some(old) = leader_before(&quiet.trace, Time(2_000_000)) else {
            continue;
        };
        let mut scenario = calm(seed);
        scenario.torn_writes = true;
        scenario.faults.push(TimedFault {
            at: Time(2_000_000),
            fault: Fault::Crash {
                node: old,
                down_for: Duration::secs(1),
            },
        });
        let (outcome, sim) = finished(CORRECT, scenario);
        assert_eq!(outcome, Outcome::Completed, "seed {seed}");
        let s = stats(sim.trace());
        assert_eq!(s.leader_crashes, 1, "seed {seed}");
        // Someone else took over, in a later term.
        let new = leader_before(sim.trace(), Time(3_000_000)).expect("a new leader");
        assert_ne!(new, old, "seed {seed}");
        // By the end the old leader has caught up: same log as the leader.
        let leader = (0..NODES)
            .map(|i| sim.node(NodeId(i)).unwrap())
            .find(|n| n.is_leader())
            .unwrap();
        assert_eq!(sim.node(old).unwrap().log(), leader.log(), "seed {seed}");
        checked += 1;
    }
    assert!(checked >= 8, "only {checked} seeds had a leader at 2 s");
}

// ----- liveness -----

/// When fault `f` is over (a clock skew is permanent: over at once).
fn fault_end(f: &TimedFault) -> Time {
    let length = match &f.fault {
        Fault::Crash { down_for, .. } | Fault::Amnesia { down_for, .. } => *down_for,
        Fault::Pause { duration, .. }
        | Fault::Partition { duration, .. }
        | Fault::CutLink { duration, .. }
        | Fault::SetNet { duration, .. }
        | Fault::LyingDisk { duration, .. }
        | Fault::SlowNode { duration, .. } => *duration,
        Fault::Rollback { down_for, .. } => *down_for,
        Fault::ClockSkew { .. } | Fault::DiskSnapshot { .. } => Duration(0),
    };
    f.at + length
}

/// The generated scenario, run until every fault has ended and the last
/// operation was sent, plus four quiet seconds.
fn settled(seed: u64) -> Scenario<Request> {
    let mut scenario = generate_scenario(seed);
    let busy_until = (scenario.faults.iter().map(fault_end))
        .chain(scenario.ops.iter().map(|op| op.at))
        .max()
        .unwrap_or(Time(0));
    scenario.deadline = busy_until + Duration::secs(4);
    scenario
}

/// After the quiet period: all five servers are up, exactly one leads in the
/// highest term, and all hold the same log, committed and applied in full.
fn converged(sim: &Simulation<RaftNode>) -> Result<(), String> {
    let nodes: Vec<&RaftNode> = (0..NODES)
        .map(|i| sim.node(NodeId(i)).ok_or(format!("n{i} is down")))
        .collect::<Result<_, _>>()?;
    let top = nodes.iter().map(|n| n.term()).max().unwrap_or(0);
    let leaders: Vec<_> = nodes.iter().filter(|n| n.is_leader()).collect();
    match leaders[..] {
        [leader] if leader.term() == top => {
            for (i, n) in nodes.iter().enumerate() {
                if n.log() != leader.log() {
                    return Err(format!("n{i}'s log differs from the leader's"));
                }
                let len = n.log().len() as u64;
                if n.commit() != len || n.applied() != len {
                    return Err(format!(
                        "n{i} committed {} and applied {} of {len}",
                        n.commit(),
                        n.applied()
                    ));
                }
            }
            Ok(())
        }
        _ => Err(format!("{} leaders, highest term {top}", leaders.len())),
    }
}

#[test]
fn after_the_faults_end_the_cluster_converges() {
    for seed in 0..200 {
        let (outcome, sim) = finished(CORRECT, settled(seed));
        assert_eq!(outcome, Outcome::Completed, "seed {seed}");
        assert_eq!(converged(&sim), Ok(()), "seed {seed}");
    }
}

#[test]
fn a_server_that_keeps_its_vote_in_a_new_term_stalls_elections() {
    // Safe but not live: every invariant holds, yet the cluster can end up
    // with nobody able to win. The convergence check catches it.
    let bugs = Bugs {
        keep_vote_on_new_term: true,
        ..CORRECT
    };
    let stalled = (0..200)
        .filter(|&seed| {
            let (outcome, sim) = finished(bugs, settled(seed));
            assert_eq!(outcome, Outcome::Completed, "seed {seed}");
            converged(&sim).is_err()
        })
        .count();
    assert!(stalled > 0);
    println!("keep_vote_on_new_term: {stalled} of 200 seeds do not converge");
}

// ----- persistence -----

/// Fails if any server sends a message or a reply while it has disk writes
/// that are not yet fsynced. Term, vote and log are the only things on disk,
/// so this means: nothing leaves before the state it depends on is durable.
fn sends_only_durable_state(trace: &Trace) -> Result<(), String> {
    let mut unsynced: BTreeSet<NodeId> = BTreeSet::new();
    for (i, e) in trace.entries.iter().enumerate() {
        match &e.event {
            Event::DiskChange { node, .. } => {
                unsynced.insert(*node);
            }
            Event::Fsync { node } | Event::Crash { node } => {
                unsynced.remove(node);
            }
            Event::Sent {
                from: Endpoint::Node(node),
                ..
            } if unsynced.contains(node) => {
                return Err(format!("entry {i}: {node:?} sent with unsynced writes"));
            }
            _ => {}
        }
    }
    Ok(())
}

#[test]
fn term_vote_and_log_are_fsynced_before_anything_is_sent() {
    for seed in 0..100 {
        let trace = report(CORRECT, seed).trace;
        assert_eq!(sends_only_durable_state(&trace), Ok(()), "seed {seed}");
    }
    // Not vacuous: a server that skips the fsync is caught at once.
    let broken = Bugs {
        skip_fsync: true,
        ..CORRECT
    };
    assert!(sends_only_durable_state(&report(broken, 0).trace).is_err());
}

/// A test-only invariant: after a restart, a server holds exactly the term,
/// vote and log it had when it crashed. (It fsyncs at the end of every
/// handler, so even torn writes cannot lose anything.)
#[derive(Default)]
struct RecoversDurableState {
    /// Each server's last durable state while it was up.
    before: BTreeMap<NodeId, (u64, Option<NodeId>, Vec<Entry>)>,
    down: BTreeSet<NodeId>,
    restarts: usize,
}

impl Invariant<RaftNode> for RecoversDurableState {
    fn name(&self) -> &str {
        "recovers-durable-state"
    }
    fn check(&mut self, world: &World<RaftNode>) -> Result<(), String> {
        for id in world.nodes() {
            let Some(node) = world.node(id) else {
                self.down.insert(id);
                continue;
            };
            let now = (node.term(), node.voted_for(), node.log().to_vec());
            if self.down.remove(&id) {
                self.restarts += 1;
                let before = self.before.get(&id).cloned().unwrap_or_default();
                if before != now {
                    return Err(format!("{id:?} restarted with {now:?}, had {before:?}"));
                }
            }
            self.before.insert(id, now);
        }
        Ok(())
    }
}

#[test]
fn a_restarted_server_recovers_term_vote_and_log_even_with_torn_writes() {
    let mut restarts = 0;
    for seed in 0..60 {
        let scenario = generate_scenario(seed);
        assert!(scenario.torn_writes);
        let mut sim = simulation(CORRECT, scenario).unwrap();
        sim.add_invariant(RecoversDurableState::default());
        let outcome = sim.run();
        assert_eq!(outcome, Outcome::Completed, "seed {seed}");
        restarts += stats(sim.trace()).leader_crashes;
    }
    assert!(restarts > 0, "no leader crashed in these seeds");
}

#[test]
fn skipping_the_fsync_breaks_recovery_under_crashes() {
    // The same check catches a server that never fsyncs: after a crash it
    // comes back with less than it had.
    let broken = Bugs {
        skip_fsync: true,
        ..CORRECT
    };
    let caught = (0..60).any(|seed| {
        let mut sim = simulation(broken, generate_scenario(seed)).unwrap();
        sim.add_invariant(RecoversDurableState::default());
        violated(&sim.run()) == Some("recovers-durable-state")
    });
    assert!(caught);
}

// ----- NotLeader -----

/// A test-only invariant: a command answered `NotLeader` is in no server's
/// log, now or at any point during the run.
struct NotLeaderMeansNotAppended;

impl Invariant<RaftNode> for NotLeaderMeansNotAppended {
    fn name(&self) -> &str {
        "not-leader-means-not-appended"
    }
    fn check(&mut self, world: &World<RaftNode>) -> Result<(), String> {
        let refused: BTreeSet<RequestId> = world
            .history()
            .filter(|op| matches!(op.returned, Some((_, Response::NotLeader { .. }))))
            .map(|op| op.id)
            .collect();
        for id in world.nodes() {
            let Some(node) = world.node(id) else { continue };
            for entry in node.log() {
                if let Command::Client { id: op, .. } = &entry.command
                    && refused.contains(op)
                {
                    return Err(format!("{op:?} was answered NotLeader but {id:?} has it"));
                }
            }
        }
        Ok(())
    }
}

#[test]
fn not_leader_is_only_sent_for_commands_that_were_not_appended() {
    let mut refused = 0;
    for seed in 0..100 {
        let mut sim = simulation(CORRECT, generate_scenario(seed)).unwrap();
        sim.add_invariant(NotLeaderMeansNotAppended);
        assert_eq!(sim.run(), Outcome::Completed, "seed {seed}");
        refused += stats(sim.trace()).not_leader;
    }
    assert!(refused > 0);
}

// ----- the invariants fire on broken servers -----

/// The first seed in 0..200 whose run violates `invariant` with these bugs.
fn first_violation(bugs: Bugs, invariant: &str) -> Option<u64> {
    let seed = (0..200).find(|&seed| violated(&report(bugs, seed).outcome) == Some(invariant));
    println!("{invariant}: first fires on seed {seed:?} with {bugs:?}");
    seed
}

#[test]
fn election_safety_fires_when_servers_vote_twice() {
    let bugs = Bugs {
        vote_twice: true,
        ..CORRECT
    };
    assert!(first_violation(bugs, ELECTION_SAFETY).is_some());
}

#[test]
fn log_matching_fires_when_followers_skip_the_consistency_check() {
    let bugs = Bugs {
        skip_prev_check: true,
        ..CORRECT
    };
    assert!(first_violation(bugs, LOG_MATCHING).is_some());
}

#[test]
fn leader_completeness_fires_when_voters_ignore_the_candidates_log() {
    let bugs = Bugs {
        skip_vote_log_check: true,
        ..CORRECT
    };
    assert!(first_violation(bugs, LEADER_COMPLETENESS).is_some());
}

#[test]
fn state_machine_safety_fires_when_servers_apply_before_commit() {
    let bugs = Bugs {
        apply_uncommitted: true,
        ..CORRECT
    };
    assert!(first_violation(bugs, STATE_MACHINE_SAFETY).is_some());
}

/// Two candidates, n0 and n1, that cannot reach each other, sharing one
/// voter, n2, which crashes and restarts every 12 ms during the first
/// elections. n3 can only vote for n0, n4 only for n1. The voters' clocks run
/// at a quarter of the normal speed, so only n0 and n1 start elections.
/// A correct n2 votes once per term; one that forgets its vote on restart can
/// vote for both, and two leaders win the same term.
fn split_vote(seed: u64) -> Scenario<Request> {
    let mut scenario = Scenario::new(seed, NODES, Time(2_000_000));
    let mut fault = |at: u64, fault: Fault| {
        scenario.faults.push(TimedFault {
            at: Time(at),
            fault,
        })
    };
    for (a, b) in [(0, 1), (0, 4), (1, 3)] {
        for (from, to) in [(a, b), (b, a)] {
            let (from, to) = (NodeId(from), NodeId(to));
            fault(
                1,
                Fault::CutLink {
                    from,
                    to,
                    duration: Duration::secs(10),
                },
            );
        }
    }
    for node in (2..NODES).map(NodeId) {
        fault(
            1,
            Fault::ClockSkew {
                node,
                jump_us: 0,
                rate_ppm: 250_000,
            },
        );
    }
    for at in (100_000..400_000).step_by(12_000) {
        let crash = Fault::Crash {
            node: NodeId(2),
            down_for: Duration::millis(3),
        };
        fault(at, crash);
    }
    scenario.faults.sort_by_key(|f| f.at);
    scenario
}

#[test]
fn forgetting_the_vote_on_restart_breaks_election_safety() {
    let bugs = Bugs {
        forget_vote_on_restart: true,
        ..CORRECT
    };
    let mut caught = 0;
    for seed in 0..100 {
        let correct = check_with(CORRECT, split_vote(seed)).unwrap();
        assert_eq!(correct, Outcome::Completed, "seed {seed}");
        let broken = check_with(bugs, split_vote(seed)).unwrap();
        caught += usize::from(violated(&broken) == Some(ELECTION_SAFETY));
    }
    println!("forget_vote_on_restart: election-safety fires on {caught} of 100 seeds");
    assert!(caught > 0);
}

#[test]
fn committing_unvouched_entries_breaks_state_machine_safety() {
    // Found by hunting the broken server on generated seeds 0..2000 (only this
    // one fails): a follower behind by more than one batch keeps a stale entry
    // past the batch it just matched, and commits it on the leader's say-so.
    let bugs = Bugs {
        commit_unvouched: true,
        ..CORRECT
    };
    let outcome = report(bugs, 413).outcome;
    assert_eq!(
        violated(&outcome),
        Some(STATE_MACHINE_SAFETY),
        "{outcome:?}"
    );
    assert_eq!(report(CORRECT, 413).outcome, Outcome::Completed);
}

#[test]
fn stale_appended_replies_do_reach_a_leader_that_accepts_them() {
    // The leader below raises match indexes on replies from older terms. That
    // happens on generated seeds, but none of them fails: it only does harm
    // if the leader's own log was cut back below the stale reply's index
    // between its two terms, and the reply stayed in flight across both
    // elections. This test only shows the code path is exercised;
    // `scenarios/stale-appended.json` builds the harmful schedule by hand.
    let bugs = Bugs {
        accept_stale_appended: true,
        ..CORRECT
    };
    let reached = (0..200)
        .filter(|&seed| {
            report(bugs, seed).trace.entries.iter().any(|e| {
                matches!(&e.event, Event::Note { text, .. } if text.starts_with(node::STALE_NOTE))
            })
        })
        .count();
    assert!(reached > 0);
}

// ----- the correct servers -----

#[test]
fn correct_servers_pass_seeds_0_to_300_and_faults_really_bite() {
    let (mut changes, mut leader_crashes, mut completed) = (0, 0, 0);
    for seed in 0..300 {
        let r = report(CORRECT, seed);
        assert_eq!(r.outcome, Outcome::Completed, "seed {seed}");
        let s = stats(&r.trace);
        changes += usize::from(s.leaders.len() > 1);
        leader_crashes += usize::from(s.leader_crashes > 0);
        completed += usize::from(s.completed > 0);
    }
    // Not a quiet cluster: leaders change and crash, and clients get answers.
    assert!(changes > 150, "{changes} seeds with a leader change");
    assert!(
        leader_crashes > 30,
        "{leader_crashes} seeds with a leader crash"
    );
    assert!(
        completed > 250,
        "{completed} seeds with a completed operation"
    );
}

/// Prints the numbers for seeds 0..10000 (slow: run with `--ignored`).
#[test]
#[ignore]
fn print_fault_statistics_for_10000_seeds() {
    let (mut changes, mut leader_crashes, mut completed_seeds, mut completed, mut refused) =
        (0, 0, 0, 0, 0);
    let (mut cas_ok, mut cas_failed) = (0, 0);
    for seed in 0..10_000 {
        let r = report(CORRECT, seed);
        assert_eq!(r.outcome, Outcome::Completed, "seed {seed}");
        let s = stats(&r.trace);
        changes += usize::from(s.leaders.len() > 1);
        leader_crashes += usize::from(s.leader_crashes > 0);
        completed_seeds += usize::from(s.completed > 0);
        completed += s.completed;
        refused += s.not_leader;
        cas_ok += s.cas_ok;
        cas_failed += s.cas_failed;
    }
    println!(
        "seeds 0..10000: {changes} with a leader change, {leader_crashes} with a leader crash, \
         {completed_seeds} with a completed op; ops: {completed} completed, {refused} NotLeader, \
         {} pending; {:.1} completed per seed; answered Cas: {cas_ok} ok, {cas_failed} failed \
         ({:.1}% ok)",
        10_000 * OPS as usize - completed - refused,
        completed as f64 / 10_000.0,
        100.0 * cas_ok as f64 / (cas_ok + cas_failed).max(1) as f64
    );
}

// ----- determinism and viewers -----

#[test]
fn the_same_seed_gives_the_same_trace_hash() {
    for seed in [0, 7, 453] {
        let json = generate("correct", seed).unwrap();
        let (a, b) = (
            run("correct", &json).unwrap(),
            run("correct", &json).unwrap(),
        );
        assert_eq!(a.trace_hash, b.trace_hash, "seed {seed}");
        assert_eq!(a.trace, b.trace, "seed {seed}");
        assert_eq!(a.trace_hash, a.trace.hash());
    }
    assert_ne!(report(CORRECT, 1).trace_hash, report(CORRECT, 2).trace_hash);
}

#[test]
fn state_rebuilt_from_the_trace_matches_describe_at_the_end() {
    let mut down_at_end = 0;
    for seed in (0..60).chain([453]) {
        let (_, sim) = finished(CORRECT, generate_scenario(seed));
        let mut states: Vec<Option<Value>> = vec![None; NODES as usize];
        for e in &sim.trace().entries {
            match &e.event {
                Event::State { node, state } => states[node.0 as usize] = Some(state.clone()),
                Event::Crash { node } => states[node.0 as usize] = None,
                _ => {}
            }
        }
        for id in (0..NODES).map(NodeId) {
            let live = sim.node(id).map(Node::describe);
            down_at_end += usize::from(live.is_none());
            assert_eq!(states[id.0 as usize], live, "seed {seed} {id:?}");
        }
    }
    assert!(down_at_end > 0);
}

// ----- the AppSpec boundary -----

#[test]
fn check_gives_the_same_outcome_as_run() {
    for seed in 0..20 {
        let json = generate("correct", seed).unwrap();
        assert_eq!(
            check("correct", &json),
            run("correct", &json).map(|r| r.outcome)
        );
    }
}

#[test]
fn bad_input_is_an_error() {
    assert!(generate("nope", 0).unwrap_err().contains("unknown variant"));
    assert!(run("nope", "{}").unwrap_err().contains("unknown variant"));
    assert!(
        run("correct", "{oops")
            .unwrap_err()
            .contains("bad scenario")
    );
    let mut scenario = generate_scenario(0);
    scenario.nodes = 0;
    assert!(run_with(CORRECT, scenario).is_err());
    let mut scenario = generate_scenario(0);
    scenario.max_events = u64::MAX;
    assert!(run_with(CORRECT, scenario).is_err());
    let json = generate("correct", 0).unwrap();
    assert!(
        shrink("correct", &json)
            .unwrap_err()
            .contains("does not fail")
    );
}

#[test]
fn hostile_but_valid_scenarios_do_not_panic() {
    // Requests to servers that do not exist, faults on missing servers, a
    // one-server cluster and a large one.
    for nodes in [1, 2, 16] {
        let mut scenario = generate_scenario(3);
        scenario.nodes = nodes;
        for op in &mut scenario.ops {
            op.node = NodeId(op.node.0 * 7);
        }
        scenario.faults.push(TimedFault {
            at: Time(1),
            fault: Fault::Crash {
                node: NodeId(99),
                down_for: Duration(u64::MAX),
            },
        });
        scenario.max_events = 50_000;
        let json = serde_json::to_string(&scenario).unwrap();
        assert!(run("correct", &json).is_ok(), "{nodes} nodes");
    }
}

#[test]
fn a_one_server_cluster_answers_every_command_it_receives() {
    let mut scenario = calm(5);
    scenario.nodes = 1;
    for op in &mut scenario.ops {
        op.node = NodeId(0);
    }
    let (outcome, sim) = finished(CORRECT, scenario);
    assert_eq!(outcome, Outcome::Completed);
    let s = stats(sim.trace());
    // Ops before the first election are refused; all later ones complete.
    assert!(s.completed > 90, "{s:?}");
    assert_eq!(s.completed + s.not_leader, OPS as usize);
}

#[test]
fn shrinking_keeps_a_failure_of_a_broken_server() {
    // Shrinking works for raft-kv too: a failure caused by a broken server
    // shrinks to something no larger that fails the same way.
    let bugs = Bugs {
        skip_vote_log_check: true,
        ..CORRECT
    };
    let seed = first_violation(bugs, LEADER_COMPLETENESS).unwrap();
    let big = generate_scenario(seed);
    let small = shrink_with(bugs, &big).unwrap();
    assert!(small.faults.len() <= big.faults.len());
    assert!(small.ops.len() <= big.ops.len());
    let outcome = check_with(bugs, small).unwrap();
    assert_eq!(violated(&outcome), Some(LEADER_COMPLETENESS));
}

// ----- linearizability -----

/// A simulation of the generated scenario for `seed` *without* the four Raft
/// invariants, so a broken server runs to the end and its client history is
/// judged on its own.
fn without_invariants(bugs: Bugs, seed: u64) -> Simulation<RaftNode> {
    Simulation::new(generate_scenario(seed), move |id, peers| {
        RaftNode::new(id, peers, bugs)
    })
}

/// What checking one run's history found, and the work it took.
struct Checked {
    verdict: Result<(), (&'static str, String)>,
    /// Operations checked (everything but `NotLeader`), and how many pending.
    ops: usize,
    pending: usize,
    /// Budget units used.
    work: u64,
}

fn check_history_of(sim: &Simulation<RaftNode>) -> Checked {
    let ops = linearizability::operations(sim.history());
    let mut budget = linearizability::BUDGET;
    let verdict = linearizability::check_operations(&ops, &mut budget);
    Checked {
        verdict,
        pending: ops.iter().filter(|(_, o)| o.returned.is_none()).count(),
        ops: ops.len(),
        work: linearizability::BUDGET - budget,
    }
}

#[test]
fn correct_servers_give_linearizable_histories_on_seeds_0_to_2000() {
    let (mut ops, mut pending, mut work, mut max_work) = (0, 0, 0, 0);
    for seed in 0..2000 {
        let mut sim = without_invariants(CORRECT, seed);
        assert_eq!(sim.run(), Outcome::Completed, "seed {seed}");
        let c = check_history_of(&sim);
        assert_eq!(c.verdict, Ok(()), "seed {seed}");
        ops += c.ops;
        pending += c.pending;
        work += c.work;
        max_work = max_work.max(c.work);
    }
    println!(
        "seeds 0..2000: {ops} operations checked ({pending} pending); \
         work per seed: mean {}, max {max_work} (budget {})",
        work / 2000,
        linearizability::BUDGET
    );
    // Not vacuous: a fair number of answered operations per seed.
    assert!(ops - pending > 2000 * 10, "{} answered", ops - pending);
    // Far from the budget, so the bound never decides a generated run.
    assert!(max_work < linearizability::BUDGET / 10);
}

#[test]
fn applying_before_commit_breaks_linearizability() {
    // A leader that applies (and answers) before an entry is committed can
    // acknowledge a write that a later leader never had.
    let bugs = Bugs {
        apply_uncommitted: true,
        ..CORRECT
    };
    let seed = (0..200)
        .find(|&seed| {
            let mut sim = without_invariants(bugs, seed);
            sim.run();
            check_history_of(&sim).verdict.is_err()
        })
        .expect("some seed in 0..200 is not linearizable");
    println!("apply_uncommitted: first non-linearizable history on seed {seed}");

    // Through the app's own path, the failure is a violation of
    // `linearizability`, logged as the last trace entry.
    let r = report_of(without_invariants(bugs, seed));
    assert_eq!(violated(&r.outcome), Some(linearizability::LINEARIZABILITY));
    let Outcome::Violation { event_index, .. } = r.outcome else {
        unreachable!()
    };
    assert_eq!(event_index, r.trace.entries.len() - 1);
    assert!(matches!(
        &r.trace.entries[event_index].event,
        Event::Violation { invariant, .. } if invariant == linearizability::LINEARIZABILITY
    ));
    assert_eq!(r.trace_hash, r.trace.hash());
}

/// Wall-clock cost of the checker per seed (run with `--ignored`; the only
/// test that reads a real clock, and it never feeds a simulation).
#[test]
#[ignore]
#[allow(clippy::disallowed_types)]
fn print_checker_time_per_seed() {
    use std::time::Instant;
    let (mut total, mut max, mut max_seed) = (0u128, 0u128, 0);
    for seed in 0..2000 {
        let mut sim = without_invariants(CORRECT, seed);
        sim.run();
        let start = Instant::now();
        let c = check_history_of(&sim);
        let us = start.elapsed().as_micros();
        assert_eq!(c.verdict, Ok(()), "seed {seed}");
        total += us;
        if us > max {
            (max, max_seed) = (us, seed);
        }
    }
    println!(
        "checker time over seeds 0..2000: mean {} us, max {max} us (seed {max_seed})",
        total / 2000
    );
}

// ----- the stale-reads variant -----

/// With `stale_reads`, the first seed in 0..500 that fails, and its outcome.
/// Runs through the app's own front door, `check("stale-reads", ...)`.
fn first_stale_read() -> (u64, Outcome) {
    let mut first = None;
    for seed in 0..500 {
        let outcome = check(STALE_READS, &generate(STALE_READS, seed).unwrap()).unwrap();
        // The logs stay correct, so no Raft invariant may ever fire, and the
        // checker must always reach a verdict.
        assert!(
            matches!(
                violated(&outcome),
                None | Some(linearizability::LINEARIZABILITY)
            ),
            "seed {seed}: {outcome:?}"
        );
        if first.is_none() && outcome != Outcome::Completed {
            first = Some((seed, outcome));
        }
    }
    first.expect("some seed in 0..500 shows a stale read")
}

#[test]
fn stale_reads_are_caught_by_linearizability_and_no_raft_invariant() {
    let (seed, outcome) = first_stale_read();
    let Outcome::Violation { message, .. } = &outcome else {
        unreachable!()
    };
    println!("stale-reads: first failing seed {seed}: {message}");
    // The operations that could not be fitted in include a Get that
    // returned a value.
    let stuck = message.split("none of these fits").nth(1).unwrap();
    assert!(
        stuck.contains(" get from ") && stuck.contains("Value("),
        "{message}"
    );
}

#[test]
fn shrinking_a_stale_read_keeps_linearizability() {
    let (seed, _) = first_stale_read();
    let bugs = Bugs {
        stale_reads: true,
        ..CORRECT
    };
    let big = generate_scenario(seed);
    let small = shrink_with(bugs, &big).unwrap();
    assert!(small.faults.len() <= big.faults.len());
    assert!(small.ops.len() <= big.ops.len());
    let outcome = check_with(bugs, small.clone()).unwrap();
    assert_eq!(violated(&outcome), Some(linearizability::LINEARIZABILITY));
    println!(
        "stale-reads seed {seed} shrinks to {} faults and {} ops: {outcome:?}",
        small.faults.len(),
        small.ops.len()
    );
}

#[test]
fn the_correct_variant_is_still_the_default_and_unchanged() {
    assert_eq!(VARIANTS[0], "correct");
    // `correct`, `stale-reads` and `figure-8` get the same scenario for a seed.
    assert_eq!(generate("correct", 53), generate(STALE_READS, 53));
    assert_eq!(generate("correct", 53), generate(FIGURE_8, 53));
    // `correct` runs with every bug off.
    let json = generate("correct", 7).unwrap();
    assert_eq!(
        run("correct", &json).unwrap().trace_hash,
        report(CORRECT, 7).trace_hash
    );
}

// ----- the amnesia variant -----

#[test]
fn amnesia_adds_wipes_to_the_correct_scenario_and_nothing_else() {
    for seed in [0, 17, 453] {
        let plain = generate_scenario(seed);
        let amnesia: Scenario<Request> =
            serde_json::from_str(&generate(AMNESIA, seed).unwrap()).unwrap();
        // Same ops; same normal faults, in the same order.
        assert_eq!(amnesia.ops, plain.ops);
        let (wipes, normal): (Vec<_>, Vec<_>) = amnesia
            .faults
            .into_iter()
            .partition(|f| matches!(f.fault, Fault::Amnesia { .. }));
        assert_eq!(normal, plain.faults, "seed {seed}");
        assert_eq!(wipes.len() as u64, AMNESIA_FAULTS);
    }
    // The servers are the correct ones.
    let json = generate(AMNESIA, 7).unwrap();
    assert_eq!(
        run(AMNESIA, &json).unwrap().trace_hash,
        run_with(CORRECT, parse(&json).unwrap()).unwrap().trace_hash
    );
}

/// With variant `amnesia`, every failing seed in 0..500 and its invariant.
fn amnesia_failures() -> Vec<(u64, String)> {
    (0..500)
        .filter_map(|seed| {
            let outcome = check(AMNESIA, &generate(AMNESIA, seed).unwrap()).unwrap();
            // A wipe breaks the Raft guarantees themselves, so a failure must
            // be a violation (never an event limit or an unknown verdict).
            match outcome {
                Outcome::Completed => None,
                Outcome::Violation { invariant, .. } if invariant != "linearizability-unknown" => {
                    Some((seed, invariant))
                }
                other => panic!("seed {seed}: {other:?}"),
            }
        })
        .collect()
}

#[test]
fn amnesia_breaks_correct_servers_and_the_invariants_notice() {
    let failures = amnesia_failures();
    println!(
        "amnesia: {} of 500 seeds fail: {failures:?}",
        failures.len()
    );
    // Pinned for this build (AMNESIA_FAULTS = 6): 14 seeds, 13 as
    // leader-completeness and seed 394 as state-machine-safety.
    assert_eq!(failures.len(), 14);
    assert_eq!(failures[0], (17, LEADER_COMPLETENESS.to_string()));
    let sms: Vec<u64> = failures
        .iter()
        .filter(|(_, inv)| inv == STATE_MACHINE_SAFETY)
        .map(|&(seed, _)| seed)
        .collect();
    assert_eq!(sms, [394]);
}

#[test]
fn shrinking_an_amnesia_failure_keeps_a_wipe_and_the_invariant() {
    let big = scenario_of(AMNESIA, 17, false);
    let small = shrink_with(CORRECT, &big).unwrap();
    let outcome = check_with(CORRECT, small.clone()).unwrap();
    assert_eq!(violated(&outcome), Some(LEADER_COMPLETENESS));
    // The failure needs the wipes: no Amnesia, no violation.
    assert!(
        small
            .faults
            .iter()
            .any(|f| matches!(f.fault, Fault::Amnesia { .. }))
    );
    let mut without = small.clone();
    without
        .faults
        .retain(|f| !matches!(f.fault, Fault::Amnesia { .. }));
    assert_eq!(check_with(CORRECT, without).unwrap(), Outcome::Completed);
    println!(
        "amnesia seed 17 shrinks to {} faults and {} ops: {:#?}",
        small.faults.len(),
        small.ops.len(),
        small.faults
    );
}

// ----- the lying-fsync variant -----

#[test]
fn lying_fsync_adds_windows_with_a_crash_inside_and_nothing_else() {
    for seed in [0, 19, 453] {
        let plain = generate_scenario(seed);
        let lying: Scenario<Request> =
            serde_json::from_str(&generate(LYING_FSYNC, seed).unwrap()).unwrap();
        assert_eq!(lying.ops, plain.ops);
        // The extra faults are the windows and their crashes, from stream (i, 4).
        let extra = with_lying_disks(Scenario::new(seed, NODES, DEADLINE), LYING_WINDOWS);
        let rest: Vec<_> = lying
            .faults
            .iter()
            .filter(|f| !extra.faults.contains(f))
            .cloned()
            .collect();
        assert_eq!(rest, plain.faults, "seed {seed}");
        assert_eq!(
            lying.faults.len(),
            plain.faults.len() + 2 * LYING_WINDOWS as usize
        );
        // Each window has a crash of the same node strictly inside it.
        for (i, w) in extra.faults.iter().enumerate() {
            if let Fault::LyingDisk { node, duration } = w.fault {
                let inside = extra.faults[i + 1..].iter().any(|c| {
                    matches!(c.fault, Fault::Crash { node: n, .. } if n == node)
                        && c.at >= w.at
                        && c.at.0 < w.at.0 + duration.0
                });
                assert!(inside, "seed {seed}: {w:?}");
            }
        }
    }
    // The servers are the correct ones.
    let json = generate(LYING_FSYNC, 7).unwrap();
    assert_eq!(
        run(LYING_FSYNC, &json).unwrap().trace_hash,
        run_with(CORRECT, parse(&json).unwrap()).unwrap().trace_hash
    );
}

/// With variant `lying-fsync`, every failing seed in 0..500 and its invariant.
fn lying_fsync_failures() -> Vec<(u64, String)> {
    (0..500)
        .filter_map(|seed| {
            let outcome = check(LYING_FSYNC, &generate(LYING_FSYNC, seed).unwrap()).unwrap();
            match outcome {
                Outcome::Completed => None,
                Outcome::Violation { invariant, .. } if invariant != "linearizability-unknown" => {
                    Some((seed, invariant))
                }
                other => panic!("seed {seed}: {other:?}"),
            }
        })
        .collect()
}

#[test]
fn a_lying_fsync_breaks_correct_servers_and_the_invariants_notice() {
    let failures = lying_fsync_failures();
    println!(
        "lying-fsync: {} of 500 seeds fail: {failures:?}",
        failures.len()
    );
    // Pinned for this build (LYING_WINDOWS = 8): 7 seeds, all as
    // leader-completeness, the first on seed 0.
    let seeds: Vec<u64> = failures.iter().map(|&(seed, _)| seed).collect();
    assert_eq!(seeds, [0, 15, 19, 61, 94, 139, 293]);
    assert!(failures.iter().all(|(_, inv)| inv == LEADER_COMPLETENESS));
}

#[test]
fn shrinking_a_lying_fsync_failure_keeps_a_lying_disk_and_the_invariant() {
    let big = scenario_of(LYING_FSYNC, 0, false);
    let small = shrink_with(CORRECT, &big).unwrap();
    let outcome = check_with(CORRECT, small.clone()).unwrap();
    assert_eq!(violated(&outcome), Some(LEADER_COMPLETENESS));
    let is_lie = |f: &TimedFault| matches!(f.fault, Fault::LyingDisk { .. });
    assert!(small.faults.iter().any(is_lie));
    // The lie is needed: the same crashes on an honest disk do no harm.
    let mut honest = small.clone();
    honest.faults.retain(|f| !is_lie(f));
    assert_eq!(check_with(CORRECT, honest).unwrap(), Outcome::Completed);
    println!(
        "lying-fsync seed 0 shrinks to {} faults and {} ops: {:#?}",
        small.faults.len(),
        small.ops.len(),
        small.faults
    );
}

// ----- hand-built scenarios (apps/raft-kv/scenarios/) -----
//
// Schedules too precise for random seeds to hit, written down as scenario
// files. Each file's `comment` field explains it step by step.

const FIGURE_8_FILE: &str = include_str!("../scenarios/figure-8.json");
const STALE_APPENDED_FILE: &str = include_str!("../scenarios/stale-appended.json");
const COMMIT_UNVOUCHED_FILE: &str = include_str!("../scenarios/commit-unvouched.json");

/// The file fails with `bugs` on `invariant` and passes on correct servers.
fn fails_only_with(file: &str, bugs: Bugs, invariant: &str) {
    let scenario = parse(file).unwrap();
    let broken = check_with(bugs, scenario.clone()).unwrap();
    assert_eq!(violated(&broken), Some(invariant), "{broken:?}");
    assert_eq!(check_with(CORRECT, scenario).unwrap(), Outcome::Completed);
}

#[test]
fn figure_8_commits_an_old_entry_that_a_later_leader_lacks() {
    // Through the app's front door, as `evocation replay` does.
    let broken = check(FIGURE_8, FIGURE_8_FILE).unwrap();
    assert_eq!(violated(&broken), Some(LEADER_COMPLETENESS), "{broken:?}");
    assert_eq!(check("correct", FIGURE_8_FILE).unwrap(), Outcome::Completed);
    let bugs = Bugs {
        commit_old_terms_by_count: true,
        ..CORRECT
    };
    fails_only_with(FIGURE_8_FILE, bugs, LEADER_COMPLETENESS);
}

#[test]
fn figure_8_is_not_found_by_generated_seeds() {
    // Pinned on 0..500 here; `evocation hunt --variant figure-8` finds no
    // failure in seeds 0..10000 either.
    for seed in 0..500 {
        let outcome = check(FIGURE_8, &generate(FIGURE_8, seed).unwrap()).unwrap();
        assert_eq!(outcome, Outcome::Completed, "seed {seed}");
    }
}

#[test]
fn a_stale_appended_reply_makes_a_leader_commit_too_early() {
    let bugs = Bugs {
        accept_stale_appended: true,
        ..CORRECT
    };
    fails_only_with(STALE_APPENDED_FILE, bugs, LEADER_COMPLETENESS);
}

#[test]
fn an_unvouched_commit_applies_a_stale_entry() {
    let bugs = Bugs {
        commit_unvouched: true,
        ..CORRECT
    };
    fails_only_with(COMMIT_UNVOUCHED_FILE, bugs, STATE_MACHINE_SAFETY);
}

// ----- swarm mode -----

#[test]
fn a_swarm_scenario_swaps_only_the_random_faults() {
    for seed in [0, 7, 53, 453] {
        let swarm = evocation_core::Swarm::of(seed, NODES);
        for variant in VARIANTS {
            let json = generate_swarm(variant, seed).unwrap();
            assert_eq!(json, generate_swarm(variant, seed).unwrap());
            let s: Scenario<Request> = serde_json::from_str(&json).unwrap();
            let normal = scenario_of(variant, seed, false);
            // Same ops, same settings.
            assert_eq!(s.ops, normal.ops);
            assert_eq!(
                (s.nodes, s.deadline, s.torn_writes),
                (NODES, DEADLINE, true)
            );
            // The faults a variant adds on purpose are still there...
            let plain = Scenario::<Request>::new(seed, NODES, DEADLINE);
            let extra = match variant {
                AMNESIA => with_amnesia(plain, AMNESIA_FAULTS).faults,
                LYING_FSYNC => with_lying_disks(plain, LYING_WINDOWS).faults,
                ROLLBACK => with_rollbacks(plain, ROLLBACK_PAIRS, ROLLBACK_GAP).faults,
                _ => Vec::new(),
            };
            let mut rest = s.faults.clone();
            for f in &extra {
                let at = rest
                    .iter()
                    .position(|g| g == f)
                    .expect("variant fault kept");
                rest.remove(at);
            }
            // ...and the rest is the swarm: its count, only its kinds.
            assert_eq!(rest.len() as u32, swarm.count, "{variant} seed {seed}");
            for f in &rest {
                assert!(swarm.kinds.contains(&f.fault.random_kind().unwrap()));
            }
        }
    }
}

// ----- the rollback variant -----

#[test]
fn rollback_adds_snapshot_and_rollback_pairs_and_nothing_else() {
    for swarm in [false, true] {
        for seed in [0, 19, 453] {
            let plain = scenario_with(seed, swarm);
            let json = if swarm {
                generate_swarm(ROLLBACK, seed)
            } else {
                generate(ROLLBACK, seed)
            };
            let s: Scenario<Request> = serde_json::from_str(&json.unwrap()).unwrap();
            assert_eq!(s.ops, plain.ops);
            let explicit = |f: &TimedFault| {
                matches!(f.fault, Fault::DiskSnapshot { .. } | Fault::Rollback { .. })
            };
            let (pairs, rest): (Vec<_>, Vec<_>) = s.faults.into_iter().partition(explicit);
            assert_eq!(rest, plain.faults, "seed {seed}, swarm {swarm}");
            // The same pairs in both modes, each rollback after its snapshot
            // of the same node, by 1 to 5 s.
            let expected = with_rollbacks(
                Scenario::new(seed, NODES, DEADLINE),
                ROLLBACK_PAIRS,
                ROLLBACK_GAP,
            );
            assert_eq!(pairs, expected.faults);
            for i in 0..ROLLBACK_PAIRS {
                let mut r = rng::stream(seed, Domain::Scenario, i, 5);
                let at = rng::between(&mut r, 0, DEADLINE.0);
                let node = NodeId(rng::between(&mut r, 0, NODES as u64 - 1) as u32);
                let snapshot = pairs
                    .iter()
                    .find(|f| f.at.0 == at && f.fault == Fault::DiskSnapshot { node });
                let rollback = pairs.iter().find(|f| {
                    matches!(f.fault, Fault::Rollback { node: n, .. } if n == node)
                        && (at + ROLLBACK_GAP.0..=at + ROLLBACK_GAP.1).contains(&f.at.0)
                });
                assert!(
                    snapshot.is_some() && rollback.is_some(),
                    "seed {seed}, pair {i}"
                );
            }
        }
    }
    // The servers are the correct ones.
    let json = generate(ROLLBACK, 7).unwrap();
    assert_eq!(
        run(ROLLBACK, &json).unwrap().trace_hash,
        run_with(CORRECT, parse(&json).unwrap()).unwrap().trace_hash
    );
}

/// With variant `rollback`, every failing seed in 0..500 and its invariant.
fn rollback_failures() -> Vec<(u64, String)> {
    (0..500)
        .filter_map(|seed| {
            let outcome = check(ROLLBACK, &generate(ROLLBACK, seed).unwrap()).unwrap();
            match outcome {
                Outcome::Completed => None,
                Outcome::Violation { invariant, .. } if invariant != "linearizability-unknown" => {
                    Some((seed, invariant))
                }
                other => panic!("seed {seed}: {other:?}"),
            }
        })
        .collect()
}

#[test]
fn a_rollback_breaks_correct_servers_and_the_invariants_notice() {
    let failures = rollback_failures();
    println!(
        "rollback: {} of 500 seeds fail: {failures:?}",
        failures.len()
    );
    // Pinned for this build (12 pairs, gap 1 to 5 s): 27 seeds, first 19.
    assert_eq!(failures.len(), 27);
    assert_eq!(failures[0], (19, LEADER_COMPLETENESS.to_string()));
    let others: Vec<(u64, &str)> = failures
        .iter()
        .filter(|(_, inv)| inv != LEADER_COMPLETENESS)
        .map(|(seed, inv)| (*seed, inv.as_str()))
        .collect();
    assert_eq!(
        others,
        [
            (195, ELECTION_SAFETY),
            (427, STATE_MACHINE_SAFETY),
            (487, STATE_MACHINE_SAFETY)
        ]
    );
}

#[test]
fn shrinking_a_rollback_failure_keeps_a_rollback_and_the_invariant() {
    let big = scenario_of(ROLLBACK, 19, false);
    let small = shrink_with(CORRECT, &big).unwrap();
    let outcome = check_with(CORRECT, small.clone()).unwrap();
    assert_eq!(violated(&outcome), Some(LEADER_COMPLETENESS));
    let is_rollback = |f: &TimedFault| matches!(f.fault, Fault::Rollback { .. });
    assert!(small.faults.iter().any(is_rollback));
    // Without the rollbacks the same scenario passes (snapshots alone are
    // invisible to the servers).
    let mut kept = small.clone();
    kept.faults.retain(|f| !is_rollback(f));
    assert_eq!(check_with(CORRECT, kept).unwrap(), Outcome::Completed);
    println!(
        "rollback seed 19 shrinks to {} faults and {} ops: {:#?}",
        small.faults.len(),
        small.ops.len(),
        small.faults
    );
}

// ----- fail-slow nodes -----

/// SlowNode windows added to the normal scenario in the fail-slow test.
const SLOW_WINDOWS: u64 = 4;
/// Their slowdown factors (fail-slow hardware is often tens of times slower).
const SLOW_FACTORS: (u64, u64) = (5, 50);

/// The normal scenario for `seed` plus `SLOW_WINDOWS` SlowNode windows: a
/// random node, start, length (10 ms to 2 s) and factor each, from stream
/// `(i, 6)`, so the normal faults and ops stay the same.
fn with_slow_nodes(mut scenario: Scenario<Request>) -> Scenario<Request> {
    for i in 0..SLOW_WINDOWS {
        let mut r = rng::stream(scenario.seed, Domain::Scenario, i, 6);
        let at = Time(rng::between(&mut r, 0, scenario.deadline.0));
        let node = NodeId(rng::between(&mut r, 0, scenario.nodes as u64 - 1) as u32);
        let duration = Duration(rng::between(&mut r, 10_000, 2_000_000));
        let factor = rng::between(&mut r, SLOW_FACTORS.0, SLOW_FACTORS.1) as u32;
        scenario.faults.push(TimedFault {
            at,
            fault: Fault::SlowNode {
                node,
                duration,
                factor,
            },
        });
    }
    scenario.faults.sort_by_key(|f| f.at); // stable: ties keep generation order
    scenario
}

/// Time from invoke to answer of every answered operation, in microseconds:
/// (all answers, answers other than NotLeader).
fn answer_times(sim: &Simulation<RaftNode>) -> (Vec<u64>, Vec<u64>) {
    let (mut all, mut served) = (Vec::new(), Vec::new());
    for entry in sim.history() {
        if let Some((at, response)) = &entry.returned {
            let took = at.0 - entry.invoked.0;
            all.push(took);
            if !matches!(response, Response::NotLeader { .. }) {
                served.push(took);
            }
        }
    }
    (all, served)
}

fn mean_and_max(times: &[u64]) -> (u64, u64) {
    let sum: u64 = times.iter().sum();
    (
        sum / times.len().max(1) as u64,
        times.iter().copied().max().unwrap_or(0),
    )
}

#[test]
fn correct_servers_stay_safe_with_slow_nodes_but_answer_slower() {
    let (mut normal, mut slow) = ((Vec::new(), Vec::new()), (Vec::new(), Vec::new()));
    for seed in 0..500 {
        for (scenario, into) in [
            (generate_scenario(seed), &mut normal),
            (with_slow_nodes(generate_scenario(seed)), &mut slow),
        ] {
            let (outcome, sim) = finished(CORRECT, scenario);
            assert_eq!(outcome, Outcome::Completed, "seed {seed}");
            assert_eq!(
                linearizability::check_history(sim.history()),
                Ok(()),
                "seed {seed}"
            );
            let (all, served) = answer_times(&sim);
            into.0.extend(all);
            into.1.extend(served);
        }
    }
    let ms = |(mean, max): (u64, u64)| {
        format!(
            "mean {:.1} ms, max {:.1} ms",
            mean as f64 / 1e3,
            max as f64 / 1e3
        )
    };
    println!(
        "answered ops, seeds 0..500: without slow nodes {} ({} answers), with {} ({} answers)",
        ms(mean_and_max(&normal.0)),
        normal.0.len(),
        ms(mean_and_max(&slow.0)),
        slow.0.len()
    );
    println!(
        "answers other than NotLeader: without slow nodes {} ({}), with {} ({})",
        ms(mean_and_max(&normal.1)),
        normal.1.len(),
        ms(mean_and_max(&slow.1)),
        slow.1.len()
    );
    // Slow nodes make answers slower, never faster on average.
    assert!(mean_and_max(&slow.1).0 > mean_and_max(&normal.1).0);
}

// ----- the lease-reads variant -----

const LEASE_READS_BUGS: Bugs = Bugs {
    lease_reads: true,
    ..CORRECT
};

const LEASE_READS_FILE: &str = include_str!("../scenarios/lease-reads.json");

/// The generated scenario without its ClockSkew faults: clocks that keep the
/// lease's assumption.
fn without_skew(mut scenario: Scenario<Request>) -> Scenario<Request> {
    scenario
        .faults
        .retain(|f| !matches!(f.fault, Fault::ClockSkew { .. }));
    scenario
}

#[test]
fn the_lease_is_the_minimum_election_timeout_over_one_plus_the_drift() {
    assert_eq!(node::LEASE, Duration(148_514)); // 150 ms / 1.01, rounded down
}

/// Answer times of the Gets answered with a value, split by how they were
/// served: (from the lease, through the log).
fn get_times(sim: &Simulation<RaftNode>) -> (Vec<u64>, Vec<u64>) {
    let leased: BTreeSet<String> = sim
        .trace()
        .entries
        .iter()
        .filter_map(|e| match &e.event {
            Event::Note { text, .. } => text.strip_prefix(&format!("{}: ", node::LEASE_NOTE)),
            _ => None,
        })
        .map(str::to_string)
        .collect();
    let (mut lease, mut log) = (Vec::new(), Vec::new());
    for entry in sim.history() {
        if let (Request::Get { .. }, Some((at, Response::Value(_)))) =
            (&entry.request, &entry.returned)
        {
            let took = at.0 - entry.invoked.0;
            let id = format!("client {} op {}", entry.id.client.0, entry.id.op);
            if leased.contains(&id) {
                lease.push(took);
            } else {
                log.push(took);
            }
        }
    }
    (lease, log)
}

#[test]
fn lease_reads_are_correct_while_clocks_keep_the_assumption() {
    let (mut lease, mut log, mut correct) = (Vec::new(), Vec::new(), Vec::new());
    for seed in 0..500 {
        let scenario = without_skew(generate_scenario(seed));
        // Completed includes the linearizability check, and Unknown would be
        // a violation of `linearizability-unknown`, so neither happened.
        assert_eq!(
            check_with(LEASE_READS_BUGS, scenario.clone()).unwrap(),
            Outcome::Completed,
            "seed {seed}"
        );
        let (_, sim) = finished(LEASE_READS_BUGS, scenario.clone());
        let (l, g) = get_times(&sim);
        lease.extend(l);
        log.extend(g);
        let (_, sim) = finished(CORRECT, scenario);
        let (none, through_log) = get_times(&sim);
        assert!(none.is_empty());
        correct.extend(through_log);
    }
    let mean = |t: &[u64]| t.iter().sum::<u64>() as f64 / t.len().max(1) as f64 / 1000.0;
    let all: Vec<u64> = lease.iter().chain(&log).copied().collect();
    println!(
        "lease-reads, seeds 0..500 without clock skew: {} Gets from the lease (mean {:.1} ms), {} through the log (mean {:.1} ms); all Gets mean {:.1} ms. correct: {} Gets, mean {:.1} ms",
        lease.len(),
        mean(&lease),
        log.len(),
        mean(&log),
        mean(&all),
        correct.len(),
        mean(&correct)
    );
    assert!(lease.len() > log.len());
    assert!(mean(&all) < mean(&correct));
}

#[test]
fn random_seeds_do_not_break_the_lease_even_with_clock_skew() {
    // Pinned: none of seeds 0..500 fails on the normal scenarios (and hunt
    // finds none in 0..10000). A stale lease read needs the leader cut off,
    // its clock jumped far back (or a voter's far forward), a write done on
    // the new leader and a read sent to the old one, all within about 150
    // ms; `scenarios/lease-reads.json` builds that by hand.
    for seed in 0..500 {
        let outcome = check(LEASE_READS, &generate(LEASE_READS, seed).unwrap()).unwrap();
        assert_eq!(outcome, Outcome::Completed, "seed {seed}");
    }
}

#[test]
fn the_lease_reads_file_fails_only_because_of_its_clock_jump() {
    let outcome = check(LEASE_READS, LEASE_READS_FILE).unwrap();
    assert_eq!(
        violated(&outcome),
        Some(linearizability::LINEARIZABILITY),
        "{outcome:?}"
    );
    assert_eq!(
        check("correct", LEASE_READS_FILE).unwrap(),
        Outcome::Completed
    );
    let scenario = parse(LEASE_READS_FILE).unwrap();
    assert!(
        scenario
            .faults
            .iter()
            .any(|f| matches!(f.fault, Fault::ClockSkew { .. }))
    );
    assert_eq!(
        check_with(LEASE_READS_BUGS, without_skew(scenario)).unwrap(),
        Outcome::Completed
    );
}
