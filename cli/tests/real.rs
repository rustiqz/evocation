//! R9.6 on a real cluster: `evocation real` runs an app as five OS
//! processes over TCP on 127.0.0.1, with real pauses and crashes.
//!
//! - lock-service buggy: pausing the lock holder past its lease gives a real
//!   stale write;
//! - fenced: the same fault happens (a stale write is rejected), and the
//!   verdict holds; with crashes and restarts as well, it still holds;
//! - raft-kv correct under pauses and crashes: its client's history is
//!   linearizable; figure-8 reports a verdict;
//! - the driver cleans up: killed with SIGKILL during a pause it leaves no
//!   process behind; stopped with SIGINT it also deletes its run directory;
//! - partition and netem need sudo: refused, the run fails with a clear
//!   message. The real ones run only with `EVOCATION_REAL_ROOT=1` (and sudo
//!   allowed); otherwise that test says why it skipped.
//!
//! Real time is not deterministic. Each run takes 6 to 8 s, and a run that
//! did not meet its timing condition is tried again, up to 3 times, so a
//! busy machine retries instead of failing. A violation of a correct variant
//! is never retried. Linux only (signals via `kill`, `setpriv`).
#![cfg(target_os = "linux")]

use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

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

/// Notes among the record's notable events whose text starts with `prefix`.
fn notes(record: &Value, prefix: &str) -> usize {
    record["notable"]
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
    check_record_of(record, "lock-service", variant);
    assert_eq!(record["verdict"]["invariant"], "no-stale-write");
    assert_eq!(record["client_ops"].as_array().unwrap().len(), 0);
}

fn check_record_of(record: &Value, app: &str, variant: &str) {
    assert_eq!(record["app"], app);
    assert_eq!(record["variant"], variant);
    assert_eq!(record["nodes"], 5);
    assert_eq!(record["ports"].as_array().unwrap().len(), 25);
    assert!(record["duration_ms"].as_u64().unwrap() >= 6000);
    // Compact (design 23, feat/m9-real-memory): counts, notable events and
    // a tail; every event is in the events file next to the record.
    assert!(record.get("history").is_none());
    let total = record["events"]["total"].as_u64().unwrap();
    assert!(total > 100);
    let counted: u64 = record["events"]["by_type"]
        .as_object()
        .unwrap()
        .values()
        .map(|n| n.as_u64().unwrap())
        .sum();
    assert_eq!(counted, total);
    let file = PathBuf::from(record["events"]["file"].as_str().expect("an events file"));
    let lines = std::fs::read_to_string(&file).expect("the events file");
    assert_eq!(lines.lines().count() as u64, total);
    let _ = std::fs::remove_file(&file);
    for entry in record["notable"].as_array().unwrap() {
        let kind = entry["event"]["type"].as_str().unwrap();
        assert!(
            !["Sent", "Delivered", "TimerSet", "State"].contains(&kind),
            "{entry}"
        );
    }
    let mut per_type = std::collections::BTreeMap::new();
    for entry in record["tail"].as_array().unwrap() {
        *per_type
            .entry(entry["event"]["type"].to_string())
            .or_insert(0) += 1;
    }
    assert!(per_type.values().all(|&n| n <= 100), "{per_type:?}");
    for fault in record["faults"].as_array().unwrap() {
        assert!(fault["at_us"].is_u64(), "{fault}");
        assert!(!fault["nodes"].as_array().unwrap().is_empty(), "{fault}");
    }
}

