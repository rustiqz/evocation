//! `evocation mcp`: the CLI's commands for AI agents, over the Model Context
//! Protocol (design section 33, R21).
//!
//! MCP is JSON-RPC 2.0. Here it runs over stdio: the agent writes one request
//! per line to our stdin, and we answer each one, in order, with one line on
//! stdout. Stdout carries nothing else; the one log line goes to stderr. The
//! end of stdin ends the server.
//!
//! The tools call the same functions as the subcommands (`resolve`,
//! `generate`, `hunt_app`, `shrink_scenario`, `AppSpec::run`), so a tool and
//! its command give the same outcome, trace hash, lowest seed and shrink. The
//! server keeps nothing between calls: a trace is recomputed from its
//! scenario each time, which determinism makes cheap and exact.

use crate::{
    Exit, Size, Target, apps, describe, generate, hunt_app, hunt_hints, parse_seeds, read, resolve,
    shrink_scenario, thread_pool,
};
use evocation_core::{AppSpec, Event, Outcome};
use serde_json::{Map, Value, json};
use std::io::{self, BufRead, Write};
use std::path::Path;

/// The protocol versions we speak, newest first. A client asking for another
/// one is answered with the newest; it may then disconnect.
const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

/// JSON-RPC error codes.
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// Limits per call, so one call cannot run for hours or flood the agent.
const MAX_HUNT_SEEDS: u64 = 100_000;
const DEFAULT_SEEDS: &str = "0..1000";
const MAX_RADIUS: u64 = 100;
const DEFAULT_RADIUS: u64 = 20;
const MAX_JOBS: u64 = crate::MAX_JOBS as u64;

/// Answer requests from `input` on `output` until `input` ends.
pub fn serve(input: impl BufRead, mut output: impl Write) -> Result<Exit, String> {
    // Stderr is for logs; if it fails there is nothing to do about it.
    let _ = writeln!(io::stderr(), "evocation mcp: serving MCP on stdio");
    for line in input.split(b'\n') {
        let line = line.map_err(|e| format!("cannot read stdin: {e}"))?;
        let reply = match std::str::from_utf8(&line) {
            Ok(text) if text.trim().is_empty() => None,
            Ok(text) => handle(text),
            Err(_) => Some(error_reply(
                Value::Null,
                PARSE_ERROR,
                "the line is not UTF-8",
            )),
        };
        let Some(reply) = reply else { continue };
        match send(&mut output, &reply) {
            Ok(()) => {}
            // The agent went away: that ends the session, it is not an error.
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => return Ok(Exit::Clean),
            Err(e) => return Err(format!("cannot write to stdout: {e}")),
        }
    }
    Ok(Exit::Clean)
}

fn send(output: &mut impl Write, reply: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *output, reply)?; // escapes newlines: one line
    output.write_all(b"\n")?;
    output.flush()
}

// ----- JSON-RPC -----

/// The reply to one line, or `None` for a notification (or a response, which
/// we never asked for): those are never answered.
fn handle(line: &str) -> Option<Value> {
    let message: Value = match serde_json::from_str(line) {
        Ok(m) => m,
        Err(e) => {
            return Some(error_reply(
                Value::Null,
                PARSE_ERROR,
                &format!("parse error: {e}"),
            ));
        }
    };
    let Some(message) = message.as_object() else {
        let text = "expected one JSON-RPC message object (batches are not supported)";
        return Some(error_reply(Value::Null, INVALID_REQUEST, text));
    };
    let method = message.get("method");
    let Some(id) = message.get("id") else {
        // A notification (`notifications/initialized` and the like): nothing
        // to do and nothing to say.
        if method.is_some() {
            return None;
        }
        return Some(error_reply(
            Value::Null,
            INVALID_REQUEST,
            "a message needs a method",
        ));
    };
    if method.is_none() && (message.contains_key("result") || message.contains_key("error")) {
        return None; // a response; this server sends no requests
    }
    if !(id.is_string() || id.is_number()) {
        let text = "the id must be a string or a number";
        return Some(error_reply(Value::Null, INVALID_REQUEST, text));
    }
    if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Some(error_reply(
            id.clone(),
            INVALID_REQUEST,
            "jsonrpc must be \"2.0\"",
        ));
    }
    let Some(method) = method.and_then(Value::as_str) else {
        return Some(error_reply(
            id.clone(),
            INVALID_REQUEST,
            "the method must be a string",
        ));
    };
    let params = message.get("params").unwrap_or(&Value::Null);
    Some(match dispatch(method, params) {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err((code, text)) => error_reply(id.clone(), code, &text),
    })
}

