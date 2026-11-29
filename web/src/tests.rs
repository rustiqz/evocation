//! Native tests of the wrapper: what the exports return must match what the
//! app's `AppSpec` says, and bad input must come back as `{"error"}`.

use super::*;

/// The lowest failing seed of the buggy lock service, and the pinned one.
const LOWEST: u64 = 11;
const PINNED: u64 = 453;

fn lock() -> AppSpec {
    lock_service::app()
}

/// The `ok` value of an export's reply; panics with the error otherwise.
fn ok(reply: String) -> Value {
    let mut value: Value = serde_json::from_str(&reply).expect("replies are JSON");
    assert!(value.get("error").is_none(), "unexpected error: {reply}");
    value["ok"].take()
}

/// The error message of an export's reply; panics if it succeeded.
fn error(reply: String) -> String {
    let value: Value = serde_json::from_str(&reply).expect("replies are JSON");
    assert!(value.get("ok").is_none(), "expected an error: {reply}");
    value["error"]
        .as_str()
        .expect("error is a string")
        .to_string()
}

fn generate(variant: &str, seed: u64) -> String {
    (lock().generate)(variant, seed).unwrap()
}

#[test]
fn list_apps_matches_the_app_specs() {
    let listed = ok(list_apps());
    let expected: Vec<Value> = [lock(), raft_kv::app()]
        .iter()
        .map(|app| {
            json!({
                "name": app.name,
                "description": app.description,
                "variants": app.variants,
            })
        })
        .collect();
    assert_eq!(listed, Value::Array(expected));
}

#[test]
fn raft_kv_runs_and_hunts_through_the_wrapper() {
    let app = raft_kv::app();
    let scenario = (app.generate)("correct", 7).unwrap();
    let report = (app.run)("correct", &scenario).unwrap();
    let reply = ok(run("raft-kv", "correct", "7"));
    assert_eq!(reply["scenario"], scenario.as_str());
    assert_eq!(reply["trace_hash"], hex(report.trace_hash));
    assert_eq!(reply["outcome"], outcome_json(&report.outcome));
    assert_eq!(reply["summary"]["ops"], 100);
    assert_eq!(
        ok(hunt("raft-kv", "correct", "0", 5)),
        json!({ "found": null, "next": "5" })
    );
    let message = error(shrink("raft-kv", "correct", "7"));
    assert!(message.contains("does not fail"), "{message}");
    let message = error(run("raft-kv", "buggy", "7"));
    assert!(message.contains("unknown variant"), "{message}");
}

#[test]
fn hunt_reports_the_lowest_failing_seed_with_its_outcome_and_scenario() {
    let found = ok(hunt("lock-service", "buggy", "0", 200));
    let scenario = generate("buggy", LOWEST);
    let outcome = (lock().check)("buggy", &scenario).unwrap();
    assert_eq!(
        found,
        json!({
            "found": {
                "seed": LOWEST.to_string(),
                "outcome": outcome_json(&outcome),
                "scenario": scenario,
            },
            "next": "200",
        })
    );
    assert_eq!(found["found"]["outcome"]["kind"], "violation");
}

#[test]
fn hunt_chunks_cover_exactly_their_seeds() {
    // 0..11 holds no failure; the chunk 11..12 holds exactly the lowest one.
    assert_eq!(
        ok(hunt("lock-service", "buggy", "0", 11)),
        json!({ "found": null, "next": "11" })
    );
    let one = ok(hunt("lock-service", "buggy", "11", 1));
    assert_eq!(one["found"]["seed"], "11");
    assert_eq!(one["next"], "12");
}

#[test]
fn hunt_finds_nothing_in_the_fenced_variant() {
    assert_eq!(
        ok(hunt("lock-service", "fenced", "0", 50)),
        json!({ "found": null, "next": "50" })
    );
}

#[test]
fn hunt_handles_the_largest_seed() {
    // The last seed there is: no overflow, and no next chunk.
    let max = u64::MAX.to_string();
    let reply = ok(hunt("lock-service", "fenced", &max, 1));
    assert_eq!(reply["next"], Value::Null);
}

#[test]
fn run_matches_the_app_spec_from_a_seed_and_from_a_scenario() {
    for variant in ["buggy", "fenced"] {
        let scenario = generate(variant, PINNED);
        let report = (lock().run)(variant, &scenario).unwrap();
        let from_seed = ok(run("lock-service", variant, &PINNED.to_string()));
        assert_eq!(from_seed["scenario"], scenario.as_str(), "{variant}");
        assert_eq!(from_seed["trace_hash"], hex(report.trace_hash), "{variant}");
        assert_eq!(from_seed["outcome"], outcome_json(&report.outcome));
        let entries = js_safe(serde_json::to_value(&report.trace.entries).unwrap());
        assert_eq!(from_seed["entries"], entries, "{variant}");
        assert_eq!(from_seed["summary"]["seed"], PINNED.to_string());
        assert_eq!(from_seed["summary"]["faults"].as_array().unwrap().len(), 12);

        // The scenario string the page got back runs to the same result.
        let from_scenario = ok(run("lock-service", variant, &scenario));
        assert_eq!(from_scenario, from_seed, "{variant}");
    }
}

