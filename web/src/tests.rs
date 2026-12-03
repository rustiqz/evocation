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
    let reply = ok(run("raft-kv", "correct", "7", false));
    assert_eq!(reply["scenario"], scenario.as_str());
    assert_eq!(reply["trace_hash"], hex(report.trace_hash));
    assert_eq!(reply["outcome"], outcome_json(&report.outcome));
    assert_eq!(reply["summary"]["ops"], 100);
    assert_eq!(
        ok(hunt("raft-kv", "correct", "0", 5, false)),
        json!({ "found": null, "next": "5" })
    );
    let message = error(shrink("raft-kv", "correct", "7", false));
    assert!(message.contains("does not fail"), "{message}");
    let message = error(run("raft-kv", "buggy", "7", false));
    assert!(message.contains("unknown variant"), "{message}");
}

#[test]
fn hunt_reports_the_lowest_failing_seed_with_its_outcome_and_scenario() {
    let found = ok(hunt("lock-service", "buggy", "0", 200, false));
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
        ok(hunt("lock-service", "buggy", "0", 11, false)),
        json!({ "found": null, "next": "11" })
    );
    let one = ok(hunt("lock-service", "buggy", "11", 1, false));
    assert_eq!(one["found"]["seed"], "11");
    assert_eq!(one["next"], "12");
}

#[test]
fn hunt_finds_nothing_in_the_fenced_variant() {
    assert_eq!(
        ok(hunt("lock-service", "fenced", "0", 50, false)),
        json!({ "found": null, "next": "50" })
    );
}

#[test]
fn hunt_handles_the_largest_seed() {
    // The last seed there is: no overflow, and no next chunk.
    let max = u64::MAX.to_string();
    let reply = ok(hunt("lock-service", "fenced", &max, 1, false));
    assert_eq!(reply["next"], Value::Null);
}

#[test]
fn run_matches_the_app_spec_from_a_seed_and_from_a_scenario() {
    for variant in ["buggy", "fenced"] {
        let scenario = generate(variant, PINNED);
        let report = (lock().run)(variant, &scenario).unwrap();
        let from_seed = ok(run("lock-service", variant, &PINNED.to_string(), false));
        assert_eq!(from_seed["scenario"], scenario.as_str(), "{variant}");
        assert_eq!(from_seed["trace_hash"], hex(report.trace_hash), "{variant}");
        assert_eq!(from_seed["outcome"], outcome_json(&report.outcome));
        let entries = js_safe(serde_json::to_value(&report.trace.entries).unwrap());
        assert_eq!(from_seed["entries"], entries, "{variant}");
        assert_eq!(from_seed["summary"]["seed"], PINNED.to_string());
        assert_eq!(from_seed["summary"]["faults"].as_array().unwrap().len(), 12);

        // The scenario string the page got back runs to the same result.
        let from_scenario = ok(run("lock-service", variant, &scenario, false));
        assert_eq!(from_scenario, from_seed, "{variant}");
    }
}

#[test]
fn run_keeps_a_huge_seed_exact() {
    let max = u64::MAX.to_string();
    let reply = ok(run("lock-service", "fenced", &max, false));
    assert_eq!(reply["summary"]["seed"], max.as_str());
    assert!(reply["scenario"].as_str().unwrap().contains(&max));
}