fn error_reply(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn dispatch(method: &str, params: &Value) -> Result<Value, (i64, String)> {
    match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str);
            let version = asked
                .filter(|v| PROTOCOL_VERSIONS.contains(v))
                .unwrap_or(PROTOCOL_VERSIONS[0]);
            Ok(json!({
                "protocolVersion": version,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "evocation", "version": env!("CARGO_PKG_VERSION") },
                "instructions": INSTRUCTIONS,
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools() })),
        "tools/call" => {
            let bad = |text: &str| (INVALID_PARAMS, text.to_string());
            let params = params
                .as_object()
                .ok_or_else(|| bad("tools/call needs params {name, arguments}"))?;
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| bad("tools/call needs a tool name"))?;
            let empty = Map::new();
            let args = match params.get("arguments") {
                None | Some(Value::Null) => &empty,
                Some(Value::Object(args)) => args,
                Some(_) => return Err(bad("the arguments must be an object")),
            };
            if !TOOLS.contains(&name) {
                let text = format!(
                    "unknown tool '{name}' (expected one of: {})",
                    TOOLS.join(", ")
                );
                return Err((INVALID_PARAMS, text));
            }
            // A tool that fails is still a successful call: the agent reads
            // the message and can fix its arguments.
            Ok(
                match call_tool(
                    name,
                    &Args {
                        tool: name,
                        map: args,
                    },
                ) {
                    Ok(result) => json!({
                        "content": [{ "type": "text", "text": result.to_string() }],
                        "structuredContent": result,
                        "isError": false,
                    }),
                    Err(message) => json!({
                        "content": [{ "type": "text", "text": message }],
                        "isError": true,
                    }),
                },
            )
        }
        _ => Err((METHOD_NOT_FOUND, format!("unknown method '{method}'"))),
    }
}

const INSTRUCTIONS: &str = "Evocation runs distributed algorithms in a deterministic simulator. \
Same scenario, same build: the same trace, byte for byte. Typical use: list_apps, then hunt \
for the lowest failing seed, shrink it to the faults that matter, and read the trace around \
the violation with trace_window. Every result includes the CLI commands that reproduce it.";

// ----- the tools -----

const TOOLS: [&str; 6] = [
    "list_apps",
    "run",
    "replay",
    "hunt",
    "shrink",
    "trace_window",
];

