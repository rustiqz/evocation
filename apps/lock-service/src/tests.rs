//! Tests for the lock service. Seeds 0..1000 are the project's standard range.

use super::*;
use evocation_core::{ClientId, ClientOp, Endpoint, Event, Fault, Outcome, TimedFault, Trace};
use std::collections::{BTreeMap, BTreeSet};

const SEEDS: std::ops::Range<u64> = 0..1000;
const FENCED: Config = Config {
    fenced: true,
    coordinator_fsync: true,
};

/// Run the app's own variant on the scenario generated from `seed`.
fn report(variant: &str, seed: u64) -> RunReport {
    run(variant, &generate(variant, seed).unwrap()).unwrap()
}

/// Texts of the resource's notes that start with `prefix`, one per write.
fn count_notes(trace: &Trace, prefix: &str) -> usize {
    trace
        .entries
        .iter()
        .filter(|e| matches!(&e.event, Event::Note { text, .. } if text.starts_with(prefix)))
        .count()
}

/// Index of the first entry satisfying `pred`.
fn first(trace: &Trace, pred: impl Fn(&Event) -> bool) -> Option<usize> {
    trace.entries.iter().position(|e| pred(&e.event))
}

/// What the coordinator sent in each `Granted` reply, in order. Read from
/// `Sent` events, so network duplicates are not counted twice.
fn granted_tokens(trace: &Trace) -> Vec<u64> {
    trace
        .entries
        .iter()
        .filter_map(|e| match &e.event {
            Event::Sent { from, payload, .. } if *from == Endpoint::Node(COORDINATOR) => {
                payload["Granted"]["token"].as_u64()
            }
            _ => None,
        })
        .collect()
}

fn strictly_increasing(values: &[u64]) -> bool {
    values.windows(2).all(|w| w[0] < w[1])
}

/// Every grant, in order: (trace index, time, locker, token).
fn grants(trace: &Trace) -> Vec<(usize, Time, NodeId, u64)> {
    let mut out = Vec::new();
    for (i, e) in trace.entries.iter().enumerate() {
        if let Event::Sent { from, to, payload } = &e.event
            && *from == Endpoint::Node(COORDINATOR)
            && let (Some(token), Endpoint::Node(locker)) =
                (payload["Granted"]["token"].as_u64(), to)
        {
            out.push((i, e.time, *locker, token));
        }
    }
    out
}

/// The coordinator handled a `Release` for `token` (a matching one, or the
/// stale one a sabotaged coordinator would also accept) somewhere in `range`.
fn release_delivered(trace: &Trace, token: u64, range: std::ops::Range<usize>) -> bool {
    trace.entries[range].iter().any(|e| {
        matches!(&e.event, Event::Delivered { to, payload, .. }
            if *to == Endpoint::Node(COORDINATOR) && payload["Release"]["token"].as_u64() == Some(token))
    })
}

/// How a stale write came about, read from a trace that ends in a violation.
#[derive(Debug)]
struct Staleness {
    /// The token that arrived late, and the higher one it arrived after.
    old: u64,
    new: u64,
    old_holder: NodeId,
    new_holder: NodeId,
    old_granted: Time,
    new_granted: Time,
    /// Did the coordinator see `Release{old}` before it granted `new`?
    old_released_first: bool,
}

fn staleness(trace: &Trace) -> Staleness {
    let accepted: Vec<u64> = trace
        .entries
        .iter()
        .filter_map(|e| match &e.event {
            Event::Note { text, .. } => text
                .strip_prefix(resource::NOTE_ACCEPTED)
                .and_then(|n| n.trim().parse().ok()),
            _ => None,
        })
        .collect();
    let [.., new, old] = accepted[..] else {
        panic!("a violation needs two accepted writes");
    };
    let all = grants(trace);
    let grant = |token| {
        *all.iter()
            .find(|g| g.3 == token)
            .expect("token was granted")
    };
    let (old_grant, new_grant) = (grant(old), grant(new));
    Staleness {
        old,
        new,
        old_holder: old_grant.2,
        new_holder: new_grant.2,
        old_granted: old_grant.1,
        new_granted: new_grant.1,
        old_released_first: release_delivered(trace, old, old_grant.0..new_grant.0),
    }
}