/// Answered raft-kv operations other than `NotLeader`.
fn answered(record: &Value) -> usize {
    record["client_ops"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|op| op["returned"].is_object())
        .filter(|op| op["returned"]["response"].get("NotLeader").is_none())
        .count()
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
        let restarts = run.record["notable"]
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
    let (code, stderr) = run(&[
        "real",
        "--app",
        "raft-kv",
        "--variant",
        "amnesia",
        "--duration",
        "1",
    ]);
    assert_eq!(code, 2);
    assert!(
        stderr.contains("breaks the environment, which only the simulator does"),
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

#[test]
fn raft_kv_correct_stays_linearizable_through_pauses_and_crashes() {
    for attempt in 1..=ATTEMPTS {
        let seed = attempt.to_string();
        let run = real(
            "raft-correct",
            &[
                "--app",
                "raft-kv",
                "--duration",
                "8",
                "--nemesis",
                "random",
                "--seed",
                &seed,
            ],
        );
        check_record_of(&run.record, "raft-kv", "correct");
        // Never violated, whatever the timing.
        assert_eq!(run.code, 0, "{}", run.stdout);
        assert_eq!(run.record["verdict"]["invariant"], "linearizability");
        assert!(
            run.stdout.contains("verdict: linearizability holds"),
            "{}",
            run.stdout
        );
        // Ops are numbered in invocation order, from 0, without gaps.
        let ops = run.record["client_ops"].as_array().unwrap();
        for (i, op) in ops.iter().enumerate() {
            assert_eq!(op["op"].as_u64(), Some(i as u64), "{op}");
        }
        let hit = faults(&run.record, "pause") + faults(&run.record, "crash");
        if hit >= 1 && answered(&run.record) >= 50 {
            return;
        }
        eprintln!("attempt {attempt}: {hit} faults, too few answers; retrying");
    }
    panic!("raft-kv made no progress under faults in {ATTEMPTS} attempts");
}

#[test]
fn raft_kv_figure_8_reports_a_verdict() {
    let run = real(
        "raft-figure-8",
        &[
            "--app",
            "raft-kv",
            "--variant",
            "figure-8",
            "--duration",
            "6",
        ],
    );
    check_record_of(&run.record, "raft-kv", "figure-8");
    let invariant = run.record["verdict"]["invariant"].as_str().unwrap();
    assert!(invariant.starts_with("linearizability"), "{invariant}");
    assert_eq!(run.code == 0, run.record["verdict"]["ok"] == true);
}

/// The rest of a driver's stderr, still being read.
type Lines = std::io::Lines<BufReader<std::process::ChildStderr>>;

/// A driver started by `start_until_pause`.
struct Started {
    driver: std::process::Child,
    dir: PathBuf,
    /// Its port lock file.
    lock: PathBuf,
    /// The five nodes and the client.
    pids: Vec<u32>,
    /// The rest of its stderr.
    lines: Lines,
}

/// Start `evocation real` for 30 s with `nemesis` and wait for its first
/// pause.
fn start_until_pause(nemesis: &str) -> Started {
    let mut driver = Command::new(env!("CARGO_BIN_EXE_evocation"))
        .args(["real", "--app", "raft-kv", "--duration", "30"])
        .args(["--nemesis", nemesis])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(driver.stderr.take().unwrap()).lines();
    let mut dir = None;
    let mut lock = None;
    let mut pids = Vec::new();
    for line in lines.by_ref().map_while(Result::ok) {
        if let Some(path) = line.strip_prefix("real: run directory ") {
            dir = Some(PathBuf::from(path));
        }
        if let Some(path) = line.split("(lock file ").nth(1) {
            lock = Some(PathBuf::from(path.trim_end_matches(')')));
        }
        if let Some(pid) = line.split("(pid ").nth(1) {
            pids.push(pid.trim_end_matches(')').parse().unwrap());
        }
        if line.contains(" pause [") {
            break;
        }
    }
    // Five nodes and the client.
    assert_eq!(pids.len(), 6, "{pids:?}");
    Started {
        driver,
        dir: dir.expect("a run directory"),
        lock: lock.expect("a lock file"),
        pids,
        lines,
    }
}

/// True if `pid` is gone (or a zombie, which is dead and only waits to be
/// reaped).
fn gone(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat
            .rsplit(')')
            .next()
            .is_some_and(|rest| rest.trim_start().starts_with('Z')),
    }
}

/// Wait up to about 5 s (250 checks, 20 ms apart) for every pid to go.
fn wait_until_gone(pids: &[u32]) {
    for _ in 0..250 {
        if pids.iter().all(|&p| gone(p)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("still running: {pids:?}");
}

fn have_setpriv() -> bool {
    Command::new("setpriv")
        .args(["--pdeathsig", "KILL", "true"])
        .status()
        .is_ok_and(|s| s.success())
}

#[test]
fn killing_the_driver_during_a_pause_leaves_no_process() {
    if !have_setpriv() {
        eprintln!("skipped: setpriv --pdeathsig is not available here");
        return;
    }
    let Started {
        mut driver,
        dir,
        lock,
        pids,
        ..
    } = start_until_pause("pause");
    // SIGKILL: the driver cannot clean up; the kernel kills its children,
    // the paused one too.
    driver.kill().unwrap();
    driver.wait().unwrap();
    wait_until_gone(&pids);
    // Nobody could delete the directory and the lock file; this test does.
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_file(lock);
}

#[test]
fn sigint_during_a_pause_stops_everything_and_deletes_the_run_directory() {
    let Started {
        mut driver,
        dir,
        lock,
        pids,
        lines,
    } = start_until_pause("pause");
    assert!(dir.is_dir());
    let status = Command::new("kill")
        .args(["-INT", &driver.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let rest: String = lines.map_while(Result::ok).collect::<Vec<_>>().join("\n");
    let code = driver.wait().unwrap().code();
    assert_eq!(code, Some(2), "{rest}");
    assert!(rest.contains("stopped by SIGINT"), "{rest}");
    wait_until_gone(&pids);
    assert!(!dir.exists(), "{} is still there", dir.display());
    assert!(!lock.exists(), "{} is still there", lock.display());
}

#[test]
fn network_faults_without_sudo_fail_with_a_clear_message() {
    // `false` stands in for a sudo that refuses.
    let out = Command::new(env!("CARGO_BIN_EXE_evocation"))
        .args(["real", "--app", "raft-kv", "--duration", "1"])
        .args(["--nemesis", "partition"])
        .env("EVOCATION_SUDO", "false")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("through `sudo -n`"), "{stderr}");
    assert!(stderr.contains("ops/real-sudoers"), "{stderr}");
    assert!(!stderr.contains("node 0 started"), "{stderr}");
}

/// Partitions and netem for real: only with `EVOCATION_REAL_ROOT=1` and
/// sudo allowed to run the commands (see ops/real-sudoers).
#[test]
fn raft_kv_correct_holds_through_partitions_and_netem() {
    if std::env::var("EVOCATION_REAL_ROOT").as_deref() != Ok("1") {
        eprintln!(
            "skipped: set EVOCATION_REAL_ROOT=1 to run the partition and netem faults \
             (they need sudo for iptables and tc, see ops/real-sudoers)"
        );
        return;
    }
    let run = real(
        "raft-root",
        &[
            "--app",
            "raft-kv",
            "--duration",
            "12",
            "--nemesis",
            "partition,netem",
        ],
    );
    check_record_of(&run.record, "raft-kv", "correct");
    assert_eq!(run.code, 0, "{}", run.stdout);
    assert!(faults(&run.record, "partition") + faults(&run.record, "netem") >= 1);
    assert!(answered(&run.record) >= 50);
}

/// Every fault that starts has its end in the record: one that is still on
/// when the run ends is ended then, and logged "end of run". Partition and
/// netem go through `true` in place of sudo, so nothing is really cut: only
/// the driver's schedule runs.
#[test]
fn faults_still_on_at_the_end_are_ended_and_logged() {
    for seed in ["2", "3", "9"] {
        let out = Command::new(env!("CARGO_BIN_EXE_evocation"))
            .args([
                "real",
                "--app",
                "raft-kv",
                "--duration",
                "2",
                "--seed",
                seed,
            ])
            .args(["--nemesis", "pause,partition,netem"])
            .arg("--out")
            .arg(std::env::temp_dir().join(format!(
                "evocation-real-end-{seed}-{}.json",
                std::process::id()
            )))
            .env("EVOCATION_SUDO", "true")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{stderr}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let path = stdout
            .lines()
            .find_map(|l| l.strip_prefix("record: "))
            .expect("a record line");
        let record: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let _ = std::fs::remove_file(path);
        if let Some(events) = record["events"]["file"].as_str() {
            let _ = std::fs::remove_file(events);
        }
        let faults = record["faults"].as_array().unwrap();
        let count = |kind: &str| faults.iter().filter(|f| f["kind"] == kind).count();
        assert_eq!(count("pause"), count("resume"), "{faults:?}");
        assert_eq!(count("partition"), count("heal"), "{faults:?}");
        assert_eq!(count("netem"), count("netem-end"), "{faults:?}");
        let ended = faults
            .iter()
            .filter(|f| f["detail"] == "end of run")
            .count();
        if ended >= 1 {
            return;
        }
        eprintln!("seed {seed}: no fault was still on at the end; trying the next");
    }
    panic!("no run had a fault still on at its end");
}
