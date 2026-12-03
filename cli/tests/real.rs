//! R9.6 on a real cluster: `evocation real` runs lock-service as five OS
//! processes over TCP on 127.0.0.1, with real pauses and crashes.
//!
//! - buggy: pausing the lock holder past its lease gives a real stale write;
//! - fenced: the same fault happens (a stale write is rejected), and the
//!   verdict holds;
//! - fenced with crashes and restarts as well: still holds.
//!
//! Real time is not deterministic. Each run takes 6 to 8 s, and a run that
//! did not meet its timing condition is tried again, up to 3 times, so a
//! busy machine retries instead of failing. Linux only (signals via `kill`).
#![cfg(target_os = "linux")]

use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

const ATTEMPTS: u32 = 3;

struct Real {
    code: i32,
    stdout: String,
    record: Value,
}

/// `evocation real` with `args`; the record is read back from its file.
fn real(name: &str, args: &[&str]) -> Real {
    let path: PathBuf = std::env::temp_dir().join(format!(
        "evocation-real-test-{name}-{}.json",
        std::process::id()
    ));
    let out = Command::new(env!("CARGO_BIN_EXE_evocation"))
        .arg("real")
        .args(args)
        .arg("--out")
        .arg(&path)
        .output()
        .expect("the binary runs");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("panicked"), "{stderr}");
    let code = out.status.code().expect("exited normally");
    assert!(code == 0 || code == 1, "exit {code}: {stderr}");
    let record = serde_json::from_slice(&std::fs::read(&path).expect("a record")).expect("JSON");
    let _ = std::fs::remove_file(&path);
    Real {
        code,
        stdout: String::from_utf8(out.stdout).unwrap(),
        record,
    }
}

/// Notes from the history whose text starts with `prefix`.
fn notes(record: &Value, prefix: &str) -> usize {
    record["history"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| {
            e["event"]["type"] == "Note" && e["event"]["text"].as_str().unwrap().starts_with(prefix)
        })
        .count()
}

fn faults(record: &Value, kind: &str) -> usize {
    record["faults"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["kind"] == kind)
        .count()
}

/// The record's shape (R9.5), checked on every run.
fn check_record(record: &Value, variant: &str) {
    assert_eq!(record["app"], "lock-service");
    assert_eq!(record["variant"], variant);
    assert_eq!(record["nodes"], 5);
    assert!(record["duration_ms"].as_u64().unwrap() >= 6000);
    assert!(record["history"].as_array().unwrap().len() > 100);
    for fault in record["faults"].as_array().unwrap() {
        assert!(fault["at_us"].is_u64() && fault["node"].is_u64(), "{fault}");
    }
    assert_eq!(record["verdict"]["invariant"], "no-stale-write");
}

#[test]
fn buggy_shows_a_real_stale_write_after_pausing_the_holder() {
    for attempt in 1..=ATTEMPTS {
        let run = real(
            "buggy",
            &[
                "--app",
                "lock-service",
                "--variant",
                "buggy",
                "--duration",
                "8",
                "--nemesis",
                "holder",
            ],
        );
        check_record(&run.record, "buggy");
        assert!(faults(&run.record, "pause") >= 1);
        if run.code == 1 {
            let message = run.record["verdict"]["message"].as_str().unwrap();
            assert!(message.starts_with("resource accepted token "), "{message}");
            assert_eq!(run.record["verdict"]["ok"], false);
            assert!(
                run.stdout.contains("verdict: no-stale-write VIOLATED"),
                "{}",
                run.stdout
            );
            return;
        }
        eprintln!("attempt {attempt}: no stale write this time; retrying");
    }
    panic!("buggy showed no stale write in {ATTEMPTS} attempts");
}

#[test]
fn fenced_rejects_the_stale_write_and_holds() {
    for attempt in 1..=ATTEMPTS {
        let run = real(
            "fenced",
            &[
                "--app",
                "lock-service",
                "--variant",
                "fenced",
                "--duration",
                "8",
                "--nemesis",
                "holder",
            ],
        );
        check_record(&run.record, "fenced");
        // Never violated, whatever the timing.
        assert_eq!(run.code, 0, "{}", run.stdout);
        assert_eq!(run.record["verdict"]["ok"], true);
        // The fault did happen if the resource had to turn a stale write away.
        if notes(&run.record, "rejected stale write") >= 1 {
            assert!(notes(&run.record, "accepted write") >= 1);
            return;
        }
        eprintln!("attempt {attempt}: no stale write was attempted; retrying");
    }
    panic!("fenced never had to reject a stale write in {ATTEMPTS} attempts");
}

#[test]
fn fenced_holds_through_crashes_and_restarts() {
    for attempt in 1..=ATTEMPTS {
        let seed = attempt.to_string();
        let run = real(
            "fenced-both",
            &[
                "--app",
                "lock-service",
                "--variant",
                "fenced",
                "--duration",
                "6",
                "--nemesis",
                "both",
                "--seed",
                &seed,
            ],
        );
        check_record(&run.record, "fenced");
        assert_eq!(run.code, 0, "{}", run.stdout);
        let restarts = run.record["history"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["event"]["type"] == "Restart")
            .count();
        // Every restart in the faults is a new process that reported in.
        if faults(&run.record, "crash") >= 1 && restarts >= 1 {
            assert!(restarts <= faults(&run.record, "restart"));
            return;
        }
        eprintln!("attempt {attempt}: no crash and restart this time; retrying");
    }
    panic!("no crash and restart in {ATTEMPTS} attempts");
}

#[test]
fn bad_input_is_a_usage_error() {
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_evocation"))
            .args(args)
            .output()
            .unwrap();
        (
            out.status.code().unwrap(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (code, stderr) = run(&["real", "--app", "raft-kv", "--duration", "1"]);
    assert_eq!(code, 2);
    assert!(
        stderr.contains("raft-kv does not run on a real cluster yet"),
        "{stderr}"
    );
    let (code, stderr) = run(&[
        "real",
        "--app",
        "lock-service",
        "--duration",
        "1",
        "--nemesis",
        "chaos",
    ]);
    assert_eq!(code, 2);
    assert!(stderr.contains("unknown nemesis 'chaos'"), "{stderr}");
    let (code, _) = run(&["real", "--app", "lock-service", "--duration", "0"]);
    assert_eq!(code, 2);
}