/// Each tool's name, description and input schema, for `tools/list`.
fn tools() -> Value {
    let app = json!({ "type": "string", "description": "App name, from list_apps." });
    let variant = json!({
        "type": "string",
        "description": "Variant of the app (default: its first, from list_apps)."
    });
    let seed = json!({
        "type": ["integer", "string"],
        "description": "Seed that generates the scenario (0 to 2^64-1; a decimal string keeps large seeds exact)."
    });
    let swarm = json!({
        "type": "boolean",
        "description": "Swarm mode: the seed also picks the fault kinds and count. Only with seed."
    });
    let scenario = json!({
        "type": ["object", "string"],
        "description": "A scenario as JSON, for example the one shrink returns. Commands call it scenario.json."
    });
    let file = json!({
        "type": "string",
        "description": "Path of a scenario file, relative to the server's working directory."
    });
    let schema = |properties: Value| {
        json!({
            "type": "object",
            "properties": properties,
            "required": if properties.get("app").is_some() { json!(["app"]) } else { json!([]) },
            "additionalProperties": false,
        })
    };
    // Every tool only reads: it runs simulations and may read a scenario file.
    let tool = |name: &str, description: &str, input: Value| {
        json!({
            "name": name,
            "description": description,
            "inputSchema": input,
            "annotations": { "readOnlyHint": true, "openWorldHint": false },
        })
    };
    let source = "Give exactly one of seed (with optional swarm), scenario or file.";
    json!([
        tool(
            "list_apps",
            "The apps, their descriptions and variants (the first is the default).",
            schema(json!({})),
        ),
        tool(
            "run",
            &format!(
                "Run one scenario: its outcome (violation, event limit or completed), trace size and hash, \
                      and the commands that reproduce it. {source}"
            ),
            schema(
                json!({ "app": app, "variant": variant, "seed": seed, "swarm": swarm,
                           "scenario": scenario, "file": file })
            ),
        ),
        tool(
            "replay",
            "Run a saved scenario, as `evocation replay`. Give exactly one of scenario or file.",
            schema(json!({ "app": app, "variant": variant, "scenario": scenario, "file": file })),
        ),
        tool(
            "hunt",
            "Check seeds in parallel and report the lowest failing one (violation or event limit) with \
             its outcome, or null. The answer does not depend on the number of jobs.",
            schema(json!({
                "app": app, "variant": variant, "swarm": swarm,
                "seeds": { "type": "string",
                           "description": "Seeds as START..END, END excluded; at most 100000 per call (default 0..1000)." },
                "jobs": { "type": "integer", "minimum": 1, "maximum": 256,
                          "description": "Worker threads (default: one per CPU)." },
            })),
        ),
        tool(
            "shrink",
            &format!(
                "Shrink a failing scenario to a small one that fails the same invariant. Returns both \
                      outcomes, faults and ops before and after, the deadlines, and the shrunk scenario \
                      as JSON, ready for run or trace_window. {source}"
            ),
            schema(
                json!({ "app": app, "variant": variant, "seed": seed, "swarm": swarm,
                           "scenario": scenario, "file": file })
            ),
        ),
        tool(
            "trace_window",
            &format!(
                "Read part of a run's trace: the entries within radius of an entry, and each node's \
                      last described state at the window's end (null while crashed). {source}"
            ),
            schema(json!({
                "app": app, "variant": variant, "seed": seed, "swarm": swarm,
                "scenario": scenario, "file": file,
                "around": { "type": ["integer", "string"],
                            "description": "An entry index, or \"violation\" (default; the last entry if there is none)." },
                "radius": { "type": "integer", "minimum": 0, "maximum": 100,
                            "description": "Entries on each side (default 20)." },
            })),
        ),
    ])
}

/// A tool's arguments, with typed getters whose errors name the argument.
struct Args<'a> {
    tool: &'a str,
    map: &'a Map<String, Value>,
}

impl Args<'_> {
    /// Refuse arguments the tool does not know: a typo should not be ignored.
    fn only(&self, allowed: &[&str]) -> Result<(), String> {
        match self.map.keys().find(|k| !allowed.contains(&k.as_str())) {
            None => Ok(()),
            Some(key) if allowed.is_empty() => Err(format!(
                "unknown argument '{key}': {} takes no arguments",
                self.tool
            )),
            Some(key) => Err(format!(
                "unknown argument '{key}' for {} (expected: {})",
                self.tool,
                allowed.join(", ")
            )),
        }
    }

    fn string(&self, key: &str) -> Result<Option<&str>, String> {
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s)),
            Some(_) => Err(format!("{key} must be a string")),
        }
    }

    fn flag(&self, key: &str) -> Result<bool, String> {
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => Err(format!("{key} must be true or false")),
        }
    }

    /// A whole number, given as a JSON number or a decimal string.
    fn number(&self, key: &str) -> Result<Option<u64>, String> {
        let bad = || format!("{key} must be a whole number from 0 to {}", u64::MAX);
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Number(n)) => n.as_u64().map(Some).ok_or_else(bad),
            Some(Value::String(s)) => s.parse().map(Some).map_err(|_| bad()),
            Some(_) => Err(bad()),
        }
    }

    /// The app and variant, checked as the CLI checks `--app` and `--variant`.
    fn target(&self) -> Result<(AppSpec, String), String> {
        let app = self
            .string("app")?
            .ok_or("missing the required argument 'app'")?;
        resolve(&Target {
            app: app.to_string(),
            variant: self.string("variant")?.map(str::to_string),
        })
    }
}