/// Leases handed out while the previous one was still live: a grant less than a
/// TTL after the last, with no `Release` for the last in between. (The
/// coordinator's own clock may run up to 20% fast, but never that fast.)
fn overlapping_grants(trace: &Trace) -> Vec<u64> {
    let all = grants(trace);
    all.windows(2)
        .filter(|w| {
            let (prev, next) = (w[0], w[1]);
            let short = next.1.0 < prev.1.0 + LEASE_TTL.0;
            short && !release_delivered(trace, prev.3, prev.0..next.0)
        })
        .map(|w| w[1].3)
        .collect()
}

// ----- the bug is found, and only in the buggy variant -----

#[test]
fn buggy_variant_violates_no_stale_write_and_never_hits_the_event_limit() {
    let mut failing = 0;
    for seed in SEEDS {
        match report("buggy", seed).outcome {
            Outcome::Violation { invariant, .. } => {
                assert_eq!(invariant, "no-stale-write");
                failing += 1;
            }
            Outcome::EventLimit => panic!("seed {seed} hit the event limit"),
            Outcome::Completed => {}
        }
    }
    println!(
        "buggy: {failing} of {} seeds violate no-stale-write",
        SEEDS.end
    );
    assert!(failing > 0, "no seed in {SEEDS:?} finds the bug");
}

#[test]
fn buggy_variant_never_violates_without_faults() {
    // The planted bug needs a fault to open the check-then-act gap. With none,
    // normal timing keeps every write ahead of the next holder's.
    for seed in SEEDS {
        let mut scenario = generate_scenario(seed);
        scenario.faults.clear();
        let outcome = run_with(config("buggy").unwrap(), scenario)
            .unwrap()
            .outcome;
        assert_eq!(outcome, Outcome::Completed, "seed {seed}");
    }
}

#[test]
fn pauses_alone_are_enough_to_find_the_bug() {
    let failing = SEEDS
        .filter(|&seed| {
            let mut scenario = generate_scenario(seed);
            scenario
                .faults
                .retain(|f| matches!(f.fault, Fault::Pause { .. }));
            let outcome = run_with(config("buggy").unwrap(), scenario)
                .unwrap()
                .outcome;
            matches!(outcome, Outcome::Violation { .. })
        })
        .count();
    println!("pauses only: {failing} of {} seeds violate", SEEDS.end);
    assert!(failing > 0);
}

/// A failing seed with a clean story (see the test below), pinned so the bug
/// stays findable whatever else changes. If a change to the simulator or app
/// shifts it, find a new one that passes the facts below and update this.
const PINNED_SEED: u64 = 453;

#[test]
fn pinned_seed_replays_from_the_seed_and_from_its_scenario_json() {
    let json = generate("buggy", PINNED_SEED).unwrap();
    let from_seed = run("buggy", &json).unwrap();
    let Outcome::Violation { invariant, .. } = &from_seed.outcome else {
        panic!("pinned seed no longer fails: {:?}", from_seed.outcome);
    };
    assert_eq!(invariant, "no-stale-write");

    // The same scenario written out differently (pretty-printed) and read back.
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    let pretty = serde_json::to_string_pretty(&value).unwrap();
    let from_file = run("buggy", &pretty).unwrap();
    assert_eq!(from_seed.trace_hash, from_file.trace_hash);
    assert_eq!(from_seed.outcome, from_file.outcome);

    // And the typed scenario, without any JSON in between.
    let typed = run_with(config("buggy").unwrap(), generate_scenario(PINNED_SEED)).unwrap();
    assert_eq!(from_seed.trace_hash, typed.trace_hash);
    assert_eq!(from_seed.trace.to_json_lines(), typed.trace.to_json_lines());
}

#[test]
fn check_gives_the_same_outcome_as_run() {
    for seed in (0..40).chain([PINNED_SEED]) {
        for variant in VARIANTS {
            let json = generate(variant, seed).unwrap();
            let report = run(variant, &json).unwrap();
            assert_eq!(
                check(variant, &json).unwrap(),
                report.outcome,
                "{variant} {seed}"
            );
        }
    }
}

#[test]
fn trace_hash_matches_its_original_definition() {
    // `Trace::hash` streams the JSON; it must equal FNV-1a of the whole text.
    for variant in VARIANTS {
        let report = report(variant, PINNED_SEED);
        let text = report.trace.to_json_lines();
        let original = text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
            (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3)
        });
        assert_eq!(report.trace_hash, original, "{variant}");
    }
}

