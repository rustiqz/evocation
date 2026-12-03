//! Browser playground wrapper (milestone M6).
//!
//! The page talks to Rust through six functions: [`list_apps`],
//! [`list_scenarios`], [`hunt`], [`run`], [`shrink`] and [`edit_faults`]. Each returns one JSON string, either
//! `{"ok": ...}` or `{"error": "..."}`, so JavaScript never has to catch a
//! Rust error and bad input can never panic.
//!
//! Three rules keep JavaScript from corrupting data (its numbers are 64-bit
//! floats, exact only up to 2^53 - 1):
//! - seeds go in and out as decimal strings, trace hashes as 16-digit hex;
//! - a scenario is an opaque string: JavaScript hands back exactly what it got;
//! - any other integer too big for a JavaScript number becomes a string.
//!
//! `hunt`, `run` and `shrink` take a `swarm` flag: a seed then builds its
//! swarm-mode scenario, as `--swarm` does in the CLI. A scenario already
//! holds its faults, so `swarm` with a scenario is an error.
//!
//! The work happens in plain functions returning `Result<Value, String>`, so
//! native tests can call everything without a browser.

use evocation_core::{AppSpec, Fault, NodeId, Outcome, TimedFault};
use serde_json::{Value, json};
use wasm_bindgen::prelude::wasm_bindgen;

#[cfg(test)]
mod tests;

/// Every app the playground knows about (the same list as the CLI).
fn apps() -> Vec<AppSpec> {
    vec![lock_service::app(), raft_kv::app()]
}

/// One scenario of the gallery: a file in the repository, built into the
/// wasm, with the app and variant it is meant for.
struct GalleryFile {
    app: &'static str,
    variant: &'static str,
    /// Path from the repository root, as `evocation replay --file` takes it.
    path: &'static str,
    json: &'static str,
}

/// The gallery manifest: every scenario the page offers, in this order. The
/// deploy publishes only `web/static`, so the files are compiled in rather
/// than fetched. Each file's `comment` array is its title, its expected
/// outcome and its story (see the scenarios READMEs).
macro_rules! gallery_file {
    ($app:literal, $variant:literal, $path:literal) => {
        GalleryFile {
            app: $app,
            variant: $variant,
            path: $path,
            json: include_str!(concat!("../../", $path)),
        }
    };
}

const GALLERY: [GalleryFile; 8] = [
    gallery_file!(
        "raft-kv",
        "figure-8",
        "apps/raft-kv/scenarios/figure-8.json"
    ),
    gallery_file!(
        "lock-service",
        "buggy",
        "apps/lock-service/scenarios/stale-write.json"
    ),
    gallery_file!(
        "lock-service",
        "buggy",
        "apps/lock-service/scenarios/slow-node.json"
    ),
    gallery_file!(
        "raft-kv",
        "stale-reads",
        "apps/raft-kv/scenarios/stale-reads.json"
    ),
    gallery_file!("raft-kv", "amnesia", "apps/raft-kv/scenarios/amnesia.json"),
    gallery_file!(
        "raft-kv",
        "lying-fsync",
        "apps/raft-kv/scenarios/lying-fsync.json"
    ),
    gallery_file!(
        "raft-kv",
        "rollback",
        "apps/raft-kv/scenarios/rollback.json"
    ),
    gallery_file!(
        "raft-kv",
        "lease-reads",
        "apps/raft-kv/scenarios/lease-reads.json"
    ),
];

/// The most seeds one `hunt` call may check. The page hunts in chunks, so a
/// call stays short and the page can show progress between chunks.
const MAX_HUNT_COUNT: u32 = 10_000;

/// Largest integer a JavaScript number holds exactly (`Number.MAX_SAFE_INTEGER`).
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

// ----- the exports -----

/// `[{name, description, variants}]`, default variant first.
#[wasm_bindgen]
pub fn list_apps() -> String {
    reply(Ok(apps()
        .iter()
        .map(|app| {
            json!({
                "name": app.name,
                "description": app.description,
                "variants": app.variants,
            })
        })
        .collect()))
}

/// The scenario gallery: `[{app, variant, name, title, path, comment,
/// scenario}]`. `name` is the file name without `.json`, `title` the first
/// comment line, `comment` all of them, and `scenario` the file's text, to be
/// passed to [`run`] as is.
#[wasm_bindgen]
pub fn list_scenarios() -> String {
    reply(gallery())
}

