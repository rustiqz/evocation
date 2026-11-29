//! `Event::State`: logged after a handler only when `describe()` changed, and
//! logged again after a restart because a crash clears the remembered state.

use evocation_core::*;
use serde_json::{Value, json};

/// Ticks every 100 ms and shows `ticks / 2`, so its state changes only on
/// every other tick. With `show == false` it has nothing to show.
struct Ticker {
    ticks: u64,
    show: bool,
}

impl Node for Ticker {
    type Msg = ();
    type Timer = ();
    type Request = ();
    type Response = ();
    fn on_start(&mut self, ctx: &mut Ctx<Self>) {
        ctx.set_timer(Duration::millis(100), ());
    }
    fn on_restart(&mut self, ctx: &mut Ctx<Self>) {
        ctx.set_timer(Duration::millis(100), ());
    }
    fn on_message(&mut self, _: &mut Ctx<Self>, _: NodeId, _: ()) {}
    fn on_request(&mut self, _: &mut Ctx<Self>, _: RequestId, _: ()) {}
    fn on_timer(&mut self, ctx: &mut Ctx<Self>, _: ()) {
        self.ticks += 1;
        ctx.set_timer(Duration::millis(100), ());
    }
    fn describe(&self) -> Value {
        if self.show {
            json!({ "half": self.ticks / 2 })
        } else {
            Value::Null
        }
    }
}

/// Run one ticker for 1 s with these faults.
fn run(show: bool, faults: Vec<TimedFault>) -> Trace {
    let mut scenario = Scenario::<()>::new(0, 1, Time(1_000_000));
    scenario.faults = faults;
    let mut sim = Simulation::new(scenario, move |_, _| Ticker { ticks: 0, show });
    assert_eq!(sim.run(), Outcome::Completed);
    sim.into_trace()
}

/// Every state event: (time in ms, shown value).
fn states(trace: &Trace) -> Vec<(u64, u64)> {
    trace
        .entries
        .iter()
        .filter_map(|e| match &e.event {
            Event::State { node, state } => {
                assert_eq!(*node, NodeId(0));
                Some((e.time.0 / 1000, state["half"].as_u64().unwrap()))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn state_is_logged_only_when_it_changes() {
    // Ten ticks at 100..1000 ms; the shown value moves on every second tick.
    let trace = run(true, vec![]);
    assert_eq!(
        states(&trace),
        [(0, 0), (200, 1), (400, 2), (600, 3), (800, 4), (1000, 5)]
    );
}

#[test]
fn state_is_logged_again_after_a_restart_even_if_unchanged() {
    // Crash at 50 ms (state still 0), back at 150 ms: the new node's state is
    // 0 as well, but the crash cleared it, so it is logged again.
    let crash = TimedFault {
        at: Time(50_000),
        fault: Fault::Crash {
            node: NodeId(0),
            down_for: Duration::millis(100),
        },
    };
    let trace = run(true, vec![crash]);
    // After the restart the ticks are at 250, 350, ... ms.
    assert_eq!(
        states(&trace),
        [(0, 0), (150, 0), (350, 1), (550, 2), (750, 3), (950, 4)]
    );
    // The re-logged state comes straight after the restart.
    let restart = trace
        .entries
        .iter()
        .position(|e| matches!(e.event, Event::Restart { .. }))
        .unwrap();
    assert!(matches!(
        trace.entries[restart + 1..]
            .iter()
            .find(|e| !matches!(e.event, Event::TimerSet { .. }))
            .map(|e| &e.event),
        Some(Event::State { .. })
    ));
}

#[test]
fn a_pause_does_not_clear_the_state() {
    let pause = TimedFault {
        at: Time(50_000),
        fault: Fault::Pause {
            node: NodeId(0),
            duration: Duration::millis(100),
        },
    };
    // The timer due at 100 ms fires on resume at 150 ms; no state is repeated.
    let trace = run(true, vec![pause]);
    assert_eq!(
        states(&trace),
        [(0, 0), (250, 1), (450, 2), (650, 3), (850, 4)]
    );
}

#[test]
fn a_node_without_describe_logs_no_state() {
    let crash = TimedFault {
        at: Time(50_000),
        fault: Fault::Crash {
            node: NodeId(0),
            down_for: Duration::millis(100),
        },
    };
    let trace = run(false, vec![crash]);
    assert!(states(&trace).is_empty());
}