#[test]
fn pinned_seed_is_a_stale_write_by_an_expired_holder_after_a_pause() {
    let buggy = config("buggy").unwrap();
    let scenario = generate_scenario(PINNED_SEED);
    let trace = run_with(buggy, scenario.clone()).unwrap().trace;
    let st = staleness(&trace);

    assert!(st.new > st.old, "{st:?}");
    // 1. The old and the new token belong to different lockers.
    assert_ne!(st.old_holder, st.new_holder, "{st:?}");
    // 2. The newer lease was granted after the older one expired: a full TTL
    //    later, and the older holder never released it.
    assert!(st.new_granted.0 >= st.old_granted.0 + LEASE_TTL.0, "{st:?}");
    assert!(!st.old_released_first, "{st:?}");
    // 3. A pause is needed: the same scenario without its pauses is fine.
    let mut calm = scenario;
    calm.faults
        .retain(|f| !matches!(f.fault, Fault::Pause { .. }));
    assert_eq!(run_with(buggy, calm).unwrap().outcome, Outcome::Completed);
}

#[test]
fn the_fix_stops_the_pinned_failure() {
    let report = report("fenced", PINNED_SEED);
    assert_eq!(report.outcome, Outcome::Completed);
}

// ----- shrinking -----

#[test]
fn pinned_seed_shrinks_to_a_single_pause() {
    let json = generate("buggy", PINNED_SEED).unwrap();
    let original = run("buggy", &json).unwrap().outcome;
    let small_json = shrink("buggy", &json).unwrap();
    let small: Scenario<()> = serde_json::from_str(&small_json).unwrap();

    // Twelve faults down to one, and it is a pause (the story in the design).
    assert_eq!(generate_scenario(PINNED_SEED).faults.len(), 12);
    assert_eq!(small.faults.len(), 1, "{:?}", small.faults);
    assert!(
        matches!(small.faults[0].fault, Fault::Pause { .. }),
        "{:?}",
        small.faults
    );

    // The shrunk scenario still fails the same invariant, ending at the violation.
    let report = run("buggy", &small_json).unwrap();
    let (
        Outcome::Violation {
            invariant, time, ..
        },
        Outcome::Violation {
            invariant: before, ..
        },
    ) = (&report.outcome, &original)
    else {
        panic!("shrunk scenario does not fail: {:?}", report.outcome);
    };
    assert_eq!(invariant, before);
    assert_eq!(small.deadline, *time);
    // The fix still fixes it.
    assert_eq!(
        run("fenced", &small_json).unwrap().outcome,
        Outcome::Completed
    );
    // And shrinking is deterministic.
    assert_eq!(shrink("buggy", &json).unwrap(), small_json);
}

/// The lowest failing seed in 0..10000, which `evocation hunt` reports.
const LOWEST_FAILING_SEED: u64 = 11;

#[test]
fn lowest_failing_seed_shrinks_to_three_faults() {
    // Chunk removal alone left six faults here; the small-subset search finds three.
    let json = generate("buggy", LOWEST_FAILING_SEED).unwrap();
    let small: Scenario<()> = serde_json::from_str(&shrink("buggy", &json).unwrap()).unwrap();
    assert_eq!(small.faults.len(), 3, "{:?}", small.faults);
    let outcome = run_with(config("buggy").unwrap(), small).unwrap().outcome;
    assert!(
        matches!(&outcome, Outcome::Violation { invariant, .. } if invariant == "no-stale-write"),
        "{outcome:?}"
    );
    // It really is the lowest: every seed below it passes.
    for seed in 0..LOWEST_FAILING_SEED {
        assert_eq!(
            report("buggy", seed).outcome,
            Outcome::Completed,
            "seed {seed}"
        );
    }
}

#[test]
fn shrinking_a_passing_scenario_is_an_error() {
    let json = generate("fenced", PINNED_SEED).unwrap();
    let err = shrink("fenced", &json).unwrap_err();
    assert!(err.contains("does not fail"), "{err}");
}

