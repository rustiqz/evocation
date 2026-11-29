//! The shrinker, end to end, on a toy cluster with two invariants.
//!
//! Two `Journal` nodes acknowledge appends before fsyncing them, so a crash
//! loses acknowledged data. Each node has its own invariant, `acked-0` and
//! `acked-1`, so a scenario can fail in two distinguishable ways, and the
//! shrinker must not trade one for the other.

use evocation_core::*;
use proptest::prelude::*;
use serde::{Deserialize, Serialize};

/// Appends one byte per request and acknowledges it before any fsync (the bug).
struct Journal;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Append;

impl Node for Journal {
    type Msg = ();
    type Timer = ();
    type Request = Append;
    type Response = ();

    fn on_start(&mut self, _: &mut Ctx<Self>) {}
    fn on_restart(&mut self, _: &mut Ctx<Self>) {}
    fn on_message(&mut self, _: &mut Ctx<Self>, _: NodeId, _: ()) {}
    fn on_timer(&mut self, _: &mut Ctx<Self>, _: ()) {}
    fn on_request(&mut self, ctx: &mut Ctx<Self>, id: RequestId, _: Append) {
        ctx.disk().append("log", b"x".to_vec());
        ctx.respond(id, ());
    }
}

/// Every write node `.0` acknowledged must still be on its disk.
struct AckedWritesSurvive(NodeId, String);

impl AckedWritesSurvive {
    fn new(node: u32) -> Self {
        AckedWritesSurvive(NodeId(node), format!("acked-{node}"))
    }
}

impl Invariant<Journal> for AckedWritesSurvive {
    fn name(&self) -> &str {
        &self.1
    }
    fn check(&mut self, world: &World<Journal>) -> Result<(), String> {
        let acked = world
            .history()
            .filter(|h| h.node == self.0 && h.returned.is_some())
            .count();
        let stored = world
            .disk(self.0)
            .and_then(|d| d.read("log"))
            .map_or(0, |l| l.len());
        match stored < acked {
            true => Err(format!("{acked} writes acknowledged, {stored} on disk")),
            false => Ok(()),
        }
    }
}

/// Run a scenario and report how it failed, as the shrinker wants it.
fn failure(s: &Scenario<Append>) -> Option<Failure> {
    let mut sim = Simulation::new(s.clone(), |_, _| Journal);
    sim.add_invariant(AckedWritesSurvive::new(0));
    sim.add_invariant(AckedWritesSurvive::new(1));
    Failure::of(&sim.run())
}

/// A request to `node` at `ms`.
fn op(ms: u64, node: u32) -> ClientOp<Append> {
    ClientOp {
        at: Time(ms * 1_000),
        client: ClientId(node),
        node: NodeId(node),
        request: Append,
    }
}

fn fault(ms: u64, fault: Fault) -> TimedFault {
    TimedFault {
        at: Time(ms * 1_000),
        fault,
    }
}

fn crash(node: u32) -> Fault {
    Fault::Crash {
        node: NodeId(node),
        down_for: Duration::millis(50),
    }
}

/// Two nodes, a request to each every 100 ms, and random faults from the seed.
fn random_scenario(seed: u64) -> Scenario<Append> {
    let mut s = Scenario::new(seed, 2, Time(2_000_000));
    s.ops = (0..15)
        .flat_map(|i| [op(i * 100, 0), op(i * 100 + 50, 1)])
        .collect();
    s.with_random_faults(8)
}

/// Is `small` what is left of `big` after deleting some items (order kept)?
fn is_subsequence<T: PartialEq>(small: &[T], big: &[T]) -> bool {
    let mut rest = big.iter();
    small.iter().all(|x| rest.any(|y| y == x))
}

#[test]
fn a_removal_that_changes_the_failing_invariant_is_rejected() {
    // Node 0 crashes first and fails `acked-0`. Without that crash, node 1's
    // crash would still fail, but as `acked-1`: a different bug.
    let mut s = Scenario::new(7, 2, Time(2_000_000));
    s.ops = vec![op(0, 0), op(10, 1), op(20, 0), op(30, 1)];
    s.faults = vec![
        fault(100, crash(0)),
        fault(200, crash(1)),
        fault(
            300,
            Fault::Pause {
                node: NodeId(1),
                duration: Duration::millis(10),
            },
        ),
    ];
    assert_eq!(failure(&s).unwrap().invariant, "acked-0");
    let mut without_first = s.clone();
    without_first.faults.remove(0);
    assert_eq!(failure(&without_first).unwrap().invariant, "acked-1");

    let small = shrink(&s, failure).unwrap();
    assert_eq!(small.faults, vec![fault(100, crash(0))]);
    // One acknowledged write to node 0 is all it takes.
    assert_eq!(small.ops.len(), 1);
    assert_eq!(small.ops[0].node, NodeId(0));
    let result = failure(&small).unwrap();
    assert_eq!(result.invariant, "acked-0");
    // The run now ends at the violation.
    assert_eq!(small.deadline, result.time);
    assert_eq!(small.deadline, Time(100_000));
}

#[test]
fn a_passing_scenario_is_an_error() {
    let mut s = Scenario::new(1, 2, Time(1_000_000));
    s.ops = vec![op(0, 0)];
    assert!(failure(&s).is_none());
    assert!(shrink(&s, failure).is_err());
}

#[test]
fn some_random_scenarios_fail_each_invariant() {
    // Otherwise the property test below would prove little.
    let names: Vec<String> = (0..100)
        .filter_map(|seed| failure(&random_scenario(seed)))
        .map(|f| f.invariant)
        .collect();
    assert!(names.iter().any(|n| n == "acked-0"), "{names:?}");
    assert!(names.iter().any(|n| n == "acked-1"), "{names:?}");
}