#[test]
fn run_keeps_a_huge_seed_exact() {
    let max = u64::MAX.to_string();
    let reply = ok(run("lock-service", "fenced", &max));
    assert_eq!(reply["summary"]["seed"], max.as_str());
    assert!(reply["scenario"].as_str().unwrap().contains(&max));
}

#[test]
fn shrink_matches_the_app_spec() {
    let app = lock();
    for seed in [LOWEST, PINNED] {
        let scenario = generate("buggy", seed);
        let small = (app.shrink)("buggy", &scenario).unwrap();
        let reply = ok(shrink("lock-service", "buggy", &seed.to_string()));
        assert_eq!(reply["scenario"], small.as_str(), "seed {seed}");
        assert_eq!(reply["before"], summary(&scenario).unwrap(), "seed {seed}");
        assert_eq!(reply["after"], summary(&small).unwrap(), "seed {seed}");
        let after = (app.check)("buggy", &small).unwrap();
        assert_eq!(reply["outcome_after"], outcome_json(&after), "seed {seed}");

        // Shrinking from the scenario string gives the same answer.
        let again = ok(shrink("lock-service", "buggy", &scenario));
        assert_eq!(again, reply, "seed {seed}");
    }
    // The numbers the M5 tests pin, seen through the wrapper.
    let pinned = ok(shrink("lock-service", "buggy", &PINNED.to_string()));
    let faults = pinned["after"]["faults"].as_array().unwrap();
    assert_eq!(faults.len(), 1);
    assert!(faults[0]["fault"]["Pause"].is_object());
    let lowest = ok(shrink("lock-service", "buggy", &LOWEST.to_string()));
    assert_eq!(lowest["after"]["faults"].as_array().unwrap().len(), 3);
    assert_eq!(lowest["before"]["faults"].as_array().unwrap().len(), 12);
}

#[test]
fn bad_input_is_an_error() {
    let cases = [
        // (what, reply, part of the message)
        ("app", hunt("nope", "buggy", "0", 1), "unknown app"),
        (
            "variant",
            hunt("lock-service", "nope", "0", 1),
            "unknown variant",
        ),
        (
            "sign",
            hunt("lock-service", "buggy", "-1", 1),
            "decimal digits",
        ),
        (
            "empty",
            hunt("lock-service", "buggy", "", 1),
            "decimal digits",
        ),
        (
            "float",
            hunt("lock-service", "buggy", "1.5", 1),
            "decimal digits",
        ),
        (
            "space",
            hunt("lock-service", "buggy", " 1", 1),
            "decimal digits",
        ),
        (
            "too big",
            hunt("lock-service", "buggy", "18446744073709551616", 1),
            "larger than",
        ),
        ("no seeds", hunt("lock-service", "buggy", "0", 0), "count"),
        (
            "too many",
            hunt("lock-service", "buggy", "0", 10_001),
            "count",
        ),
        (
            "past the end",
            hunt("lock-service", "buggy", &u64::MAX.to_string(), 2),
            "beyond",
        ),
        ("run app", run("nope", "buggy", "1"), "unknown app"),
        (
            "run variant",
            run("lock-service", "", "1"),
            "unknown variant",
        ),
        (
            "run seed",
            run("lock-service", "buggy", "x"),
            "decimal digits",
        ),
        (
            "run json",
            run("lock-service", "buggy", "{oops"),
            "bad scenario",
        ),
        (
            "run nodes",
            run(
                "lock-service",
                "buggy",
                &generate("buggy", 1).replace("\"nodes\":5", "\"nodes\":1"),
            ),
            "nodes",
        ),
        ("shrink app", shrink("nope", "buggy", "1"), "unknown app"),
        (
            "shrink json",
            shrink("lock-service", "buggy", "{}"),
            "bad scenario",
        ),
        (
            "shrink a pass",
            shrink("lock-service", "fenced", &PINNED.to_string()),
            "does not fail",
        ),
    ];
    for (what, reply, expected) in cases {
        let message = error(reply);
        assert!(message.contains(expected), "{what}: {message}");
    }
}

#[test]
fn js_safe_turns_only_unsafe_integers_into_strings() {
    let safe = MAX_SAFE_INTEGER;
    let value = json!({
        "small": 7,
        "edge": safe,
        "big": safe + 1,
        "max": u64::MAX,
        "low": -(safe as i64),
        "lower": -(safe as i64) - 1,
        "float": 1.5,
        "text": "18446744073709551615",
        "list": [u64::MAX, 1],
    });
    assert_eq!(
        js_safe(value),
        json!({
            "small": 7,
            "edge": safe,
            "big": (safe + 1).to_string(),
            "max": u64::MAX.to_string(),
            "low": -(safe as i64),
            "lower": (-(safe as i64) - 1).to_string(),
            "float": 1.5,
            "text": "18446744073709551615",
            "list": [u64::MAX.to_string(), 1],
        })
    );
}