fn call_tool(name: &str, args: &Args) -> Result<Value, String> {
    const SOURCE: [&str; 6] = ["app", "variant", "seed", "swarm", "scenario", "file"];
    match name {
        "list_apps" => {
            args.only(&[])?;
            list_apps()
        }
        "run" => {
            args.only(&SOURCE)?;
            run(args, true)
        }
        "replay" => {
            args.only(&["app", "variant", "scenario", "file"])?;
            run(args, false)
        }
        "hunt" => {
            args.only(&["app", "variant", "seeds", "swarm", "jobs"])?;
            hunt(args)
        }
        "shrink" => {
            args.only(&SOURCE)?;
            shrink(args)
        }
        "trace_window" => {
            args.only(&[&SOURCE[..], &["around", "radius"]].concat())?;
            trace_window(args)
        }
        _ => Err(format!("unknown tool '{name}'")), // `dispatch` checks first
    }
}

fn list_apps() -> Result<Value, String> {
    let apps: Vec<Value> = apps()
        .iter()
        .map(|app| {
            json!({
                "name": app.name,
                "description": app.description,
                "variants": app.variants,
                "default_variant": app.variants.first(),
            })
        })
        .collect();
    Ok(json!({ "apps": apps, "commands": ["evocation list"] }))
}

/// `run` (`seeds` allowed) and `replay` (a scenario or file only).
fn run(args: &Args, seeds: bool) -> Result<Value, String> {
    let (app, variant) = args.target()?;
    let source = Source::from(args, seeds, &app, &variant)?;
    let report = (app.run)(&variant, &source.text)?;
    let mut result = json!({
        "app": app.name,
        "variant": variant,
        "outcome": outcome(&report.outcome),
        "entries": report.trace.entries.len(),
        "trace_hash": format!("{:016x}", report.trace_hash),
    });
    result["commands"] = json!(source.commands(&app, &variant, &report.outcome));
    Ok(result)
}

fn hunt(args: &Args) -> Result<Value, String> {
    let (app, variant) = args.target()?;
    let text = args.string("seeds")?.unwrap_or(DEFAULT_SEEDS);
    let seeds = parse_seeds(text)?;
    let count = seeds.end - seeds.start;
    if count > MAX_HUNT_SEEDS {
        return Err(format!(
            "seeds {text} is {count} seeds; at most {MAX_HUNT_SEEDS} per call (hunt the rest in further calls)"
        ));
    }
    let jobs = match args.number("jobs")? {
        None => None,
        Some(n @ 1..=MAX_JOBS) => Some(n as u16),
        Some(n) => return Err(format!("jobs must be 1 to {MAX_JOBS}, got {n}")),
    };
    let swarm = args.flag("swarm")?;
    let pool = thread_pool(jobs)?;
    let found = hunt_app(&pool, &app, &variant, seeds.clone(), swarm)?;

    let flag = if swarm { " --swarm" } else { "" };
    let mut commands = vec![format!(
        "evocation hunt --app {} --variant {variant} --seeds {}..{}{flag}",
        app.name, seeds.start, seeds.end
    )];
    if let Some((seed, outcome)) = &found {
        let hints = hunt_hints(&app, &variant, *seed, swarm, outcome);
        commands.push(hints.replay);
        commands.extend(hints.shrink);
    }
    Ok(json!({
        "app": app.name,
        "variant": variant,
        "swarm": swarm,
        "searched": format!("{}..{}", seeds.start, seeds.end),
        "jobs": pool.current_num_threads(),
        "failing_seed": found.as_ref().map(|(seed, _)| seed),
        "outcome": found.as_ref().map(|(_, o)| outcome(o)),
        "commands": commands,
    }))
}