#[test]
fn shrink_matches_the_app_spec() {
    let app = lock();
    for seed in [LOWEST, PINNED] {
        let scenario = generate("buggy", seed);
        let small = (app.shrink)("buggy", &scenario).unwrap();
        let reply = ok(shrink("lock-service", "buggy", &seed.to_string(), false));
        assert_eq!(reply["scenario"], small.as_str(), "seed {seed}");
        assert_eq!(reply["before"], summary(&scenario).unwrap(), "seed {seed}");
        assert_eq!(reply["after"], summary(&small).unwrap(), "seed {seed}");
        let after = (app.check)("buggy", &small).unwrap();
        assert_eq!(reply["outcome_after"], outcome_json(&after), "seed {seed}");

        // Shrinking from the scenario string gives the same answer.
        let again = ok(shrink("lock-service", "buggy", &scenario, false));
        assert_eq!(again, reply, "seed {seed}");
    }
    // The numbers the M5 tests pin, seen through the wrapper.
    let pinned = ok(shrink("lock-service", "buggy", &PINNED.to_string(), false));
    let faults = pinned["after"]["faults"].as_array().unwrap();
    assert_eq!(faults.len(), 1);
    assert!(faults[0]["fault"]["Pause"].is_object());
    let lowest = ok(shrink("lock-service", "buggy", &LOWEST.to_string(), false));
    assert_eq!(lowest["after"]["faults"].as_array().unwrap().len(), 3);
    assert_eq!(lowest["before"]["faults"].as_array().unwrap().len(), 12);
}