// ----- the shrinker's logic, with fake run functions -----
//
// A fake run decides failure from which numbered faults and ops a scenario
// holds, so each test can set up exactly the shape it is about.

/// Fault `i` is a pause of node `i` at time `i`; op `i` carries request `i`.
fn numbered(faults: u32, ops: u32) -> Scenario<u32> {
    let mut s = Scenario::new(0, 1, Time(1_000));
    s.faults = (0..faults)
        .map(|i| TimedFault {
            at: Time(i as u64),
            fault: Fault::Pause {
                node: NodeId(i),
                duration: Duration(1),
            },
        })
        .collect();
    s.ops = (0..ops)
        .map(|i| ClientOp {
            at: Time(i as u64),
            client: ClientId(0),
            node: NodeId(0),
            request: i,
        })
        .collect();
    s
}

/// The numbers of the faults a scenario holds.
fn fault_numbers(s: &Scenario<u32>) -> Vec<u32> {
    s.faults
        .iter()
        .map(|f| match f.fault {
            Fault::Pause { node, .. } => node.0,
            _ => unreachable!("numbered scenarios only hold pauses"),
        })
        .collect()
}

fn has_fault(s: &Scenario<u32>, i: u32) -> bool {
    fault_numbers(s).contains(&i)
}

fn has_op(s: &Scenario<u32>, i: u32) -> bool {
    s.ops.iter().any(|op| op.request == i)
}

/// A failure of invariant `bad` at time 500.
fn fail_if(cond: bool) -> Option<Failure> {
    cond.then(|| Failure {
        invariant: "bad".into(),
        time: Time(500),
    })
}

#[test]
fn subset_search_finds_one_cause_where_chunk_removal_would_keep_four() {
    // Fault 0 alone fails, and so do faults 6..=9 together. Chunk removal
    // first drops faults 0..5 (still failing, through 6..=9) and ends with four.
    let run = |s: &Scenario<u32>| fail_if(has_fault(s, 0) || (6..=9).all(|i| has_fault(s, i)));
    let small = shrink(&numbered(10, 0), run).unwrap();
    assert_eq!(fault_numbers(&small), vec![0]);
}

#[test]
fn removing_ops_can_make_faults_removable_so_rounds_repeat() {
    // Fails while fault 5 is present or op 2 is absent. Fault 5 cannot go
    // while op 2 is there, op 2 can go while fault 5 is there; after that, a
    // second round of fault removal takes fault 5 too.
    let run = |s: &Scenario<u32>| fail_if(has_fault(s, 5) || !has_op(s, 2));
    let small = shrink(&numbered(10, 4), run).unwrap();
    assert_eq!(fault_numbers(&small), Vec::<u32>::new());
    assert!(small.ops.is_empty(), "{:?}", small.ops);
}

#[test]
fn an_earlier_deadline_that_changes_the_outcome_is_not_kept() {
    let input = numbered(3, 0);
    // The failure is reported at 500 but needs the run to go on to 1000.
    let passes_early = |s: &Scenario<u32>| fail_if(s.deadline >= Time(1_000));
    assert_eq!(shrink(&input, passes_early).unwrap().deadline, Time(1_000));

    // Same, but stopping early fails a different invariant.
    let other_early = |s: &Scenario<u32>| match s.deadline >= Time(1_000) {
        true => fail_if(true),
        false => Some(Failure {
            invariant: "other".into(),
            time: Time(400),
        }),
    };
    assert_eq!(shrink(&input, other_early).unwrap().deadline, Time(1_000));

    // And when it does not matter, the deadline drops to the violation time.
    let always = |_: &Scenario<u32>| fail_if(true);
    assert_eq!(shrink(&input, always).unwrap().deadline, Time(500));
}

#[test]
fn more_than_twenty_faults_skip_the_subset_search_and_still_shrink() {
    let needed = [3, 17, 25];
    let mut tried: Vec<usize> = Vec::new();
    let small = shrink(&numbered(30, 0), |s| {
        tried.push(s.faults.len());
        fail_if(needed.iter().all(|&i| has_fault(s, i)))
    })
    .unwrap();
    assert_eq!(fault_numbers(&small), needed);
    // Runs: the input (30), then chunk removal: everything (0), then the
    // first half (15 left). A subset search would have tried 1 fault next.
    assert_eq!(&tried[..3], &[30, 0, 15]);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn shrinking_keeps_the_failure_never_grows_and_is_deterministic(seed in any::<u64>()) {
        let input = random_scenario(seed);
        let Some(original) = failure(&input) else {
            prop_assert!(shrink(&input, failure).is_err());
            return Ok(());
        };
        let small = shrink(&input, failure).unwrap();

        // Still fails, and the same invariant.
        let now = failure(&small);
        prop_assert_eq!(now.map(|f| f.invariant), Some(original.invariant.clone()));

        // Never larger: only deletions, and an earlier or equal deadline.
        prop_assert!(is_subsequence(&small.faults, &input.faults));
        prop_assert!(is_subsequence(&small.ops, &input.ops));
        prop_assert!(small.deadline <= input.deadline);
        prop_assert_eq!(
            (small.seed, small.nodes, small.max_events, small.net, small.torn_writes),
            (input.seed, input.nodes, input.max_events, input.net, input.torn_writes)
        );

        // Shrinking again from the same input gives the identical scenario.
        prop_assert_eq!(&shrink(&input, failure).unwrap(), &small);

        // Every remaining fault is needed for this failure.
        for i in 0..small.faults.len() {
            let mut less = small.clone();
            less.faults.remove(i);
            let same = failure(&less).is_some_and(|f| f.invariant == original.invariant);
            prop_assert!(!same, "fault {} could still be removed", i);
        }
    }
}
