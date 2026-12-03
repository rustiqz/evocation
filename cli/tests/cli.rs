//! The `evocation` binary, end to end: every command, its output and exit code.

use evocation_core::{Event, Outcome, Trace};
use std::path::PathBuf;
use std::process::{Command, Stdio};

const PINNED_SEED: &str = "453"; // the lock service's pinned failing seed

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

fn evocation(args: &[&str]) -> Run {
    let out = Command::new(env!("CARGO_BIN_EXE_evocation"))
        .args(args)
        .output()
        .expect("the binary runs");
    let run = Run {
        code: out.status.code().expect("exited normally"),
        stdout: String::from_utf8(out.stdout).unwrap(),
        stderr: String::from_utf8(out.stderr).unwrap(),
    };
    assert!(!run.stderr.contains("panicked"), "{}", run.stderr);
    run
}

/// Run with stdout sent to `stdout` (not captured); returns code and stderr.
fn evocation_to(args: &[&str], stdout: impl Into<Stdio>) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_evocation"))
        .args(args)
        .stdout(stdout)
        .stderr(Stdio::piped())
        .output()
        .expect("the binary runs");
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(!stderr.contains("panicked"), "{stderr}");
    (out.status.code().expect("exited normally"), stderr)
}

/// A pipe whose reading end is already closed, like `| head` after it quit.
fn closed_pipe() -> std::io::PipeWriter {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    writer
}

/// A fresh path in Cargo's scratch directory for integration tests.
fn temp(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_file(&path);
    path
}

fn line_starting<'a>(text: &'a str, prefix: &str) -> &'a str {
    text.lines()
        .find(|l| l.starts_with(prefix))
        .unwrap_or_else(|| panic!("no line starting with {prefix:?} in:\n{text}"))
}

/// The hash printed on the `trace:` line.
fn printed_hash(stdout: &str) -> u64 {
    let line = line_starting(stdout, "trace:");
    let hex = line.rsplit(' ').next().unwrap();
    u64::from_str_radix(hex, 16).unwrap()
}

fn write_scenario(name: &str, variant: &str, seed: u64) -> PathBuf {
    let path = temp(name);
    let json = (lock_service::app().generate)(variant, seed).unwrap();
    std::fs::write(&path, json).unwrap();
    path
}

#[test]
fn list_shows_the_lock_service_and_its_variants() {
    let r = evocation(&["list"]);
    assert_eq!(r.code, 0);
    assert!(r.stdout.contains("lock-service"), "{}", r.stdout);
    assert!(r.stdout.contains("buggy (default), fenced"), "{}", r.stdout);
    assert!(r.stdout.contains("raft-kv"), "{}", r.stdout);
    assert!(r.stdout.contains("correct (default)"), "{}", r.stdout);
}

#[test]
fn raft_kv_runs_cleanly_and_replays_with_the_same_hash() {
    let run = evocation(&["run", "--app", "raft-kv", "--seed", "7"]);
    assert_eq!(run.code, 0, "{}", run.stdout);
    assert!(run.stdout.contains("completed"), "{}", run.stdout);
    let path = temp("raft7.json");
    std::fs::write(&path, (raft_kv::app().generate)("correct", 7).unwrap()).unwrap();
    let replay = evocation(&[
        "replay",
        "--app",
        "raft-kv",
        "--file",
        path.to_str().unwrap(),
    ]);
    assert_eq!(replay.code, 0);
    assert_eq!(printed_hash(&replay.stdout), printed_hash(&run.stdout));
    let hunt = evocation(&[
        "hunt", "--app", "raft-kv", "--seeds", "0..20", "--jobs", "2",
    ]);
    assert_eq!(hunt.code, 0, "{}", hunt.stdout);
    assert!(
        hunt.stdout.contains("no failure in seeds 0..20"),
        "{}",
        hunt.stdout
    );
}

#[test]
fn run_reports_the_violation_and_writes_a_matching_trace() {
    let trace_path = temp("run.jsonl");
    let r = evocation(&[
        "run",
        "--app",
        "lock-service",
        "--seed",
        PINNED_SEED,
        "--trace",
        trace_path.to_str().unwrap(),
    ]);
    assert_eq!(r.code, 1, "{}", r.stdout);
    assert!(
        line_starting(&r.stdout, "outcome:").contains("violation of no-stale-write"),
        "{}",
        r.stdout
    );
    // The trace file reads back, ends in the violation, and has the printed hash.
    let trace = Trace::from_json_lines(&std::fs::read_to_string(&trace_path).unwrap()).unwrap();
    assert!(matches!(
        trace.entries.last().unwrap().event,
        Event::Violation { .. }
    ));
    assert_eq!(trace.hash(), printed_hash(&r.stdout));
}