/// Check seeds `start..start + count` in order and report the lowest failing
/// one: `{found: {seed, outcome, scenario} | null, next}`. `next` is where the
/// following chunk starts (`null` after `u64::MAX`). A failure is a violation
/// or the event limit, as in the CLI.
#[wasm_bindgen]
pub fn hunt(app: &str, variant: &str, start: &str, count: u32, swarm: bool) -> String {
    reply(hunt_seeds(app, variant, start, count, swarm))
}

/// Run a seed or a scenario: `{scenario, summary, outcome, trace_hash, entries}`.
#[wasm_bindgen]
pub fn run(app: &str, variant: &str, source: &str, swarm: bool) -> String {
    reply(run_source(app, variant, source, swarm))
}

/// Shrink a failing seed or scenario:
/// `{scenario, before, after, outcome_before, outcome_after}`, where `before`
/// and `after` summarise the input and the shrunk scenario.
#[wasm_bindgen]
pub fn shrink(app: &str, variant: &str, source: &str, swarm: bool) -> String {
    reply(shrink_source(app, variant, source, swarm))
}

/// Replace a scenario's fault list (R7.8): `{scenario, summary}`.
///
/// `scenario` is a scenario as `run` returned it; `faults` is a JSON array
/// of `{at, fault}`, as the page's fault editor writes it. Each fault must
/// be one the simulator understands (see [`check_fault`]); the first bad
/// one is the error, and nothing changes. The new list is sorted by time
/// (stable, as the generators do). Everything else in the scenario stays
/// exactly as it was, except its `comment`: a gallery file's story is no
/// longer true once its faults change.
#[wasm_bindgen]
pub fn edit_faults(scenario: &str, faults: &str) -> String {
    reply(edit_scenario_faults(scenario, faults))
}

/// Wrap a result in the `{"ok"}` / `{"error"}` envelope.
fn reply(result: Result<Value, String>) -> String {
    match result {
        Ok(value) => json!({ "ok": js_safe(value) }),
        Err(message) => json!({ "error": message }),
    }
    .to_string()
}

// ----- the work -----

fn gallery() -> Result<Value, String> {
    GALLERY
        .iter()
        .map(|file| {
            let value: Value = serde_json::from_str(file.json)
                .map_err(|e| format!("{}: bad scenario: {e}", file.path))?;
            let comment = value["comment"]
                .as_array()
                .filter(|lines| lines.iter().all(Value::is_string) && !lines.is_empty())
                .ok_or_else(|| format!("{}: no comment lines", file.path))?;
            let name = file
                .path
                .rsplit('/')
                .next()
                .and_then(|f| f.strip_suffix(".json"))
                .ok_or_else(|| format!("{}: not a .json path", file.path))?;
            Ok(json!({
                "app": file.app,
                "variant": file.variant,
                "name": name,
                "title": comment[0],
                "path": file.path,
                "comment": comment,
                "scenario": file.json,
            }))
        })
        .collect()
}

fn hunt_seeds(
    app: &str,
    variant: &str,
    start: &str,
    count: u32,
    swarm: bool,
) -> Result<Value, String> {
    let (app, variant) = resolve(app, variant)?;
    let start = parse_seed(start)?;
    if !(1..=MAX_HUNT_COUNT).contains(&count) {
        return Err(format!("count must be 1 to {MAX_HUNT_COUNT}, got {count}"));
    }
    // Inclusive, so the chunk may end at `u64::MAX` itself.
    let last = start
        .checked_add(u64::from(count) - 1)
        .ok_or("start + count is beyond the largest seed")?;
    // `null` once the last seed of all has been checked.
    let next = last.checked_add(1).map(|n| n.to_string());
    // In order, so the first failure is the lowest. `check` skips the trace.
    for seed in start..=last {
        let seed_error = |e: String| format!("seed {seed}: {e}");
        let scenario = generate(&app, variant, seed, swarm).map_err(seed_error)?;
        let outcome = (app.check)(variant, &scenario).map_err(seed_error)?;
        if outcome != Outcome::Completed {
            return Ok(json!({
                "found": {
                    "seed": seed.to_string(),
                    "outcome": outcome_json(&outcome),
                    "scenario": scenario,
                },
                "next": next,
            }));
        }
    }
    Ok(json!({ "found": null, "next": next }))
}

fn run_source(app: &str, variant: &str, source: &str, swarm: bool) -> Result<Value, String> {
    let (app, variant) = resolve(app, variant)?;
    let scenario = scenario_for(&app, variant, source, swarm)?;
    let report = (app.run)(variant, &scenario)?;
    let entries = serde_json::to_value(&report.trace.entries).map_err(|e| e.to_string())?;
    Ok(json!({
        "summary": summary(&scenario)?,
        "scenario": scenario,
        "outcome": outcome_json(&report.outcome),
        "trace_hash": hex(report.trace_hash),
        "entries": entries,
    }))
}