#[test]
fn variants_differ_only_in_the_resource_check() {
    // Until the fenced resource first rejects something, both variants must
    // behave identically, event for event. If it never rejects, the whole runs
    // must match.
    let seeds = (0..150).chain([PINNED_SEED]);
    let mut diverged = 0;
    for seed in seeds {
        let (buggy, fenced) = (report("buggy", seed), report("fenced", seed));
        let rejection = first(
            &fenced.trace,
            |e| matches!(e, Event::Note { text, .. } if text.starts_with(resource::NOTE_REJECTED)),
        );
        match rejection {
            None => {
                assert_eq!(buggy.trace_hash, fenced.trace_hash, "seed {seed}");
                assert_eq!(buggy.outcome, fenced.outcome, "seed {seed}");
            }
            Some(k) => {
                diverged += 1;
                assert!(buggy.trace.entries.len() >= k, "seed {seed}");
                assert_eq!(
                    buggy.trace.entries[..k],
                    fenced.trace.entries[..k],
                    "seed {seed}: variants differ before the first rejection"
                );
            }
        }
    }
    assert!(diverged > 0, "no seed exercised the difference");
}

#[test]
fn fenced_variant_completes_every_seed_and_is_not_vacuous() {
    let (mut accepted, mut rejected, mut gave_up) = (0, 0, 0);
    for seed in SEEDS {
        let report = report("fenced", seed);
        assert_eq!(report.outcome, Outcome::Completed, "seed {seed}");
        accepted += count_notes(&report.trace, resource::NOTE_ACCEPTED);
        rejected += count_notes(&report.trace, resource::NOTE_REJECTED);
        gave_up += count_notes(&report.trace, "lease for token");
    }
    println!("fenced: {accepted} writes accepted, {rejected} stale writes rejected");
    assert!(accepted > SEEDS.end as usize, "writes are barely happening");
    assert!(rejected > 0, "fencing never had anything to reject");
    assert!(gave_up > 0, "no locker ever found its lease too short");
}

// ----- the coordinator and lockers keep their promises across crashes -----

#[test]
fn coordinator_never_reissues_a_token_across_crashes() {
    assert!(generate_scenario(0).torn_writes, "torn writes must be on");
    let mut grants_after_crash = 0;
    for seed in 0..300 {
        let report = run_with(FENCED, generate_scenario(seed)).unwrap();
        let tokens = granted_tokens(&report.trace);
        assert!(strictly_increasing(&tokens), "seed {seed}: {tokens:?}");

        // Not vacuous: count seeds where the coordinator crashed and then
        // granted again.
        let crashed = first(
            &report.trace,
            |e| matches!(e, Event::Restart { node } if *node == COORDINATOR),
        );
        if let Some(i) = crashed {
            grants_after_crash += report.trace.entries[i..]
                .iter()
                .filter(|e| matches!(&e.event, Event::Sent { payload, .. } if payload["Granted"].is_object()))
                .count();
        }
    }
    assert!(
        grants_after_crash > 0,
        "no coordinator crash was ever followed by a grant"
    );
}

#[test]
fn skipping_the_coordinators_fsync_is_caught() {
    // The same check as above, against a coordinator that forgets to fsync.
    // It must find a reissued token, or the check proves nothing.
    let broken = Config {
        coordinator_fsync: false,
        ..FENCED
    };
    let reissued = (0..300).any(|seed| {
        let report = run_with(broken, generate_scenario(seed)).unwrap();
        !strictly_increasing(&granted_tokens(&report.trace))
    });
    assert!(
        reissued,
        "a coordinator without fsync never reissued a token"
    );
}

#[test]
fn lockers_never_reuse_a_request_number_across_crashes() {
    let mut after_crash = 0;
    for seed in 0..300 {
        let report = run_with(FENCED, generate_scenario(seed)).unwrap();
        let mut last = std::collections::BTreeMap::new();
        let mut restarted = std::collections::BTreeSet::new();
        for entry in &report.trace.entries {
            match &entry.event {
                Event::Restart { node } => {
                    restarted.insert(*node);
                }
                Event::Sent {
                    from: Endpoint::Node(node),
                    payload,
                    ..
                } if payload["Acquire"].is_object() => {
                    let req = payload["Acquire"]["req"].as_u64().unwrap();
                    if let Some(&prev) = last.get(node) {
                        assert!(req > prev, "seed {seed}: {node:?} reused request {req}");
                        after_crash += restarted.contains(node) as u32;
                    }
                    last.insert(*node, req);
                }
                _ => {}
            }
        }
    }
    assert!(
        after_crash > 0,
        "no locker ever asked again after a restart"
    );
}