#[test]
fn run_of_the_fixed_variant_is_clean() {
    let r = evocation(&[
        "run",
        "--app",
        "lock-service",
        "--variant",
        "fenced",
        "--seed",
        PINNED_SEED,
    ]);
    assert_eq!(r.code, 0, "{}", r.stdout);
    assert!(r.stdout.contains("completed"), "{}", r.stdout);
}

#[test]
fn replay_of_a_saved_scenario_matches_the_seed_run() {
    let file = write_scenario("replay.json", "buggy", 453);
    let replay = evocation(&[
        "replay",
        "--app",
        "lock-service",
        "--file",
        file.to_str().unwrap(),
    ]);
    let run = evocation(&["run", "--app", "lock-service", "--seed", PINNED_SEED]);
    assert_eq!(replay.code, 1);
    assert_eq!(printed_hash(&replay.stdout), printed_hash(&run.stdout));
    assert_eq!(
        line_starting(&replay.stdout, "outcome:"),
        line_starting(&run.stdout, "outcome:")
    );
}

#[test]
fn hitting_the_event_limit_counts_as_a_failure() {
    let path = temp("limit.json");
    let json = (lock_service::app().generate)("fenced", 0).unwrap();
    let small_limit = json.replace("\"max_events\":100000", "\"max_events\":10");
    assert_ne!(json, small_limit, "the scenario format changed");
    std::fs::write(&path, small_limit).unwrap();
    let r = evocation(&[
        "replay",
        "--app",
        "lock-service",
        "--variant",
        "fenced",
        "--file",
        path.to_str().unwrap(),
    ]);
    assert_eq!(r.code, 1, "{}", r.stdout);
    assert!(r.stdout.contains("event limit"), "{}", r.stdout);
}

#[test]
fn hunt_finds_the_lowest_failing_seed_with_any_number_of_jobs() {
    // The answer, found the slow way: one seed after another.
    let app = lock_service::app();
    let lowest = (0..200)
        .find(|&seed| {
            let json = (app.generate)("buggy", seed).unwrap();
            (app.check)("buggy", &json).unwrap() != Outcome::Completed
        })
        .expect("a failing seed below 200");

    let expected = format!("lowest failing seed: {lowest}");
    let mut outputs = Vec::new();
    for jobs in ["1", "8"] {
        let r = evocation(&[
            "hunt",
            "--app",
            "lock-service",
            "--seeds",
            "0..200",
            "--jobs",
            jobs,
        ]);
        assert_eq!(r.code, 1, "{}", r.stdout);
        assert_eq!(line_starting(&r.stdout, "lowest"), expected);
        // Everything after the first line (which names the job count) agrees.
        outputs.push(r.stdout.lines().skip(1).collect::<Vec<_>>().join("\n"));
    }
    assert_eq!(outputs[0], outputs[1]);
}

#[test]
fn hunt_of_the_fixed_variant_is_clean() {
    let r = evocation(&[
        "hunt",
        "--app",
        "lock-service",
        "--variant",
        "fenced",
        "--seeds",
        "0..100",
    ]);
    assert_eq!(r.code, 0, "{}", r.stdout);
    assert!(
        r.stdout.contains("no failure in seeds 0..100"),
        "{}",
        r.stdout
    );
}

#[test]
fn shrink_writes_a_scenario_that_replays_to_the_violation() {
    let out = temp("min.json");
    let r = evocation(&[
        "shrink",
        "--app",
        "lock-service",
        "--seed",
        PINNED_SEED,
        "--out",
        out.to_str().unwrap(),
    ]);
    assert_eq!(r.code, 1, "{}{}", r.stdout, r.stderr);
    assert!(
        line_starting(&r.stdout, "shrunk:").contains("violation of no-stale-write"),
        "{}",
        r.stdout
    );
    // The summary: twelve faults down to one, no ops, and the run now ends at
    // the violation (1.130102 s) instead of after 10 s.
    assert_eq!(line_starting(&r.stdout, "faults:"), "faults:   12 -> 1");
    assert_eq!(line_starting(&r.stdout, "ops:"), "ops:      0 -> 0");
    assert_eq!(
        line_starting(&r.stdout, "deadline:"),
        "deadline: 10.000000 s -> 1.130102 s"
    );

    let replay = evocation(&[
        "replay",
        "--app",
        "lock-service",
        "--file",
        out.to_str().unwrap(),
    ]);
    assert_eq!(replay.code, 1, "{}", replay.stdout);
    assert!(
        line_starting(&replay.stdout, "outcome:").contains("violation of no-stale-write"),
        "{}",
        replay.stdout
    );

    // Shrinking from the saved file instead of the seed gives the same result.
    let file = write_scenario("shrink-input.json", "buggy", 453);
    let again = temp("min-again.json");
    let r = evocation(&[
        "shrink",
        "--app",
        "lock-service",
        "--file",
        file.to_str().unwrap(),
        "--out",
        again.to_str().unwrap(),
    ]);
    assert_eq!(r.code, 1);
    assert_eq!(
        std::fs::read_to_string(&out).unwrap(),
        std::fs::read_to_string(&again).unwrap()
    );
}

