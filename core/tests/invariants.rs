//! Invariants and replay, end to end, with a deliberately buggy toy node.
//!
//! The `Journal` acknowledges a request after *writing* to disk but before
//! *fsyncing*. A crash then loses data the client was told is safe. The
//! invariant `acked-writes-survive` notices, and the same seed finds the same
//! bug every time.

use evocation_core::*;
use proptest::prelude::*;
use serde::{Deserialize, Serialize};

/// Appends one byte to its log per request and says "ok".
struct Journal {
    /// The bug switch: fsync before acknowledging?
    sync: bool,
}

#[derive(Clone, Serialize, Deserialize)]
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
        if self.sync {
            ctx.disk().fsync();
        }
        ctx.respond(id, ());
    }
}

/// Every acknowledged request must still be in the node's log.
struct AckedWritesSurvive;

impl Invariant<Journal> for AckedWritesSurvive {
    fn name(&self) -> &str {
        "acked-writes-survive"
    }
    fn check(&mut self, world: &World<Journal>) -> Result<(), String> {
        for id in world.nodes() {
            let acked = world
                .history()
                .filter(|h| h.node == id && h.returned.is_some())
                .count();
            let stored = world
                .disk(id)
                .and_then(|d| d.read("log"))
                .map_or(0, |l| l.len());
            if stored < acked {
                return Err(format!("{acked} writes acknowledged, {stored} on disk"));
            }
        }
        Ok(())
    }
}

/// One node, a request every 100 ms, and some random faults (which include
/// crashes). A single node also exercises `with_random_faults` at its edge.
fn scenario(seed: u64) -> Scenario<Append> {
    let mut s = Scenario::new(seed, 1, Time(2_000_000));
    s.ops = (0..15)
        .map(|i| ClientOp {
            at: Time(i * 100_000),
            client: ClientId(0),
            node: NodeId(0),
            request: Append,
        })
        .collect();
    s.with_random_faults(6)
}

fn run(s: Scenario<Append>, sync: bool) -> (Outcome, Trace) {
    let mut sim = Simulation::new(s, move |_, _| Journal { sync });
    sim.add_invariant(AckedWritesSurvive);
    let outcome = sim.run();
    (outcome, sim.trace().clone())
}

const SEEDS: std::ops::Range<u64> = 0..200;

fn first_failing_seed() -> u64 {
    SEEDS
        .into_iter()
        .find(|&seed| matches!(run(scenario(seed), false).0, Outcome::Violation { .. }))
        .expect("some seed in 0..200 should lose an acknowledged write")
}

#[test]
fn a_failing_seed_is_found_and_reproduces_exactly() {
    let seed = first_failing_seed();
    let (outcome, trace) = run(scenario(seed), false);

    let Outcome::Violation {
        invariant,
        event_index,
        time,
        ..
    } = &outcome
    else {
        unreachable!("the seed was chosen because it violates");
    };
    assert_eq!(invariant, "acked-writes-survive");

    // The violation is the last thing in the trace, and the report points at it.
    assert_eq!(*event_index, trace.entries.len() - 1);
    let last = trace.entries.last().unwrap();
    assert!(
        matches!(&last.event, Event::Violation { invariant, .. } if invariant == "acked-writes-survive")
    );
    assert_eq!(last.time, *time);

    // Replay from the seed: same violation, byte-identical trace.
    let (again, again_trace) = run(scenario(seed), false);
    assert_eq!(outcome, again);
    assert_eq!(trace.to_json_lines(), again_trace.to_json_lines());

    // Replay from the scenario saved as JSON: also identical.
    let saved = serde_json::to_string(&scenario(seed)).unwrap();
    let loaded: Scenario<Append> = serde_json::from_str(&saved).unwrap();
    let (from_file, from_file_trace) = run(loaded, false);
    assert_eq!(outcome, from_file);
    assert_eq!(trace.to_json_lines(), from_file_trace.to_json_lines());
}

#[test]
fn syncing_before_acknowledging_fixes_it() {
    // Same seeds, same faults: with the fsync, no run violates anything.
    for seed in SEEDS {
        let (outcome, _) = run(scenario(seed), true);
        assert!(!matches!(outcome, Outcome::Violation { .. }), "seed {seed}");
    }
}

#[test]
fn a_finished_run_stays_finished() {
    let seed = first_failing_seed();
    let mut sim = Simulation::new(scenario(seed), |_, _| Journal { sync: false });
    sim.add_invariant(AckedWritesSurvive);
    let outcome = sim.run();
    let len = sim.trace().entries.len();
    assert_eq!(sim.step(), Some(outcome)); // same answer, nothing more recorded
    assert_eq!(sim.trace().entries.len(), len);
}

#[test]
fn invariants_run_in_registration_order() {
    struct Always(&'static str);
    impl Invariant<Journal> for Always {
        fn name(&self) -> &str {
            self.0
        }
        fn check(&mut self, _: &World<Journal>) -> Result<(), String> {
            Err("no".into())
        }
    }
    let mut sim = Simulation::new(scenario(0), |_, _| Journal { sync: true });
    sim.add_invariant(Always("first"));
    sim.add_invariant(Always("second"));
    match sim.run() {
        Outcome::Violation { invariant, .. } => assert_eq!(invariant, "first"),
        other => panic!("expected a violation, got {other:?}"),
    }
}

#[test]
fn bad_trace_line_is_reported_with_its_number() {
    let good = run(scenario(0), true).1.to_json_lines();
    let broken = format!("{good}not json\n");
    let line = good.lines().count() + 1;
    let err = Trace::from_json_lines(&broken).unwrap_err();
    assert!(err.starts_with(&format!("line {line}:")), "{err}");
}

proptest! {
    /// Writing a trace out and reading it back loses nothing, including the
    /// final `Violation` entry when there is one.
    #[test]
    fn trace_survives_json_lines(seed in any::<u64>(), sync in any::<bool>()) {
        let (_, trace) = run(scenario(seed), sync);
        let back = Trace::from_json_lines(&trace.to_json_lines());
        prop_assert_eq!(back, Ok(trace));
    }
}

#[test]
fn invariants_are_checked_after_every_single_step() {
    use std::{cell::Cell, rc::Rc};

    /// Passes always, but counts how often it was asked.
    struct Counter(Rc<Cell<u64>>);
    impl Invariant<Journal> for Counter {
        fn name(&self) -> &str {
            "counter"
        }
        fn check(&mut self, _: &World<Journal>) -> Result<(), String> {
            self.0.set(self.0.get() + 1);
            Ok(())
        }
    }

    let calls = Rc::new(Cell::new(0));
    let mut sim = Simulation::new(scenario(0), |_, _| Journal { sync: true });
    sim.add_invariant(Counter(calls.clone()));

    let mut steps = 0;
    while sim.step().is_none() {
        steps += 1;
        assert_eq!(calls.get(), steps, "after step {steps}");
    }
    assert!(
        steps > 10,
        "only {steps} steps: the test would prove little"
    );
}