#[test]
fn a_lease_is_never_handed_out_while_the_last_one_is_live() {
    // Catches a coordinator that frees the lock too early: on any Release, on
    // any Expire, or right after a restart. Each lease must either be released
    // by its holder or run out (at least a TTL) before the next is granted.
    let (mut released, mut expired) = (0, 0);
    for seed in 0..300 {
        let trace = run_with(FENCED, generate_scenario(seed)).unwrap().trace;
        let early = overlapping_grants(&trace);
        assert!(
            early.is_empty(),
            "seed {seed}: tokens granted too early: {early:?}"
        );

        for w in grants(&trace).windows(2) {
            if release_delivered(&trace, w[0].3, w[0].0..w[1].0) {
                released += 1;
            } else {
                expired += 1;
            }
        }
    }
    assert!(
        released > 100 && expired > 100,
        "{released} released, {expired} expired"
    );
}

#[test]
fn lockers_ignore_replies_to_old_requests() {
    use std::collections::{BTreeMap, BTreeSet};
    let (mut stale_granted, mut stale_denied) = (0, 0);
    for seed in 0..300 {
        let trace = run_with(FENCED, generate_scenario(seed)).unwrap().trace;
        // Per locker: its latest request number, when it was sent, and whether
        // it has been answered.
        let mut current: BTreeMap<NodeId, (u64, Time, bool)> = BTreeMap::new();
        // Tokens a locker was granted for a request that was no longer current.
        let mut stale: BTreeMap<NodeId, BTreeSet<u64>> = BTreeMap::new();

        for entry in &trace.entries {
            match &entry.event {
                Event::Restart { node } => {
                    current.remove(node); // a new life: nothing is outstanding
                }
                Event::Sent {
                    from: Endpoint::Node(node),
                    payload,
                    ..
                } if payload["Acquire"].is_object() => {
                    // A locker waits for its answer, or for its 150 ms timeout
                    // (125 ms of real time on the fastest clock), before it
                    // asks again. A stale Denied or Granted must not cut that short.
                    if let Some((_, sent, false)) = current.get(node) {
                        assert!(
                            entry.time.0 >= sent.0 + 100_000,
                            "seed {seed}: {node:?} asked again before its last request was answered"
                        );
                    }
                    let req = payload["Acquire"]["req"].as_u64().unwrap();
                    current.insert(*node, (req, entry.time, false));
                }
                Event::Delivered {
                    to: Endpoint::Node(node),
                    payload,
                    ..
                } => {
                    for kind in ["Granted", "Denied"] {
                        let Some(req) = payload[kind]["req"].as_u64() else {
                            continue;
                        };
                        match current.get_mut(node) {
                            Some((now, _, answered)) if *now == req => *answered = true,
                            _ if kind == "Granted" => {
                                stale_granted += 1;
                                let token = payload[kind]["token"].as_u64().unwrap();
                                stale.entry(*node).or_default().insert(token);
                            }
                            _ => stale_denied += 1,
                        }
                    }
                }
                Event::Sent {
                    from: Endpoint::Node(node),
                    payload,
                    ..
                } if payload["Write"].is_object() => {
                    let token = payload["Write"]["token"].as_u64().unwrap();
                    let stale_token = stale.get(node).is_some_and(|t| t.contains(&token));
                    assert!(
                        !stale_token,
                        "seed {seed}: {node:?} wrote with a token from an old request"
                    );
                }
                _ => {}
            }
        }
    }
    // Not vacuous: leftovers of both kinds really do arrive.
    assert!(
        stale_granted > 0 && stale_denied > 0,
        "{stale_granted} Granted, {stale_denied} Denied"
    );
}

/// The usual scenario plus a heavy dose of the trouble that makes the resource
/// restart while a stale write is still in flight: a locker is paused, and the
/// resource crashes a little later.
fn stress_scenario(seed: u64) -> Scenario<()> {
    let mut scenario = generate_scenario(seed);
    for k in 0..8u64 {
        let at = 300_000 + k * 1_200_000;
        let locker = NodeId(2 + (seed + k) as u32 % 3);
        scenario.faults.push(TimedFault {
            at: Time(at),
            fault: Fault::Pause {
                node: locker,
                duration: Duration::millis(700),
            },
        });
        scenario.faults.push(TimedFault {
            at: Time(at + 250_000),
            fault: Fault::Crash {
                node: RESOURCE,
                down_for: Duration::millis(30),
            },
        });
    }
    scenario.faults.sort_by_key(|f| f.at);
    scenario
}