#[test]
fn shrinking_a_scenario_that_does_not_fail_is_an_input_error() {
    let r = evocation(&[
        "shrink",
        "--app",
        "lock-service",
        "--variant",
        "fenced",
        "--seed",
        PINNED_SEED,
    ]);
    assert_eq!(r.code, 2, "{}", r.stdout);
    assert!(r.stderr.contains("does not fail"), "{}", r.stderr);
}

#[test]
fn usage_and_input_errors_exit_with_2() {
    let missing = temp("does-not-exist.json");
    let missing = missing.to_str().unwrap();
    let garbage = temp("garbage.json");
    std::fs::write(&garbage, "not json").unwrap();
    let garbage = garbage.to_str().unwrap();
    let no_dir = temp("no-such-dir");
    let unwritable = no_dir.join("trace.jsonl");
    let unwritable = unwritable.to_str().unwrap();

    let cases: &[&[&str]] = &[
        &[],
        &["frobnicate"],
        &["run", "--app", "lock-service"],
        &["run", "--app", "nope", "--seed", "1"],
        &[
            "run",
            "--app",
            "lock-service",
            "--variant",
            "nope",
            "--seed",
            "1",
        ],
        &["run", "--app", "lock-service", "--seed", "-1"],
        &[
            "run",
            "--app",
            "lock-service",
            "--seed",
            "1",
            "--trace",
            unwritable,
        ],
        &["hunt", "--app", "lock-service", "--seeds", "5..5"],
        &["hunt", "--app", "lock-service", "--seeds", "x..9"],
        &["hunt", "--app", "lock-service", "--jobs", "0"],
        &["hunt", "--app", "lock-service", "--jobs", "257"],
        &["hunt", "--app", "lock-service", "--jobs", "-1"],
        &["replay", "--app", "lock-service", "--file", missing],
        &["replay", "--app", "lock-service", "--file", garbage],
        &["shrink", "--app", "lock-service"],
        &[
            "shrink",
            "--app",
            "lock-service",
            "--seed",
            "1",
            "--file",
            garbage,
        ],
        &["shrink", "--app", "lock-service", "--file", garbage],
    ];
    for args in cases {
        let r = evocation(args);
        assert_eq!(r.code, 2, "{args:?}: {}{}", r.stdout, r.stderr);
        assert!(!r.stderr.is_empty(), "{args:?} printed no error");
    }
}

#[test]
fn the_jobs_limit_is_inclusive() {
    for jobs in ["1", "256"] {
        let r = evocation(&[
            "hunt",
            "--app",
            "lock-service",
            "--variant",
            "fenced",
            "--seeds",
            "0..3",
            "--jobs",
            jobs,
        ]);
        assert_eq!(r.code, 0, "--jobs {jobs}: {}{}", r.stdout, r.stderr);
        assert!(
            r.stdout.contains(&format!("with {jobs} jobs")),
            "{}",
            r.stdout
        );
    }
}

#[test]
fn a_closed_stdout_pipe_is_not_an_error() {
    // The hunt still runs to the end and reports through its exit code.
    let args = ["hunt", "--app", "lock-service", "--seeds", "0..200"];
    let (code, stderr) = evocation_to(&args, closed_pipe());
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.is_empty(), "{stderr}");

    let (code, stderr) = evocation_to(&["list"], closed_pipe());
    assert_eq!(code, 0, "{stderr}");

    // Files are still written.
    let out = temp("min-closed-pipe.json");
    let args = [
        "shrink",
        "--app",
        "lock-service",
        "--seed",
        PINNED_SEED,
        "--out",
        out.to_str().unwrap(),
    ];
    let (code, stderr) = evocation_to(&args, closed_pipe());
    assert_eq!(code, 1, "{stderr}");
    assert!(std::fs::read_to_string(&out).unwrap().contains("Pause"));
}

