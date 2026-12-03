//! Browser playground wrapper (milestone M6).
//!
//! The page talks to Rust through five functions: [`list_apps`],
//! [`list_scenarios`], [`hunt`], [`run`] and [`shrink`]. Each returns one JSON string, either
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

use evocation_core::{AppSpec, Outcome};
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