fn shrink_source(app: &str, variant: &str, source: &str, swarm: bool) -> Result<Value, String> {
    let (app, variant) = resolve(app, variant)?;
    let scenario = scenario_for(&app, variant, source, swarm)?;
    let before = (app.check)(variant, &scenario)?;
    let small = (app.shrink)(variant, &scenario)?;
    let after = (app.check)(variant, &small)?;
    Ok(json!({
        "before": summary(&scenario)?,
        "after": summary(&small)?,
        "outcome_before": outcome_json(&before),
        "outcome_after": outcome_json(&after),
        "scenario": small,
    }))
}

fn edit_scenario_faults(scenario: &str, faults: &str) -> Result<Value, String> {
    let mut value: Value =
        serde_json::from_str(scenario).map_err(|e| format!("bad scenario: {e}"))?;
    let object = value
        .as_object_mut()
        .ok_or("bad scenario: not a JSON object")?;
    let nodes = object
        .get("nodes")
        .and_then(Value::as_u64)
        .ok_or("bad scenario: no nodes")?;

    let list: Vec<Value> =
        serde_json::from_str(faults).map_err(|e| format!("the faults are not a JSON list: {e}"))?;
    let mut edited = Vec::with_capacity(list.len());
    for (i, item) in list.iter().enumerate() {
        let fault_error = |e: String| format!("fault {}: {e}", i + 1);
        let timed: TimedFault =
            serde_json::from_value(item.clone()).map_err(|e| fault_error(e.to_string()))?;
        // serde ignores fields it does not know: a misspelt field must not
        // silently fall back to nothing.
        if serde_json::to_value(&timed).map_err(|e| e.to_string())? != *item {
            return Err(fault_error(
                "has a field this fault kind does not have".into(),
            ));
        }
        check_fault(&timed, nodes).map_err(fault_error)?;
        edited.push(timed);
    }
    edited.sort_by_key(|f| f.at);

    object.remove("comment");
    object.insert(
        "faults".into(),
        serde_json::to_value(&edited).map_err(|e| e.to_string())?,
    );
    let text = value.to_string();
    Ok(json!({ "summary": summary(&text)?, "scenario": text }))
}

/// The fastest clock an edit may set: 10 times normal speed (1_000_000 ppm).
/// The generators stay within 0.8 to 1.2 times, the gallery within 0.25 to 1.2.
const MAX_RATE_PPM: u32 = 10_000_000;

/// What an edited fault must satisfy. The simulator would quietly ignore
/// most of these mistakes (a missing node, a factor of 0), and an edit that
/// does nothing looks like a bug in the page, so they are errors here.
/// Every fault the generators and the gallery produce passes (a test checks).
///
/// A fault after the deadline is allowed: it never happens, and variants
/// generate some (a rollback 1 to 5 s after its snapshot).
fn check_fault(timed: &TimedFault, nodes: u64) -> Result<(), String> {
    let node = |n: &NodeId| {
        if u64::from(n.0) < nodes {
            Ok(())
        } else {
            Err(format!(
                "node {} does not exist (the cluster has {nodes} nodes, 0 to {})",
                n.0,
                nodes.saturating_sub(1)
            ))
        }
    };
    match &timed.fault {
        Fault::Crash { node: n, .. }
        | Fault::Amnesia { node: n, .. }
        | Fault::LyingDisk { node: n, .. }
        | Fault::DiskSnapshot { node: n }
        | Fault::Rollback { node: n, .. }
        | Fault::Pause { node: n, .. } => node(n),
        Fault::SlowNode {
            node: n, factor, ..
        } => {
            node(n)?;
            if *factor == 0 {
                return Err("a slow node's factor must be at least 1".into());
            }
            Ok(())
        }
        Fault::Partition { group, .. } => {
            if group.is_empty() {
                return Err("a partition needs at least one node in its group".into());
            }
            group.iter().try_for_each(node)
        }
        Fault::CutLink { from, to, .. } => {
            node(from)?;
            node(to)?;
            if from == to {
                return Err("a cut link needs two different nodes".into());
            }
            Ok(())
        }
        Fault::ClockSkew {
            node: n, rate_ppm, ..
        } => {
            node(n)?;
            // 1_000_000 is normal speed. A clock far faster fires its
            // timers so often that a run hits the event limit with a huge
            // trace (rate 4294967295: 246k entries, a 31 MB reply, about
            // 1.5 GB of memory), enough to kill a phone's tab.
            if !(1..=MAX_RATE_PPM).contains(rate_ppm) {
                return Err(format!(
                    "a clock's rate must be from 1 to {MAX_RATE_PPM} ppm, at most 10 times normal speed"
                ));
            }
            Ok(())
        }
        Fault::SetNet { config, .. } => {
            if config.delay_min > config.delay_max {
                return Err("the network's delay_min is above its delay_max".into());
            }
            if config.drop_ppm > 1_000_000 || config.dup_ppm > 1_000_000 {
                return Err("drop_ppm and dup_ppm are at most 1000000 (100%)".into());
            }
            Ok(())
        }
    }
}