#[test]
fn fenced_resource_remembers_its_highest_token_across_restarts() {
    // Count stale writes rejected right after a resource restart, before it
    // accepted anything new: only a `highest` rebuilt from disk can do that.
    let mut rejected_from_disk = 0;
    for seed in 0..300 {
        let report = run_with(FENCED, stress_scenario(seed)).unwrap();
        assert_eq!(report.outcome, Outcome::Completed, "seed {seed}");

        let mut fresh = false;
        for entry in &report.trace.entries {
            match &entry.event {
                Event::Restart { node } if *node == RESOURCE => fresh = true,
                Event::Note { text, .. } if text.starts_with(resource::NOTE_ACCEPTED) => {
                    fresh = false
                }
                Event::Note { text, .. } if text.starts_with(resource::NOTE_REJECTED) => {
                    rejected_from_disk += fresh as u32;
                }
                _ => {}
            }
        }
    }
    assert!(
        rejected_from_disk > 0,
        "no restarted resource ever had to reject a stale write"
    );
}

// ----- bad input is an error, never a panic -----

#[test]
fn unknown_variant_is_an_error() {
    assert!(generate("nope", 0).unwrap_err().contains("unknown variant"));
    let json = generate("buggy", 0).unwrap();
    assert!(run("nope", &json).unwrap_err().contains("unknown variant"));
    assert!(
        shrink("nope", &json)
            .unwrap_err()
            .contains("unknown variant")
    );
}

#[test]
fn bad_json_is_an_error() {
    for text in ["", "not json", "{}", "[]", "null", r#"{"seed": "x"}"#] {
        assert!(run("buggy", text).is_err(), "accepted {text:?}");
        assert!(check("buggy", text).is_err(), "check accepted {text:?}");
        assert!(shrink("buggy", text).is_err(), "shrink accepted {text:?}");
    }
}

#[test]
fn unsupported_node_counts_are_errors() {
    for nodes in [0, 1, 2, MAX_NODES + 1, u32::MAX] {
        let mut scenario = generate_scenario(0);
        scenario.nodes = nodes;
        let json = serde_json::to_string(&scenario).unwrap();
        assert!(run("buggy", &json).is_err(), "{nodes} nodes were accepted");
    }
    for nodes in [MIN_NODES, MAX_NODES] {
        let mut scenario = generate_scenario(0);
        scenario.nodes = nodes;
        assert!(
            run_with(FENCED, scenario).is_ok(),
            "{nodes} nodes were refused"
        );
    }
}

#[test]
fn an_unreasonable_event_limit_is_an_error() {
    let mut scenario = generate_scenario(0);
    scenario.max_events = u64::MAX;
    assert!(run_with(FENCED, scenario).is_err());
}

#[test]
fn hostile_but_valid_scenarios_do_not_panic() {
    let mut scenario = generate_scenario(1);
    // Client requests the lock service has no use for, to a node that does not exist.
    for node in [0, 1, 99] {
        scenario.ops.push(ClientOp {
            at: Time(1_000),
            client: ClientId(u32::MAX),
            node: NodeId(node),
            request: (),
        });
    }
    // Faults on missing nodes and absurd clock values.
    for fault in [
        Fault::Crash {
            node: NodeId(99),
            down_for: Duration(u64::MAX),
        },
        Fault::ClockSkew {
            node: NodeId(2),
            jump_us: i64::MIN,
            rate_ppm: 0,
        },
        Fault::ClockSkew {
            node: NodeId(3),
            jump_us: i64::MAX,
            rate_ppm: u32::MAX,
        },
        Fault::Partition {
            group: vec![NodeId(99)],
            duration: Duration(u64::MAX),
        },
        Fault::Pause {
            node: NodeId(1),
            duration: Duration(u64::MAX),
        },
    ] {
        scenario.faults.push(TimedFault {
            at: Time(500_000),
            fault,
        });
    }
    scenario.max_events = 20_000;
    let json = serde_json::to_string(&scenario).unwrap();
    assert!(run("buggy", &json).is_ok());
}

// ----- state events for viewers -----

/// Seeds with crashes, restarts and both outcomes, for the state tests.
fn state_seeds() -> impl Iterator<Item = u64> {
    (0..100).chain([LOWEST_FAILING_SEED, PINNED_SEED])
}

