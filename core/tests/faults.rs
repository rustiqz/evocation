//! Behaviour of individual faults, checked with a node that only runs one timer.

use evocation_core::*;

struct Alarm;

impl Node for Alarm {
    type Msg = ();
    type Timer = ();
    type Request = ();
    type Response = ();
    fn on_start(&mut self, ctx: &mut Ctx<Self>) {
        ctx.set_timer(Duration::millis(100), ());
    }
    fn on_restart(&mut self, _: &mut Ctx<Self>) {}
    fn on_message(&mut self, _: &mut Ctx<Self>, _: NodeId, _: ()) {}
    fn on_request(&mut self, _: &mut Ctx<Self>, _: RequestId, _: ()) {}
    fn on_timer(&mut self, _: &mut Ctx<Self>, _: ()) {}
}

/// Run one node with one fault at 50 ms; return when the timer fired, if ever.
fn fired_at(fault: Fault) -> Option<Time> {
    let mut s = Scenario::<()>::new(0, 1, Time(1_000_000));
    s.faults.push(TimedFault {
        at: Time(50_000),
        fault,
    });
    let mut sim = Simulation::new(s, |_, _| Alarm);
    sim.run();
    sim.trace()
        .entries
        .iter()
        .find(|e| matches!(e.event, Event::TimerFired { .. }))
        .map(|e| e.time)
}

#[test]
fn pause_delays_a_due_timer_until_resume() {
    let fault = Fault::Pause {
        node: NodeId(0),
        duration: Duration::millis(300),
    };
    assert_eq!(fired_at(fault), Some(Time(350_000)));
}

#[test]
fn crash_destroys_timers() {
    let fault = Fault::Crash {
        node: NodeId(0),
        down_for: Duration::millis(10),
    };
    assert_eq!(fired_at(fault), None);
}