fn shrink(args: &Args) -> Result<Value, String> {
    let (app, variant) = args.target()?;
    let source = Source::from(args, true, &app, &variant)?;
    let shrunk = shrink_scenario(&app, &variant, &source.text, |_| {})?;
    let scenario: Value = serde_json::from_str(&shrunk.small)
        .map_err(|e| format!("the shrunk scenario is not JSON: {e}"))?;
    let (big, little): (&Size, &Size) = (&shrunk.big, &shrunk.little);
    Ok(json!({
        "app": app.name,
        "variant": variant,
        "input": outcome(&shrunk.before),
        "shrunk": outcome(&shrunk.after),
        "faults": { "before": big.faults, "after": little.faults },
        "ops": { "before": big.ops, "after": little.ops },
        "deadline_us": { "before": big.deadline.0, "after": little.deadline.0 },
        "scenario": scenario,
        "commands": [
            source.shrink_command(&app, &variant),
            format!("evocation replay --app {} --variant {variant} --file min.json", app.name),
        ],
    }))
}

fn trace_window(args: &Args) -> Result<Value, String> {
    let (app, variant) = args.target()?;
    let source = Source::from(args, true, &app, &variant)?;
    let radius = match args.number("radius")? {
        None => DEFAULT_RADIUS,
        Some(r @ 0..=MAX_RADIUS) => r,
        Some(r) => return Err(format!("radius {r} is above the limit of {MAX_RADIUS}")),
    };
    let report = (app.run)(&variant, &source.text)?;
    let entries = &report.trace.entries;
    let last = entries.len().checked_sub(1).ok_or("the trace is empty")?;
    let around = match args.map.get("around") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s == "violation" => None,
        Some(_) => Some(
            args.number("around")
                .map_err(|_| "around must be an entry index or \"violation\"".to_string())?
                .unwrap_or(0),
        ),
    };
    let around = match around {
        // "violation": its entry, or the last one if the run did not fail.
        None => match &report.outcome {
            Outcome::Violation { event_index, .. } => *event_index,
            _ => last,
        },
        Some(i) => usize::try_from(i)
            .ok()
            .filter(|&i| i <= last)
            .ok_or_else(|| format!("around {i} is past the last entry ({last})"))?,
    };
    let radius = usize::try_from(radius).unwrap_or(usize::MAX);
    let from = around.saturating_sub(radius);
    let to = around.saturating_add(radius).min(last);

    let mut window = Vec::with_capacity(to - from + 1);
    for (index, entry) in entries.iter().enumerate().take(to + 1).skip(from) {
        let mut line =
            serde_json::to_value(entry).map_err(|e| format!("cannot encode entry {index}: {e}"))?;
        line["index"] = json!(index);
        window.push(line);
    }
    let mut result = json!({
        "app": app.name,
        "variant": variant,
        "outcome": outcome(&report.outcome),
        "trace_hash": format!("{:016x}", report.trace_hash),
        "total_entries": entries.len(),
        "from": from,
        "to": to,
        "entries": window,
        "states": states(&source.text, &entries[..=to]),
    });
    result["commands"] = json!(source.commands(&app, &variant, &report.outcome));
    Ok(result)
}

/// Each node's status and last described state after `entries` (section 14:
/// a crash forgets the state until the node's next `State` event).
fn states(scenario: &str, entries: &[evocation_core::Entry]) -> Value {
    let declared = serde_json::from_str::<Value>(scenario)
        .ok()
        .and_then(|s| s["nodes"].as_u64())
        .unwrap_or(0);
    let mut nodes: Vec<(&str, Value)> = (0..declared).map(|_| ("up", Value::Null)).collect();
    for entry in entries {
        let node = match &entry.event {
            Event::Start { node }
            | Event::Restart { node }
            | Event::Crash { node }
            | Event::Pause { node }
            | Event::Resume { node }
            | Event::State { node, .. } => node.0 as usize,
            _ => continue,
        };
        if node >= nodes.len() {
            nodes.resize(node + 1, ("up", Value::Null));
        }
        let slot = &mut nodes[node];
        match &entry.event {
            Event::Start { .. } | Event::Restart { .. } => *slot = ("up", Value::Null),
            Event::Crash { .. } => *slot = ("crashed", Value::Null),
            Event::Pause { .. } => slot.0 = "paused",
            Event::Resume { .. } => slot.0 = "up",
            Event::State { state, .. } => slot.1 = state.clone(),
            _ => {}
        }
    }
    let nodes: Vec<Value> = nodes
        .into_iter()
        .enumerate()
        .map(|(node, (status, state))| json!({ "node": node, "status": status, "state": state }))
        .collect();
    json!(nodes)
}