// ----- helpers -----

/// Find the app and check the variant (same messages as the CLI).
fn resolve<'v>(name: &str, variant: &'v str) -> Result<(AppSpec, &'v str), String> {
    let all = apps();
    let names: Vec<&str> = all.iter().map(|a| a.name).collect();
    let names = names.join(", ");
    let app = all
        .into_iter()
        .find(|a| a.name == name)
        .ok_or_else(|| format!("unknown app '{name}' (expected one of: {names})"))?;
    if !app.variants.contains(&variant) {
        return Err(format!(
            "unknown variant '{variant}' for {} (expected one of: {})",
            app.name,
            app.variants.join(", ")
        ));
    }
    Ok((app, variant))
}

/// A seed is decimal digits only (no sign, no spaces), at most `u64::MAX`.
fn parse_seed(text: &str) -> Result<u64, String> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("a seed is decimal digits, got '{text}'"));
    }
    text.parse()
        .map_err(|_| format!("seed '{text}' is larger than {}", u64::MAX))
}

/// `source` is a seed (digits) or a scenario (a JSON object, used as is).
/// `swarm` builds a seed's swarm-mode scenario; with a scenario it is an
/// error, as `--swarm` with `--file` is in the CLI.
fn scenario_for(app: &AppSpec, variant: &str, source: &str, swarm: bool) -> Result<String, String> {
    if source.trim_start().starts_with('{') {
        if swarm {
            return Err("swarm needs a seed: a scenario already holds its faults".into());
        }
        Ok(source.to_string())
    } else {
        generate(app, variant, parse_seed(source.trim())?, swarm)
    }
}

/// A seed's scenario, in normal or swarm mode (as the CLI's `generate`).
fn generate(app: &AppSpec, variant: &str, seed: u64, swarm: bool) -> Result<String, String> {
    if swarm {
        (app.generate_swarm)(variant, seed)
    } else {
        (app.generate)(variant, seed)
    }
}

/// What the page shows of a scenario. The wrapper does not know each app's
/// request type, so it reads the common fields from the JSON (like the CLI).
fn summary(scenario_json: &str) -> Result<Value, String> {
    let value: Value =
        serde_json::from_str(scenario_json).map_err(|e| format!("bad scenario: {e}"))?;
    let seed = value["seed"].as_u64().ok_or("bad scenario: no seed")?;
    Ok(json!({
        "seed": seed.to_string(),
        "nodes": value["nodes"],
        "deadline": value["deadline"],
        "faults": value["faults"],
        "ops": value["ops"].as_array().map_or(0, Vec::len),
    }))
}

/// An outcome as `{kind, ...}`, which reads better in JavaScript than serde's
/// default enum shape.
fn outcome_json(outcome: &Outcome) -> Value {
    match outcome {
        Outcome::Completed => json!({ "kind": "completed" }),
        Outcome::EventLimit => json!({ "kind": "event_limit" }),
        Outcome::Violation {
            invariant,
            event_index,
            time,
            message,
        } => json!({
            "kind": "violation",
            "invariant": invariant,
            "event_index": event_index,
            "time": time.0,
            "message": message,
        }),
    }
}

/// A trace hash as the CLI prints it.
fn hex(hash: u64) -> String {
    format!("{hash:016x}")
}

/// Turn every integer that a JavaScript number would round into a string.
/// Strings (such as a scenario) are left alone.
fn js_safe(value: Value) -> Value {
    match value {
        Value::Number(n) => {
            let fits = n.as_u64().is_none_or(|u| u <= MAX_SAFE_INTEGER)
                && n.as_i64()
                    .is_none_or(|i| i.unsigned_abs() <= MAX_SAFE_INTEGER);
            if fits {
                Value::Number(n)
            } else {
                Value::String(n.to_string())
            }
        }
        Value::Array(items) => Value::Array(items.into_iter().map(js_safe).collect()),
        Value::Object(map) => {
            Value::Object(map.into_iter().map(|(k, v)| (k, js_safe(v))).collect())
        }
        other => other,
    }
}