/// Each node's state after the last trace entry, rebuilt the way a viewer
/// does it: the latest `State` event, and nothing after a `Crash`.
fn rebuilt_states(trace: &Trace, nodes: u32) -> Vec<Option<serde_json::Value>> {
    let mut states = vec![None; nodes as usize];
    for entry in &trace.entries {
        match &entry.event {
            Event::State { node, state } => states[node.0 as usize] = Some(state.clone()),
            Event::Crash { node } => states[node.0 as usize] = None,
            _ => {}
        }
    }
    states
}

#[test]
fn state_rebuilt_from_the_trace_matches_describe_at_the_end() {
    let mut crashed_at_end = 0;
    for variant in VARIANTS {
        for seed in state_seeds() {
            let scenario = generate_scenario(seed);
            let nodes = scenario.nodes;
            let mut sim = simulation(config(variant).unwrap(), scenario).unwrap();
            sim.run();
            let rebuilt = rebuilt_states(sim.trace(), nodes);
            for id in (0..nodes).map(NodeId) {
                let live = sim.node(id).map(Node::describe);
                crashed_at_end += usize::from(live.is_none());
                assert_eq!(rebuilt[id.0 as usize], live, "{variant} seed {seed} {id:?}");
            }
        }
    }
    // Not vacuous: some runs end with a node down.
    assert!(crashed_at_end > 0);
}

#[test]
fn state_is_logged_only_on_change_and_again_after_every_restart() {
    let (mut restarts, mut states) = (0, 0);
    for seed in state_seeds() {
        let trace = report("buggy", seed).trace;
        // Per node: the last state logged since its last crash, and whether
        // it restarted and has not logged a state yet.
        let mut last: BTreeMap<NodeId, serde_json::Value> = BTreeMap::new();
        let mut awaiting: BTreeSet<NodeId> = BTreeSet::new();
        let mut down: BTreeSet<NodeId> = BTreeSet::new();
        for (i, entry) in trace.entries.iter().enumerate() {
            let at = format!("seed {seed} entry {i}");
            match &entry.event {
                Event::State { node, state } => {
                    states += 1;
                    assert!(!down.contains(node), "{at}: state of a crashed node");
                    assert_ne!(last.get(node), Some(state), "{at}: unchanged state logged");
                    last.insert(*node, state.clone());
                    awaiting.remove(node);
                }
                Event::Crash { node } => {
                    last.remove(node);
                    down.insert(*node);
                }
                Event::Restart { node } => {
                    restarts += 1;
                    down.remove(node);
                    awaiting.insert(*node);
                }
                // The next handler on a restarted node must come after its state.
                Event::TimerFired { node, .. }
                | Event::Delivered {
                    to: Endpoint::Node(node),
                    ..
                } => assert!(!awaiting.contains(node), "{at}: no state after restart"),
                _ => {}
            }
        }
        // Every node logged a state at start, so every node is known.
        assert_eq!(last.len() + down.len(), 5, "seed {seed}");
    }
    assert!(restarts > 0 && states > 0);
}

#[test]
fn describe_shows_each_role() {
    let trace = report("buggy", PINNED_SEED).trace;
    let first = |id: u32| {
        trace.entries.iter().find_map(|e| match &e.event {
            Event::State { node, state } if node.0 == id => Some(state.clone()),
            _ => None,
        })
    };
    assert_eq!(
        first(0),
        Some(serde_json::json!({ "role": "coordinator", "token": 0, "holder": null }))
    );
    assert_eq!(
        first(1),
        Some(serde_json::json!({ "role": "resource", "highest": 0, "last": null }))
    );
    assert_eq!(
        first(2),
        Some(serde_json::json!({ "role": "locker", "phase": "idle", "next_req": 0 }))
    );
    // The stale write is visible in the resource's last state: last < highest.
    let resource = rebuilt_states(&trace, 5)[1].clone().unwrap();
    assert!(
        resource["last"].as_u64() < resource["highest"].as_u64(),
        "{resource}"
    );
}

// ----- swarm mode -----

#[test]
fn a_swarm_scenario_is_deterministic_and_uses_only_its_kinds() {
    for seed in 0..100 {
        let json = generate_swarm("buggy", seed).unwrap();
        assert_eq!(json, generate_swarm("fenced", seed).unwrap());
        assert_eq!(json, generate_swarm("buggy", seed).unwrap());
        let s: Scenario<()> = serde_json::from_str(&json).unwrap();
        let swarm = evocation_core::Swarm::of(seed, s.nodes);
        assert_eq!(s.faults.len() as u32, swarm.count);
        for f in &s.faults {
            assert!(swarm.kinds.contains(&f.fault.random_kind().unwrap()));
        }
        // Only the faults differ from the normal scenario.
        let mut normal = generate_scenario(seed);
        normal.faults = s.faults.clone();
        assert_eq!(normal, s);
    }
    assert!(generate_swarm("nope", 0).is_err());
}