/// An outcome as JSON, with the line the CLI prints for it as `text`.
fn outcome(outcome: &Outcome) -> Value {
    let text = describe(outcome);
    match outcome {
        Outcome::Completed => json!({ "kind": "completed", "text": text }),
        Outcome::EventLimit => json!({ "kind": "event_limit", "text": text }),
        Outcome::Violation {
            invariant,
            event_index,
            time,
            message,
        } => json!({
            "kind": "violation",
            "invariant": invariant,
            "event_index": event_index,
            "time_us": time.0,
            "message": message,
            "text": text,
        }),
    }
}

// ----- scenario sources -----

/// Where a tool's scenario came from, for the commands that reproduce it.
enum Origin {
    Seed {
        seed: u64,
        swarm: bool,
    },
    /// A file path, or `scenario.json` for a scenario given inline.
    File(String),
}

/// A scenario's JSON and where it came from.
struct Source {
    text: String,
    origin: Origin,
}

impl Source {
    /// Exactly one of `seed` (if `seeds` allows it), `scenario` or `file`.
    fn from(args: &Args, seeds: bool, app: &AppSpec, variant: &str) -> Result<Source, String> {
        let seed = if seeds { args.number("seed")? } else { None };
        let swarm = args.flag("swarm")?;
        let scenario = args.map.get("scenario").filter(|v| !v.is_null());
        let file = args.string("file")?;
        let given = usize::from(seed.is_some())
            + usize::from(scenario.is_some())
            + usize::from(file.is_some());
        if given != 1 {
            return Err(if seeds {
                "give exactly one of seed, scenario or file".into()
            } else {
                "give exactly one of scenario or file".into()
            });
        }
        if swarm && seed.is_none() {
            return Err("swarm needs a seed: a scenario or file already holds its faults".into());
        }
        if let Some(seed) = seed {
            let text = generate(app, variant, seed, swarm)?;
            return Ok(Source {
                text,
                origin: Origin::Seed { seed, swarm },
            });
        }
        if let Some(path) = file {
            return Ok(Source {
                text: read(Path::new(path))?,
                origin: Origin::File(path.to_string()),
            });
        }
        let text = match scenario {
            Some(Value::String(s)) => s.clone(),
            Some(object @ Value::Object(_)) => object.to_string(),
            _ => return Err("scenario must be a JSON object or a string".into()),
        };
        Ok(Source {
            text,
            origin: Origin::File("scenario.json".into()),
        })
    }

    /// `--app A --variant V` plus the source's own arguments.
    fn args(&self, app: &AppSpec, variant: &str) -> String {
        let source = match &self.origin {
            Origin::Seed { seed, swarm } => {
                format!("--seed {seed}{}", if *swarm { " --swarm" } else { "" })
            }
            Origin::File(path) => format!("--file {}", shell_word(path)),
        };
        format!("--app {} --variant {variant} {source}", app.name)
    }

    /// The command that runs it (`run` or `replay`), `shrink` for a violation,
    /// and `tui` to step through it.
    fn commands(&self, app: &AppSpec, variant: &str, outcome: &Outcome) -> Vec<String> {
        let args = self.args(app, variant);
        let run = match self.origin {
            Origin::Seed { .. } => "run",
            Origin::File(_) => "replay",
        };
        let mut commands = vec![format!("evocation {run} {args}")];
        if matches!(outcome, Outcome::Violation { .. }) {
            commands.push(self.shrink_command(app, variant));
        }
        commands.push(format!("evocation tui {args}"));
        commands
    }

    fn shrink_command(&self, app: &AppSpec, variant: &str) -> String {
        format!(
            "evocation shrink {} --out min.json",
            self.args(app, variant)
        )
    }
}

/// A path as one shell word: as is if it is plain, else in single quotes.
fn shell_word(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./=:@%+,".contains(c);
    if !text.is_empty() && text.chars().all(plain) {
        text.to_string()
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}
