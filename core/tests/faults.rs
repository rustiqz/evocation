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
fn generated_scenarios_never_contain_explicit_only_faults() {
    for nodes in 1..=5 {
        for seed in 0..200 {
            let quiet = || Scenario::<()>::new(seed, nodes, Time(10_000_000));
            let normal = quiet().with_random_faults(30);
            let swarm = quiet().with_swarm_faults();
            for f in normal.faults.iter().chain(&swarm.faults) {
                assert!(
                    !matches!(
                        f.fault,
                        Fault::Amnesia { .. }
                            | Fault::LyingDisk { .. }
                            | Fault::DiskSnapshot { .. }
                            | Fault::Rollback { .. }
                    ),
                    "seed {seed}, {nodes} nodes: {f:?}"
                );
            }
        }
    }
}

/// 100 ms after every start or restart, writes a record and fsyncs it.
struct Syncer;

impl Node for Syncer {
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
        ctx.disk().write("data", vec![7]);
        ctx.disk().fsync();
    }
}

/// Run one `Syncer` until `deadline` (in ms) with these faults (at, fault in
/// ms); return its durable record and the disk-related events of the trace.
fn syncer_run(deadline: u64, faults: Vec<(u64, Fault)>) -> (Option<Vec<u8>>, Vec<String>) {
    let mut s = Scenario::<()>::new(0, 1, Time(deadline * 1000));
    s.faults = faults
        .into_iter()
        .map(|(at, fault)| TimedFault {
            at: Time(at * 1000),
            fault,
        })
        .collect();
    let mut sim = Simulation::new(s, |_, _| Syncer);
    sim.run();
    let data = sim.disk(NodeId(0)).unwrap().read_durable("data");
    let events = sim
        .trace()
        .entries
        .iter()
        .filter_map(|e| match &e.event {
            Event::Fsync { .. } => Some("fsync".to_string()),
            Event::FsyncLied { unsaved, .. } => Some(format!("lied {unsaved}")),
            Event::LyingDiskStart { .. } => Some("lying".into()),
            Event::LyingDiskEnd { .. } => Some("honest".into()),
            Event::Crash { .. } => Some("crash".into()),
            Event::CrashLost { kept, lost, .. } => Some(format!("lost {lost} kept {kept}")),
            _ => None,
        })
        .collect();
    (data.map(<[u8]>::to_vec), events)
}

fn lying(duration_ms: u64) -> Fault {
    Fault::LyingDisk {
        node: NodeId(0),
        duration: Duration::millis(duration_ms),
    }
}

fn crash(down_ms: u64) -> Fault {
    Fault::Crash {
        node: NodeId(0),
        down_for: Duration::millis(down_ms),
    }
}

#[test]
fn a_lying_fsync_saves_nothing_and_a_crash_loses_the_writes() {
    // Lying from 50 to 250 ms; the fsync at 100 ms lies; power cut at 150 ms.
    let (data, events) = syncer_run(1000, vec![(50, lying(200)), (150, crash(2000))]);
    assert_eq!(data, None);
    assert_eq!(
        events,
        ["lying", "lied 1", "crash", "lost 1 kept 0", "honest"]
    );
    // Without the lie, the same crash keeps the record.
    let (data, events) = syncer_run(1000, vec![(150, crash(2000))]);
    assert_eq!(data, Some(vec![7]));
    assert_eq!(events, ["fsync", "crash"]);
}

/// Writes and fsyncs at 100 ms, then only fsyncs at 300 ms.
struct Late;

impl Node for Late {
    type Msg = ();
    type Timer = bool;
    type Request = ();
    type Response = ();
    fn on_start(&mut self, ctx: &mut Ctx<Self>) {
        ctx.set_timer(Duration::millis(100), true);
        ctx.set_timer(Duration::millis(300), false);
    }
    fn on_restart(&mut self, _: &mut Ctx<Self>) {}
    fn on_message(&mut self, _: &mut Ctx<Self>, _: NodeId, _: ()) {}
    fn on_request(&mut self, _: &mut Ctx<Self>, _: RequestId, _: ()) {}
    fn on_timer(&mut self, ctx: &mut Ctx<Self>, write: bool) {
        if write {
            ctx.disk().write("data", vec![7]);
        }
        ctx.disk().fsync();
    }
}

#[test]
fn an_honest_fsync_after_the_window_saves_the_pending_writes() {
    // Lying from 50 to 150 ms: the fsync at 100 ms saves nothing, the one
    // at 300 ms saves the write it left pending.
    let durable_at = |deadline_ms: u64| {
        let mut s = Scenario::<()>::new(0, 1, Time(deadline_ms * 1000));
        s.faults.push(TimedFault {
            at: Time(50_000),
            fault: lying(100),
        });
        let mut sim = Simulation::new(s, |_, _| Late);
        sim.run();
        let kinds: Vec<_> = sim
            .trace()
            .entries
            .iter()
            .filter_map(|e| match &e.event {
                Event::Fsync { .. } => Some("fsync".to_string()),
                Event::FsyncLied { unsaved, .. } => Some(format!("lied {unsaved}")),
                Event::LyingDiskEnd { .. } => Some("honest".into()),
                _ => None,
            })
            .collect();
        let data = sim.disk(NodeId(0)).unwrap().read_durable("data");
        (data.map(<[u8]>::to_vec), kinds)
    };
    assert_eq!(
        durable_at(200),
        (None, vec!["lied 1".into(), "honest".into()])
    );
    assert_eq!(
        durable_at(1000),
        (
            Some(vec![7]),
            vec!["lied 1".into(), "honest".into(), "fsync".into()]
        )
    );
}