#[cfg(target_os = "linux")]
#[test]
fn a_full_stdout_exits_with_2() {
    for args in [
        &["list"][..],
        &[
            "run",
            "--app",
            "lock-service",
            "--variant",
            "fenced",
            "--seed",
            "1",
        ],
        &["hunt", "--app", "lock-service", "--seeds", "0..50"],
    ] {
        let full = std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .unwrap();
        let (code, stderr) = evocation_to(args, full);
        assert_eq!(code, 2, "{args:?}: {stderr}");
        assert!(
            stderr.contains("cannot write to stdout"),
            "{args:?}: {stderr}"
        );
    }
}

#[test]
fn a_swarm_failure_from_hunt_reproduces_with_run_and_shrink() {
    let hunt = evocation(&[
        "hunt",
        "--app",
        "lock-service",
        "--seeds",
        "0..300",
        "--swarm",
    ]);
    assert_eq!(hunt.code, 1, "{}", hunt.stdout);
    assert!(hunt.stdout.contains("(buggy, swarm)"), "{}", hunt.stdout);
    let seed = line_starting(&hunt.stdout, "lowest failing seed: ")
        .rsplit(' ')
        .next()
        .unwrap()
        .to_string();
    let args = format!("--app lock-service --variant buggy --seed {seed} --swarm");
    let replay = line_starting(&hunt.stdout, "replay:");
    assert_eq!(replay, format!("replay:  evocation run {args}"));
    let shrink_hint = line_starting(&hunt.stdout, "shrink:");
    assert_eq!(
        shrink_hint,
        format!("shrink:  evocation shrink {args} --out min.json")
    );
    let outcome = line_starting(&hunt.stdout, "outcome:");

    // The hinted `run` reproduces the outcome exactly.
    let args: Vec<&str> = args.split(' ').collect();
    let run = evocation(&[&["run"], &args[..]].concat());
    assert_eq!(run.code, 1, "{}", run.stdout);
    assert_eq!(line_starting(&run.stdout, "outcome:"), outcome);
    assert!(
        run.stdout.contains(&format!("seed {seed}, swarm")),
        "{}",
        run.stdout
    );

    // The hinted `shrink` keeps the invariant, and its result replays to it.
    let out = temp("swarm-min.json");
    let shrink = evocation(&[&["shrink"], &args[..], &["--out", out.to_str().unwrap()]].concat());
    assert_eq!(shrink.code, 1, "{}", shrink.stdout);
    let shrunk = line_starting(&shrink.stdout, "shrunk:");
    assert!(shrunk.contains("violation of no-stale-write"), "{shrunk}");
    let replay = evocation(&[
        "replay",
        "--app",
        "lock-service",
        "--file",
        out.to_str().unwrap(),
    ]);
    assert_eq!(replay.code, 1);
    assert!(line_starting(&replay.stdout, "outcome:").contains("violation of no-stale-write"));

    // Without --swarm the same seed is a different scenario.
    let normal = evocation(&["run", "--app", "lock-service", "--seed", &seed]);
    assert_ne!(printed_hash(&normal.stdout), printed_hash(&run.stdout));
}

#[test]
fn swarm_needs_a_seed_when_shrinking() {
    let path = write_scenario("swarm-file.json", "buggy", 1);
    let r = evocation(&[
        "shrink",
        "--app",
        "lock-service",
        "--file",
        path.to_str().unwrap(),
        "--swarm",
    ]);
    assert_eq!(r.code, 2, "{}", r.stdout);
    assert!(r.stderr.contains("--seed"), "{}", r.stderr);
}

#[test]
fn tui_without_a_terminal_exits_2_and_runs_nothing() {
    // The test harness captures stdout, so it is not a terminal.
    let r = evocation(&["tui", "--app", "lock-service", "--seed", "11"]);
    assert_eq!(r.code, 2, "{}", r.stdout);
    assert!(r.stderr.contains("tui needs a terminal"), "{}", r.stderr);
    assert!(r.stdout.is_empty(), "{}", r.stdout);
    // Usage errors still come first, from clap.
    let r = evocation(&[
        "tui",
        "--app",
        "lock-service",
        "--file",
        "x.json",
        "--swarm",
    ]);
    assert_eq!(r.code, 2);
    assert!(r.stderr.contains("cannot be used with"), "{}", r.stderr);
}

/// `hunt --all --json` output, one parsed JSON value per line.
fn hunt_all_json(
    app: &str,
    variant: &str,
    seeds: &str,
    jobs: &str,
) -> (i32, Vec<serde_json::Value>) {
    let r = evocation(&[
        "hunt",
        "--app",
        app,
        "--variant",
        variant,
        "--seeds",
        seeds,
        "--swarm",
        "--all",
        "--json",
        "--jobs",
        jobs,
    ]);
    let lines = r
        .stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("not JSON ({e}): {l}")))
        .collect();
    (r.code, lines)
}

