//! Tests for the lock service. Seeds 0..1000 are the project's standard range.

use super::*;
use evocation_core::{ClientId, ClientOp, Endpoint, Event, Fault, Outcome, TimedFault, Trace};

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

/// The first failing seed of the range above, pinned so the bug stays findable
/// whatever else changes. (If a change to the simulator or app shifts it, find
/// a new one with the test above and update this.)
const PINNED_SEED: u64 = 388;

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
fn the_fix_stops_the_pinned_failure() {
    let report = report("fenced", PINNED_SEED);
    assert_eq!(report.outcome, Outcome::Completed);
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
    let (mut accepted, mut rejected) = (0, 0);
    for seed in SEEDS {
        let report = report("fenced", seed);
        assert_eq!(report.outcome, Outcome::Completed, "seed {seed}");
        accepted += count_notes(&report.trace, resource::NOTE_ACCEPTED);
        rejected += count_notes(&report.trace, resource::NOTE_REJECTED);
    }
    println!("fenced: {accepted} writes accepted, {rejected} stale writes rejected");
    assert!(accepted > SEEDS.end as usize, "writes are barely happening");
    assert!(rejected > 0, "fencing never had anything to reject");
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

// ----- bad input is an error, never a panic -----

#[test]
fn unknown_variant_is_an_error() {
    assert!(generate("nope", 0).unwrap_err().contains("unknown variant"));
    let json = generate("buggy", 0).unwrap();
    assert!(run("nope", &json).unwrap_err().contains("unknown variant"));
}

#[test]
fn bad_json_is_an_error() {
    for text in ["", "not json", "{}", "[]", "null", r#"{"seed": "x"}"#] {
        assert!(run("buggy", text).is_err(), "accepted {text:?}");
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