#[test]
fn lying_disk_on_a_down_node_is_ignored() {
    // Down from 50 to 550 ms; the window at 60 ms is ignored, so the fsync
    // at 650 ms is honest.
    let (data, events) = syncer_run(1000, vec![(50, crash(500)), (60, lying(5000))]);
    assert_eq!(data, Some(vec![7]));
    assert_eq!(events, ["crash", "fsync"]);
}

/// Every 100 ms: counts up, saves the count as "a" with an fsync, then writes
/// it as "b" without one (so "b" is always pending between handlers). After a
/// restart it carries on from the saved "a" and notes where it started.
#[derive(Default)]
struct Ticker {
    count: u8,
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
        self.count = ctx.disk().read("a").map_or(0, |a| a[0]);
        ctx.note(format!("restored {}", self.count));
        ctx.set_timer(Duration::millis(100), ());
    }
    fn on_message(&mut self, _: &mut Ctx<Self>, _: NodeId, _: ()) {}
    fn on_request(&mut self, _: &mut Ctx<Self>, _: RequestId, _: ()) {}
    fn on_timer(&mut self, ctx: &mut Ctx<Self>, _: ()) {
        self.count += 1;
        ctx.disk().write("a", vec![self.count]);
        ctx.disk().fsync();
        ctx.disk().write("b", vec![self.count]);
        ctx.set_timer(Duration::millis(100), ());
    }
}

/// Run one `Ticker` until `deadline` ms with faults at the given ms; return
/// its durable "a" and "b" and the snapshot, rollback and note events.
fn ticker_run(
    deadline: u64,
    faults: Vec<(u64, Fault)>,
) -> (Option<Vec<u8>>, Option<Vec<u8>>, Vec<String>) {
    let mut s = Scenario::<()>::new(0, 1, Time(deadline * 1000));
    s.faults = faults
        .into_iter()
        .map(|(at, fault)| TimedFault {
            at: Time(at * 1000),
            fault,
        })
        .collect();
    let mut sim = Simulation::new(s, |_, _| Ticker::default());
    sim.run();
    let disk = sim.disk(NodeId(0)).unwrap();
    let (a, b) = (disk.read_durable("a"), disk.read_durable("b"));
    let events = sim
        .trace()
        .entries
        .iter()
        .filter_map(|e| match &e.event {
            Event::DiskSnapshot { .. } => Some("snapshot".to_string()),
            Event::DiskRolledBack { .. } => Some("rolled back".into()),
            Event::Crash { .. } => Some("crash".into()),
            Event::Note { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    (a.map(<[u8]>::to_vec), b.map(<[u8]>::to_vec), events)
}

fn snapshot() -> Fault {
    Fault::DiskSnapshot { node: NodeId(0) }
}

fn rollback(down_ms: u64) -> Fault {
    Fault::Rollback {
        node: NodeId(0),
        down_for: Duration::millis(down_ms),
    }
}

#[test]
fn a_rollback_restores_the_snapshot_exactly() {
    // Ticks at 100..500 ms save 1..5. At 350 ms the durable state is a = 3
    // and b = 2 (b = 3 is still pending, so the snapshot leaves it out). The
    // rollback at 550 ms brings exactly that back, though a = 5 and b = 4
    // were durable by then.
    let (a, b, events) = ticker_run(560, vec![(350, snapshot()), (550, rollback(1000))]);
    assert_eq!((a, b), (Some(vec![3]), Some(vec![2])));
    assert_eq!(events, ["snapshot", "crash", "rolled back"]);
    // After the restart the node carries on from the old state.
    let (a, _, events) = ticker_run(800, vec![(350, snapshot()), (550, rollback(50))]);
    assert_eq!(events, ["snapshot", "crash", "rolled back", "restored 3"]);
    assert_eq!(a, Some(vec![5])); // ticks at 700 and 800 ms: 4, 5
}

#[test]
fn a_rollback_without_a_snapshot_or_on_a_down_node_is_ignored() {
    let (a, _, events) = ticker_run(560, vec![(350, rollback(1000))]);
    assert_eq!(a, Some(vec![5]));
    assert!(events.is_empty(), "{events:?}");
    // Down from 320 to 820 ms: the rollback at 400 ms does nothing.
    let crash = Fault::Crash {
        node: NodeId(0),
        down_for: Duration::millis(500),
    };
    let (a, _, events) = ticker_run(
        1000,
        vec![(150, snapshot()), (320, crash), (400, rollback(10))],
    );
    assert_eq!(events, ["snapshot", "crash", "restored 3"]);
    assert_eq!(a, Some(vec![4])); // tick at 920 ms
}

#[test]
fn a_snapshot_ignores_pending_writes_even_in_a_lying_window() {
    // Lying from 250 to 450 ms: the ticks at 300 and 400 ms only seem saved,
    // so the snapshot at 420 ms holds the last honest save (a = 2, b = 1).
    let faults = vec![
        (
            250,
            Fault::LyingDisk {
                node: NodeId(0),
                duration: Duration::millis(200),
            },
        ),
        (420, snapshot()),
        (550, rollback(1000)),
    ];
    let (a, b, _) = ticker_run(560, faults);
    assert_eq!((a, b), (Some(vec![2]), Some(vec![1])));
}