#[test]
fn hunt_all_json_lists_exactly_the_seeds_whose_run_fails() {
    // Two ranges with several failures; raft-kv amnesia fails two different
    // invariants in 0..40 (swarm mode).
    for (app, variant, seeds) in [
        ("lock-service", "buggy", 0..120),
        ("raft-kv", "amnesia", 0..40),
    ] {
        // The answer, found the slow way: `evocation run` on every seed.
        let mut expected = Vec::new();
        for seed in seeds.clone() {
            let seed_text = seed.to_string();
            let r = evocation(&[
                "run",
                "--app",
                app,
                "--variant",
                variant,
                "--seed",
                &seed_text,
                "--swarm",
            ]);
            let outcome = line_starting(&r.stdout, "outcome:");
            if r.code == 0 {
                continue;
            }
            let failure = match outcome.strip_prefix("outcome: violation of ") {
                Some(rest) => {
                    let invariant = rest.split(' ').next().unwrap();
                    serde_json::json!({ "seed": seed, "outcome": { "kind": "violation", "invariant": invariant } })
                }
                None => serde_json::json!({ "seed": seed, "outcome": { "kind": "event_limit" } }),
            };
            expected.push(failure);
        }
        assert!(
            expected.len() >= 2,
            "{app} {variant}: want several failures, got {expected:?}"
        );
        let range = format!("{}..{}", seeds.start, seeds.end);
        expected.push(serde_json::json!({ "searched": range, "failures": expected.len() }));

        let (code, one) = hunt_all_json(app, variant, &range, "1");
        assert_eq!(code, 1);
        assert_eq!(one, expected, "{app} {variant}");
        // Any thread count gives the same lines.
        let (code, four) = hunt_all_json(app, variant, &range, "4");
        assert_eq!(code, 1);
        assert_eq!(four, one, "{app} {variant} with 4 jobs");
    }
    // raft-kv amnesia's two failures name different invariants.
    let (_, lines) = hunt_all_json("raft-kv", "amnesia", "0..40", "2");
    let invariants: Vec<&str> = lines
        .iter()
        .filter_map(|l| l["outcome"]["invariant"].as_str())
        .collect();
    assert_eq!(invariants, ["leader-completeness", "state-machine-safety"]);
}

#[test]
fn hunt_all_without_failures_and_in_text() {
    let (code, lines) = hunt_all_json("lock-service", "fenced", "0..50", "2");
    assert_eq!(code, 0);
    assert_eq!(
        lines,
        [serde_json::json!({ "searched": "0..50", "failures": 0 })]
    );

    // Without --json: a header, one line per failure, a count.
    let r = evocation(&[
        "hunt",
        "--app",
        "lock-service",
        "--seeds",
        "0..120",
        "--swarm",
        "--all",
        "--jobs",
        "2",
    ]);
    assert_eq!(r.code, 1, "{}", r.stdout);
    let lines: Vec<&str> = r.stdout.lines().collect();
    assert_eq!(
        lines[0],
        "hunting lock-service (buggy, swarm) over seeds 0..120 with 2 jobs, every failure"
    );
    assert!(
        lines[1].starts_with("seed 14: violation of no-stale-write at "),
        "{}",
        r.stdout
    );
    assert!(
        lines[2].starts_with("seed 103: violation of no-stale-write at "),
        "{}",
        r.stdout
    );
    assert_eq!(lines[3], "2 failing seeds in seeds 0..120");
    assert_eq!(lines.len(), 4);

    // --json needs --all.
    let r = evocation(&["hunt", "--app", "lock-service", "--json"]);
    assert_eq!(r.code, 2);
    assert!(r.stderr.contains("--all"), "{}", r.stderr);
}

#[test]
fn plain_hunt_output_is_unchanged() {
    // The whole output of a plain hunt, as before `--all` existed.
    let r = evocation(&[
        "hunt",
        "--app",
        "lock-service",
        "--seeds",
        "0..200",
        "--jobs",
        "2",
    ]);
    assert_eq!(r.code, 1);
    let args = "--app lock-service --variant buggy --seed 11";
    assert_eq!(
        r.stdout,
        format!(
            "hunting lock-service (buggy) over seeds 0..200 with 2 jobs\n\
             lowest failing seed: 11\n\
             outcome: violation of no-stale-write at 4.729088 s (trace entry 1562): resource accepted token 8 after token 11\n\
             replay:  evocation run {args}\n\
             shrink:  evocation shrink {args} --out min.json\n"
        )
    );
}
