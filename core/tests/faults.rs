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

/// Writes and fsyncs a record when it first starts, never again.
struct Saver;

impl Node for Saver {
    type Msg = ();
    type Timer = ();
    type Request = ();
    type Response = ();
    fn on_start(&mut self, ctx: &mut Ctx<Self>) {
        ctx.disk().write("data", vec![7]);
        ctx.disk().fsync();
    }
    fn on_restart(&mut self, _: &mut Ctx<Self>) {}
    fn on_message(&mut self, _: &mut Ctx<Self>, _: NodeId, _: ()) {}
    fn on_request(&mut self, _: &mut Ctx<Self>, _: RequestId, _: ()) {}
    fn on_timer(&mut self, _: &mut Ctx<Self>, _: ()) {}
}

/// Run one `Saver` with these faults; return its durable record and the trace.
fn saver_run(faults: Vec<TimedFault>) -> (Option<Vec<u8>>, Trace) {
    let mut s = Scenario::<()>::new(0, 1, Time(1_000_000));
    s.faults = faults;
    let mut sim = Simulation::new(s, |_, _| Saver);
    sim.run();
    let data = sim.disk(NodeId(0)).unwrap().read_durable("data");
    (data.map(<[u8]>::to_vec), sim.trace().clone())
}

fn kinds(trace: &Trace) -> Vec<&'static str> {
    trace
        .entries
        .iter()
        .filter_map(|e| match e.event {
            Event::Crash { .. } => Some("crash"),
            Event::DiskWiped { .. } => Some("wiped"),
            Event::Restart { .. } => Some("restart"),
            _ => None,
        })
        .collect()
}

#[test]
fn amnesia_erases_durable_data() {
    let amnesia = TimedFault {
        at: Time(50_000),
        fault: Fault::Amnesia {
            node: NodeId(0),
            down_for: Duration::millis(10),
        },
    };
    // A plain crash keeps fsynced data; amnesia does not.
    let mut crash = amnesia.clone();
    crash.fault = Fault::Crash {
        node: NodeId(0),
        down_for: Duration::millis(10),
    };
    assert_eq!(saver_run(vec![crash]).0, Some(vec![7]));

    let (data, trace) = saver_run(vec![amnesia]);
    assert_eq!(data, None);
    assert_eq!(kinds(&trace), ["crash", "wiped", "restart"]);
    let restart = trace
        .entries
        .iter()
        .find(|e| matches!(e.event, Event::Restart { .. }))
        .unwrap();
    assert_eq!(restart.time, Time(60_000));
}

#[test]
fn amnesia_on_a_down_node_is_ignored() {
    let (data, trace) = saver_run(vec![
        TimedFault {
            at: Time(50_000),
            fault: Fault::Crash {
                node: NodeId(0),
                down_for: Duration::millis(100),
            },
        },
        TimedFault {
            at: Time(80_000),
            fault: Fault::Amnesia {
                node: NodeId(0),
                down_for: Duration::millis(10),
            },
        },
    ]);
    assert_eq!(data, Some(vec![7]));
    assert_eq!(kinds(&trace), ["crash", "restart"]);
}

#[test]
fn generated_scenarios_never_contain_amnesia() {
    for nodes in 1..=5 {
        for seed in 0..200 {
            let s = Scenario::<()>::new(seed, nodes, Time(10_000_000)).with_random_faults(30);
            assert!(
                !s.faults
                    .iter()
                    .any(|f| matches!(f.fault, Fault::Amnesia { .. })),
                "seed {seed}, {nodes} nodes"
            );
        }
    }
}