#[test]
fn bad_input_is_an_error() {
    let cases = [
        // (what, reply, part of the message)
        ("app", hunt("nope", "buggy", "0", 1, false), "unknown app"),
        (
            "variant",
            hunt("lock-service", "nope", "0", 1, false),
            "unknown variant",
        ),
        (
            "sign",
            hunt("lock-service", "buggy", "-1", 1, false),
            "decimal digits",
        ),
        (
            "empty",
            hunt("lock-service", "buggy", "", 1, false),
            "decimal digits",
        ),
        (
            "float",
            hunt("lock-service", "buggy", "1.5", 1, false),
            "decimal digits",
        ),
        (
            "space",
            hunt("lock-service", "buggy", " 1", 1, false),
            "decimal digits",
        ),
        (
            "too big",
            hunt("lock-service", "buggy", "18446744073709551616", 1, false),
            "larger than",
        ),
        (
            "no seeds",
            hunt("lock-service", "buggy", "0", 0, false),
            "count",
        ),
        (
            "too many",
            hunt("lock-service", "buggy", "0", 10_001, false),
            "count",
        ),
        (
            "past the end",
            hunt("lock-service", "buggy", &u64::MAX.to_string(), 2, false),
            "beyond",
        ),
        ("run app", run("nope", "buggy", "1", false), "unknown app"),
        (
            "run variant",
            run("lock-service", "", "1", false),
            "unknown variant",
        ),
        (
            "run seed",
            run("lock-service", "buggy", "x", false),
            "decimal digits",
        ),
        (
            "run json",
            run("lock-service", "buggy", "{oops", false),
            "bad scenario",
        ),
        (
            "run nodes",
            run(
                "lock-service",
                "buggy",
                &generate("buggy", 1).replace("\"nodes\":5", "\"nodes\":1"),
                false,
            ),
            "nodes",
        ),
        (
            "shrink app",
            shrink("nope", "buggy", "1", false),
            "unknown app",
        ),
        (
            "shrink json",
            shrink("lock-service", "buggy", "{}", false),
            "bad scenario",
        ),
        (
            "shrink a pass",
            shrink("lock-service", "fenced", &PINNED.to_string(), false),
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

// ----- the scenario gallery -----

/// Microseconds as the gallery comments write them: seconds, floored to the
/// millisecond ("2.161 s").
fn millis(us: u64) -> String {
    format!("{}.{:03} s", us / 1_000_000, us % 1_000_000 / 1000)
}

/// The time a story step begins with, in microseconds, if it begins with one.
fn step_time(line: &str) -> Option<u64> {
    let (time, _) = line.split_once(" s: ")?;
    let (secs, ms) = time.split_once('.')?;
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    if !(digits(secs, secs.len().max(1)) && digits(ms, 3)) {
        return None;
    }
    Some(secs.parse::<u64>().ok()? * 1_000_000 + ms.parse::<u64>().ok()? * 1000)
}

/// The variant whose servers should pass a gallery file: the app's correct
/// version of itself.
fn passing_variant(app: &str) -> &'static str {
    match app {
        "lock-service" => "fenced",
        _ => "correct",
    }
}

#[test]
fn list_scenarios_returns_the_manifest() {
    let listed = ok(list_scenarios());
    let listed = listed.as_array().unwrap();
    assert_eq!(listed.len(), GALLERY.len());
    for (entry, file) in listed.iter().zip(&GALLERY) {
        assert_eq!(entry["app"], file.app);
        assert_eq!(entry["variant"], file.variant);
        assert_eq!(entry["path"], file.path);
        assert_eq!(entry["scenario"], file.json);
        assert_eq!(entry["title"], entry["comment"][0]);
        assert!(
            file.path
                .ends_with(&format!("/{}.json", entry["name"].as_str().unwrap()))
        );
        // The app and variant exist, and the CLI can find the file.
        resolve(file.app, file.variant).unwrap();
        let on_disk = concat!(env!("CARGO_MANIFEST_DIR"), "/../");
        assert_eq!(
            std::fs::read_to_string(format!("{on_disk}{}", file.path)).unwrap(),
            file.json
        );
    }
    // Test-only bugs stay out of the gallery.
    assert!(
        GALLERY
            .iter()
            .all(|f| !f.path.contains("stale-appended") && !f.path.contains("commit-unvouched"))
    );
}

#[test]
fn every_gallery_file_fails_as_its_comment_says_and_tells_its_story_in_time_order() {
    for file in &GALLERY {
        let (app, variant) = resolve(file.app, file.variant).unwrap();
        let value: Value = serde_json::from_str(file.json).unwrap();
        let comment: Vec<&str> = value["comment"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l.as_str().unwrap())
            .collect();
        let path = file.path;

        // Line 2: "Expected: <variant> fails <invariant> at <time>; ..."
        let expected = comment[1]
            .strip_prefix(&format!("Expected: {variant} fails "))
            .unwrap_or_else(|| panic!("{path}: {}", comment[1]));
        let (invariant, rest) = expected.split_once(" at ").unwrap();
        let outcome = (app.check)(variant, file.json).unwrap();
        let Outcome::Violation {
            invariant: got,
            time,
            ..
        } = &outcome
        else {
            panic!("{path}: {outcome:?}");
        };
        assert_eq!(got, invariant, "{path}");
        assert!(
            rest.starts_with(&millis(time.0)),
            "{path}: {rest} vs {time:?}"
        );

        // Every later line is a step that begins with its time, in order, no
        // later than the violation, which the last step reaches.
        let times: Vec<u64> = comment[2..]
            .iter()
            .map(|line| step_time(line).unwrap_or_else(|| panic!("{path}: no time: {line}")))
            .collect();
        assert!(times.is_sorted(), "{path}: steps out of order");
        assert!(
            times.iter().all(|&t| t <= time.0),
            "{path}: a step after the violation"
        );
        let last = comment.last().unwrap();
        assert!(
            last.contains(&millis(time.0)),
            "{path}: the last step must reach the violation"
        );

        // The app's correct servers pass the file. For a variant that runs
        // the correct servers in a broken environment, they fail it the same
        // way, and pass once the faults that break the environment are gone.
        let good = passing_variant(file.app);
        if comment[1].ends_with(&format!("; {good} passes.")) {
            assert_eq!(
                (app.check)(good, file.json).unwrap(),
                Outcome::Completed,
                "{path}"
            );
        } else {
            let kind = comment[1]
                .split("with its ")
                .nth(1)
                .and_then(|r| r.split(" faults removed").next())
                .unwrap_or_else(|| panic!("{path}: {}", comment[1]));
            assert_eq!((app.check)(good, file.json).unwrap(), outcome, "{path}");
            let mut fixed = value.clone();
            let faults = fixed["faults"].as_array_mut().unwrap();
            let before = faults.len();
            faults.retain(|f| f["fault"].get(kind).is_none());
            assert!(faults.len() < before, "{path}: no {kind} faults");
            let fixed = fixed.to_string();
            assert_eq!(
                (app.check)(good, &fixed).unwrap(),
                Outcome::Completed,
                "{path}"
            );
        }
    }
}

#[test]
fn step_times_are_read_exactly() {
    assert_eq!(step_time("2.161 s: n0 crashes"), Some(2_161_000));
    assert_eq!(step_time("0.000 s: start"), Some(0));
    for bad in [
        "2.16 s: x",
        "s: x",
        "2.161s: x",
        "x 2.161 s: y",
        "2.1610 s: x",
    ] {
        assert_eq!(step_time(bad), None, "{bad}");
    }
}

#[test]
fn swarm_builds_the_swarm_scenario_of_a_seed() {
    let app = lock_service::app();
    // The lowest failing swarm seed (as `evocation hunt --swarm`): seed 11
    // fails without swarm, but in swarm mode the first failure is 14.
    let found = ok(hunt("lock-service", "buggy", "0", 40, true));
    assert_eq!(found["found"]["seed"], "14");
    assert_eq!(
        found["found"]["scenario"],
        (app.generate_swarm)("buggy", 14).unwrap()
    );
    // `run` of that seed in swarm mode: the CLI's hash and violation
    // (`evocation run --app lock-service --seed 14 --swarm`).
    let report = ok(run("lock-service", "buggy", "14", true));
    assert_eq!(report["trace_hash"], "98d97acc5e255317");
    assert_eq!(report["outcome"]["invariant"], "no-stale-write");
    assert_eq!(report["outcome"]["event_index"], 474);
    assert_eq!(
        report["scenario"],
        (app.generate_swarm)("buggy", 14).unwrap()
    );
    // Without swarm the same seed is another scenario.
    let plain = ok(run("lock-service", "buggy", "14", false));
    assert_ne!(plain["trace_hash"], report["trace_hash"]);
    // Shrinking the swarm seed shrinks the swarm scenario.
    let small = ok(shrink("lock-service", "buggy", "14", true));
    assert_eq!(small["outcome_after"]["invariant"], "no-stale-write");
    assert_eq!(
        small["scenario"],
        (app.shrink)("buggy", &(app.generate_swarm)("buggy", 14).unwrap()).unwrap()
    );
}

#[test]
fn swarm_with_a_scenario_is_an_error() {
    let scenario = (lock_service::app().generate)("buggy", 14).unwrap();
    for reply in [
        run("lock-service", "buggy", &scenario, true),
        shrink("lock-service", "buggy", &scenario, true),
    ] {
        assert!(error(reply).contains("swarm needs a seed"));
    }
}

// ----- fault editing (R7.8) -----

/// The faults of a run's scenario as the page holds them (`summary.faults`,
/// after `js_safe`), as JSON text.
fn faults_of(reply: &Value) -> String {
    reply["summary"]["faults"].to_string()
}

/// Edit `scenario`'s faults through the export: `{scenario, summary}`.
fn edit(scenario: &str, faults: &str) -> Value {
    ok(edit_faults(scenario, faults))
}

#[test]
fn unchanged_faults_give_the_same_run() {
    // Every fault the generators and the gallery make passes the checks, and
    // writing the list back changes nothing the simulator sees.
    let mut sources: Vec<(String, String, String, bool)> = Vec::new();
    for app in apps() {
        for variant in app.variants {
            for seed in 0..10u64 {
                for swarm in [false, true] {
                    sources.push((
                        app.name.into(),
                        variant.to_string(),
                        seed.to_string(),
                        swarm,
                    ));
                }
            }
        }
    }
    for file in GALLERY {
        sources.push((
            file.app.into(),
            file.variant.into(),
            file.json.into(),
            false,
        ));
    }
    for (app, variant, source, swarm) in sources {
        let before = ok(run(&app, &variant, &source, swarm));
        let scenario = before["scenario"].as_str().unwrap();
        let edited = edit(scenario, &faults_of(&before));
        let after = ok(run(
            &app,
            &variant,
            edited["scenario"].as_str().unwrap(),
            false,
        ));
        let what = format!(
            "{app} {variant} {} swarm {swarm}",
            &source[..source.len().min(20)]
        );
        assert_eq!(after["trace_hash"], before["trace_hash"], "{what}");
        assert_eq!(after["outcome"], before["outcome"], "{what}");
        assert_eq!(
            edited["summary"]["faults"], before["summary"]["faults"],
            "{what}"
        );
    }
}

#[test]
fn removing_the_faults_of_the_stale_write_scenario_makes_it_pass() {
    let file = GALLERY
        .iter()
        .find(|f| f.path.ends_with("stale-write.json"))
        .unwrap();
    let before = ok(run("lock-service", "buggy", file.json, false));
    assert_eq!(before["outcome"]["kind"], "violation");
    let edited = edit(file.json, "[]");
    let scenario = edited["scenario"].as_str().unwrap();
    assert_eq!(edited["summary"]["faults"], json!([]));
    // The story belongs to the file as it was: it is gone.
    let value: Value = serde_json::from_str(scenario).unwrap();
    assert!(value.get("comment").is_none());
    assert_eq!(
        value["ops"],
        serde_json::from_str::<Value>(file.json).unwrap()["ops"]
    );
    let after = ok(run("lock-service", "buggy", scenario, false));
    assert_eq!(after["outcome"]["kind"], "completed");
    // It shrinks and runs like any other scenario: here there is nothing to shrink.
    let failing = ok(shrink(
        "lock-service",
        "buggy",
        before["scenario"].as_str().unwrap(),
        false,
    ));
    assert_eq!(failing["outcome_after"]["kind"], "violation");
}

#[test]
fn an_added_fault_is_sorted_in_and_runs() {
    let before = ok(run("lock-service", "buggy", "11", false));
    let mut faults: Vec<Value> = serde_json::from_str(&faults_of(&before)).unwrap();
    let count = faults.len();
    faults.push(json!({ "at": 1_000, "fault": { "Crash": { "node": 0, "down_for": 500_000 } } }));
    let edited = edit(
        before["scenario"].as_str().unwrap(),
        &Value::Array(faults).to_string(),
    );
    let listed = edited["summary"]["faults"].as_array().unwrap();
    assert_eq!(listed.len(), count + 1);
    assert_eq!(listed[0]["fault"]["Crash"]["node"], 0);
    let times: Vec<u64> = listed.iter().map(|f| f["at"].as_u64().unwrap()).collect();
    assert!(times.windows(2).all(|w| w[0] <= w[1]));
    let after = ok(run(
        "lock-service",
        "buggy",
        edited["scenario"].as_str().unwrap(),
        false,
    ));
    assert_ne!(after["trace_hash"], before["trace_hash"]);
    let crash = after["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["event"]["type"] == "Crash")
        .unwrap();
    assert_eq!(crash["time"], 1_000);
    assert_eq!(crash["event"]["node"], 0);
}

#[test]
fn an_edit_keeps_a_huge_seed_exact() {
    let seed = u64::MAX.to_string();
    let before = ok(run("raft-kv", "correct", &seed, false));
    let edited = edit(before["scenario"].as_str().unwrap(), "[]");
    let scenario = edited["scenario"].as_str().unwrap();
    assert_eq!(edited["summary"]["seed"], seed);
    assert!(scenario.contains(&format!("\"seed\":{seed}")));
    ok(run("raft-kv", "correct", scenario, false));
}

#[test]
fn a_bad_edit_is_an_error_that_names_the_fault() {
    let scenario = generate("buggy", 11); // 5 nodes, deadline 10 s
    let fault = |f: &str| {
        format!("[{{\"at\":0,\"fault\":{{\"Pause\":{{\"node\":0,\"duration\":1}}}}}},{f}]")
    };
    let cases = [
        (
            r#"{"at":5,"fault":{"Explode":{"node":1}}}"#,
            "fault 2: unknown variant `Explode`",
        ),
        (
            r#"{"at":5,"fault":{"Crash":{"node":1}}}"#,
            "fault 2: missing field `down_for`",
        ),
        (
            r#"{"at":5,"fault":{"Crash":{"node":1,"down_for":5,"extra":1}}}"#,
            "fault 2: has a field",
        ),
        (
            r#"{"at":5,"fault":{"Crash":{"node":"1","down_for":5}}}"#,
            "fault 2: invalid type: string",
        ),
        (
            r#"{"at":5,"fault":{"Crash":{"node":1,"down_for":-5}}}"#,
            "fault 2: invalid value",
        ),
        (
            r#"{"at":5.5,"fault":{"Crash":{"node":1,"down_for":5}}}"#,
            "fault 2: invalid type: floating point",
        ),
        (
            r#"{"at":5,"fault":{"Crash":{"node":5,"down_for":5}}}"#,
            "fault 2: node 5 does not exist",
        ),
        (
            r#"{"at":5,"fault":{"CutLink":{"from":2,"to":2,"duration":5}}}"#,
            "fault 2: a cut link needs two different nodes",
        ),
        (
            r#"{"at":5,"fault":{"Partition":{"group":[],"duration":5}}}"#,
            "fault 2: a partition needs",
        ),
        (
            r#"{"at":5,"fault":{"Partition":{"group":[1,9],"duration":5}}}"#,
            "fault 2: node 9 does not exist",
        ),
        (
            r#"{"at":5,"fault":{"SlowNode":{"node":1,"duration":5,"factor":0}}}"#,
            "fault 2: a slow node's factor",
        ),
        (
            r#"{"at":5,"fault":{"ClockSkew":{"node":1,"jump_us":0,"rate_ppm":0}}}"#,
            "fault 2: a clock's rate must be from 1 to 10000000 ppm, at most 10 times normal speed",
        ),
        (
            r#"{"at":5,"fault":{"ClockSkew":{"node":1,"jump_us":0,"rate_ppm":10000001}}}"#,
            "fault 2: a clock's rate must be from 1 to 10000000 ppm, at most 10 times normal speed",
        ),
        (
            r#"{"at":5,"fault":{"ClockSkew":{"node":1,"jump_us":0,"rate_ppm":4294967295}}}"#,
            "fault 2: a clock's rate must be from 1 to 10000000 ppm",
        ),
        (
            r#"{"at":5,"fault":{"SetNet":{"config":{"delay_min":9,"delay_max":1,"drop_ppm":0,"dup_ppm":0},"duration":5}}}"#,
            "fault 2: the network's delay_min",
        ),
        (
            r#"{"at":5,"fault":{"SetNet":{"config":{"delay_min":1,"delay_max":9,"drop_ppm":1000001,"dup_ppm":0},"duration":5}}}"#,
            "fault 2: drop_ppm and dup_ppm",
        ),
    ];
    for (bad, expected) in cases {
        let message = error(edit_faults(&scenario, &fault(bad)));
        assert!(message.starts_with(expected), "{bad}: {message}");
    }
    // The bounds themselves are allowed.
    for rate in [1, 10_000_000] {
        let skew = format!(
            r#"{{"at":5,"fault":{{"ClockSkew":{{"node":1,"jump_us":0,"rate_ppm":{rate}}}}}}}"#
        );
        ok(edit_faults(&scenario, &fault(&skew)));
    }
    assert!(error(edit_faults(&scenario, "{}")).starts_with("the faults are not a JSON list"));
    assert!(error(edit_faults(&scenario, "[1,")).starts_with("the faults are not a JSON list"));
    assert!(error(edit_faults(&scenario, "[1]")).starts_with("fault 1: invalid type"));
    assert!(error(edit_faults("11", "[]")).starts_with("bad scenario"));
    assert!(error(edit_faults("[]", "[]")).starts_with("bad scenario: not a JSON object"));
    assert!(error(edit_faults("{}", "[]")).starts_with("bad scenario: no nodes"));
}
