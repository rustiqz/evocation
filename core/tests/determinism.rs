//! The most important tests in the project: a scenario always plays out the same
//! way. A small chatty node exercises timers, messages, requests, disk and RNG.

use evocation_core::*;
use proptest::prelude::*;
use serde::Serialize;

/// Pings a random peer on a timer and durably counts the pings it receives.
#[derive(Default)]
struct Chatter {
    received: u64,
}

#[derive(Clone, Serialize)]
struct Ping(u64);
#[derive(Clone, Serialize)]
struct Tick;
#[derive(Clone, Serialize, serde::Deserialize)]
struct Read;

impl Chatter {
    fn arm(&self, ctx: &mut Ctx<Self>) {
        let wait = ctx.rand_range(5..50);
        ctx.set_timer(Duration::millis(wait), Tick);
    }
}

impl Node for Chatter {
    type Msg = Ping;
    type Timer = Tick;
    type Request = Read;
    type Response = u64;

    fn on_start(&mut self, ctx: &mut Ctx<Self>) {
        self.arm(ctx);
    }
    fn on_restart(&mut self, ctx: &mut Ctx<Self>) {
        self.received = ctx.disk().read_json("received").unwrap_or(0);
        self.arm(ctx);
    }
    fn on_message(&mut self, ctx: &mut Ctx<Self>, _from: NodeId, _msg: Ping) {
        self.received += 1;
        ctx.disk().write_json("received", &self.received);
        if self.received.is_multiple_of(3) {
            ctx.disk().fsync(); // deliberately lazy, so crashes can lose counts
        }
    }
    fn on_request(&mut self, ctx: &mut Ctx<Self>, id: RequestId, _req: Read) {
        ctx.respond(id, self.received);
    }
    fn on_timer(&mut self, ctx: &mut Ctx<Self>, _t: Tick) {
        if !ctx.peers().is_empty() {
            let i = ctx.rand_range(0..ctx.peers().len() as u64) as usize;
            let (peer, now) = (ctx.peers()[i], ctx.now().0);
            ctx.send(peer, Ping(now));
        }
        self.arm(ctx);
    }
}

/// A hostile scenario: lossy network, torn writes, many faults, client reads.
fn scenario(seed: u64) -> Scenario<Read> {
    let mut s = Scenario::new(seed, 3, Time(5_000_000));
    s.net.drop_ppm = 50_000;
    s.net.dup_ppm = 50_000;
    s.torn_writes = true;
    s.ops = (0..20)
        .map(|i| ClientOp {
            at: Time(i * 200_000),
            client: ClientId((i % 2) as u32),
            node: NodeId((i % 3) as u32),
            request: Read,
        })
        .collect();
    s.with_random_faults(15)
}

fn run(s: Scenario<Read>) -> (Outcome, Trace) {
    let mut sim = Simulation::new(s, |_, _| Chatter::default());
    let outcome = sim.run();
    (outcome, sim.trace().clone())
}

/// How `Trace::hash` was first defined: FNV-1a over the whole JSON-lines text.
/// The streaming version must give exactly this value, or old hashes break.
fn original_hash(trace: &Trace) -> u64 {
    trace
        .to_json_lines()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325, |h, b| {
            (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3)
        })
}

#[test]
fn hash_of_an_empty_trace_matches_its_original_definition() {
    let empty = Trace::default();
    assert_eq!(empty.hash(), original_hash(&empty));
    assert_eq!(empty.hash(), 0xcbf2_9ce4_8422_2325); // FNV-1a of no bytes
}

proptest! {
    #[test]
    fn hash_matches_its_original_definition(seed in any::<u64>()) {
        let (_, trace) = run(scenario(seed));
        prop_assert_eq!(trace.hash(), original_hash(&trace));
    }

    #[test]
    fn same_seed_same_trace(seed in any::<u64>()) {
        let (a_out, a) = run(scenario(seed));
        let (b_out, b) = run(scenario(seed));
        prop_assert_eq!(a_out, b_out);
        // Byte-identical, which is the project's core promise.
        prop_assert_eq!(a.to_json_lines(), b.to_json_lines());
    }

    #[test]
    fn saved_scenario_replays_identically(seed in any::<u64>()) {
        let original = scenario(seed);
        let saved = serde_json::to_string(&original).unwrap();
        let loaded: Scenario<Read> = serde_json::from_str(&saved).unwrap();
        prop_assert_eq!(run(original).1.hash(), run(loaded).1.hash());
    }

    /// Every kind of event the chatty node produces survives a JSON round trip.
    #[test]
    fn trace_survives_json_lines(seed in any::<u64>()) {
        let (_, trace) = run(scenario(seed));
        prop_assert_eq!(Trace::from_json_lines(&trace.to_json_lines()), Ok(trace));
    }

    #[test]
    fn time_never_goes_backwards(seed in any::<u64>()) {
        let (_, trace) = run(scenario(seed));
        prop_assert!(trace.entries.windows(2).all(|w| w[0].time <= w[1].time));
    }

    #[test]
    fn healthy_network_delivers_everything_exactly_once(seed in any::<u64>()) {
        let mut s = Scenario::<Read>::new(seed, 3, Time(1_000_000));
        s.max_events = u64::MAX;
        let (_, trace) = run(s);
        // Count messages sent early enough to arrive before the deadline.
        let cutoff = Time(1_000_000 - NetConfig::default().delay_max.0);
        let sent = trace.entries.iter()
            .filter(|e| e.time <= cutoff && matches!(e.event, Event::Sent { .. }))
            .count();
        let delivered = trace.entries.iter()
            .filter(|e| matches!(e.event, Event::Delivered { .. }))
            .count();
        let all_sent = trace.entries.iter()
            .filter(|e| matches!(e.event, Event::Sent { .. }))
            .count();
        prop_assert!(delivered >= sent && delivered <= all_sent);
        let lost = trace.entries.iter()
            .any(|e| matches!(e.event, Event::Dropped { .. } | Event::Duplicated { .. }));
        prop_assert!(!lost);
    }
}

#[test]
fn different_seeds_differ() {
    assert_ne!(run(scenario(1)).1.hash(), run(scenario(2)).1.hash());
}

#[test]
fn faults_actually_happen() {
    // Guards against a test that passes only because nothing interesting runs.
    let mut seen = [false; 5];
    for seed in 0..30 {
        for e in run(scenario(seed)).1.entries {
            match e.event {
                Event::Crash { .. } => seen[0] = true,
                Event::Restart { .. } => seen[1] = true,
                Event::Resume { .. } => seen[2] = true,
                Event::Heal { .. } => seen[3] = true,
                Event::CrashLost { .. } => seen[4] = true,
                _ => {}
            }
        }
    }
    assert_eq!(seen, [true; 5]);
}