// ----- fail-slow nodes -----

/// SlowNode windows per scenario in the fail-slow tests.
const SLOW_WINDOWS: u64 = 4;
/// Their slowdown factors: a dying disk or a bad network card is often tens
/// of times slower (Gunawi et al., FAST 2018).
const SLOW_FACTORS: (u64, u64) = (5, 50);

/// Five nodes, torn writes, and no faults but `SLOW_WINDOWS` SlowNode
/// windows: a random node, start and length (10 ms to 2 s) and factor each.
/// Window `i` uses stream `(i, 1)` of the scenario domain; the normal faults
/// use `(i, 0)`, so these never shift them.
fn slow_scenario(seed: u64) -> Scenario<()> {
    use evocation_core::rng::{self, Domain};
    let mut s = Scenario::new(seed, 5, Time(10_000_000));
    s.torn_writes = true;
    for i in 0..SLOW_WINDOWS {
        let mut r = rng::stream(seed, Domain::Scenario, i, 1);
        let at = Time(rng::between(&mut r, 0, s.deadline.0));
        let node = NodeId(rng::between(&mut r, 0, s.nodes as u64 - 1) as u32);
        let duration = Duration(rng::between(&mut r, 10_000, 2_000_000));
        let factor = rng::between(&mut r, SLOW_FACTORS.0, SLOW_FACTORS.1) as u32;
        s.faults.push(TimedFault {
            at,
            fault: Fault::SlowNode {
                node,
                duration,
                factor,
            },
        });
    }
    s.faults.sort_by_key(|f| f.at);
    s
}

/// Buggy seeds in 0..500 whose slow-only scenario fails.
fn slow_failures() -> Vec<u64> {
    let buggy = config("buggy").unwrap();
    (0..500)
        .filter(|&seed| {
            let s = slow_scenario(seed);
            assert!(
                s.faults
                    .iter()
                    .all(|f| matches!(f.fault, Fault::SlowNode { .. }))
            );
            // Fenced never fails, slow or not.
            assert_eq!(check_with(FENCED, s.clone()).unwrap(), Outcome::Completed);
            match check_with(buggy, s).unwrap() {
                Outcome::Completed => false,
                Outcome::Violation { invariant, .. } => {
                    assert_eq!(invariant, "no-stale-write", "seed {seed}");
                    true
                }
                other => panic!("seed {seed}: {other:?}"),
            }
        })
        .collect()
}

#[test]
fn slowness_alone_causes_a_stale_write_and_fencing_stops_it() {
    let failures = slow_failures();
    println!(
        "slow nodes only: {} of 500 buggy seeds fail, first {:?}",
        failures.len(),
        failures.first()
    );
    // Pinned for this build (4 windows, factors 5 to 50).
    assert_eq!(failures.len(), 151);
    assert_eq!(failures[0], 3);
}

const SLOW_NODE_FILE: &str = include_str!("../scenarios/slow-node.json");

#[test]
fn the_slow_node_gallery_file_is_the_shrunk_first_failing_seed() {
    let buggy = config("buggy").unwrap();
    let small = shrink_with(buggy, &slow_scenario(3)).unwrap();
    // The file is that scenario, plus its comment.
    let mut file: serde_json::Value = serde_json::from_str(SLOW_NODE_FILE).unwrap();
    file.as_object_mut().unwrap().remove("comment");
    assert_eq!(file, serde_json::to_value(&small).unwrap());
    // It needs only slowness: no pause, no crash, nothing else.
    assert!(!small.faults.is_empty());
    assert!(
        small
            .faults
            .iter()
            .all(|f| matches!(f.fault, Fault::SlowNode { .. }))
    );
    let outcome = check("buggy", SLOW_NODE_FILE).unwrap();
    assert!(
        matches!(&outcome, Outcome::Violation { invariant, .. } if invariant == "no-stale-write"),
        "{outcome:?}"
    );
    assert_eq!(check("fenced", SLOW_NODE_FILE).unwrap(), Outcome::Completed);
}
