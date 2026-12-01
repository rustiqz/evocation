//! `evocation mcp` end to end (design section 33): spawn the binary, speak
//! JSON-RPC over its stdin and stdout, and check the answers against the CLI.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_evocation");

/// One running server.
struct Server {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Server {
    fn start() -> Server {
        let mut child = Command::new(BIN)
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("the binary starts");
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Server {
            child,
            stdin,
            stdout,
            next_id: 1,
        }
    }

    /// A server that has done the initialize handshake.
    fn ready() -> Server {
        let mut server = Server::start();
        server.request("initialize", initialize_params("2025-06-18"));
        server.send_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        server
    }

    fn send_line(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
    }

    /// The next line the server writes, as JSON.
    fn read(&mut self) -> Value {
        let mut line = String::new();
        let n = self.stdout.read_line(&mut line).unwrap();
        assert!(n > 0, "the server closed stdout");
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("not JSON ({e}): {line}"))
    }

    /// Send a request and return the whole response, checking its id.
    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        self.send_line(&message.to_string());
        let reply = self.read();
        assert_eq!(reply["jsonrpc"], "2.0", "{reply}");
        assert_eq!(reply["id"], id, "{reply}");
        reply
    }

    /// The `result` of a `tools/call`.
    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        let reply = self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        );
        assert!(reply.get("error").is_none(), "{reply}");
        reply["result"].clone()
    }

    /// A tool's structured result; panics if the tool failed.
    fn ok(&mut self, tool: &str, arguments: Value) -> Value {
        let result = self.call(tool, arguments);
        assert_eq!(result["isError"], false, "{result}");
        // The text content is the same object, as JSON.
        let text = result["content"][0]["text"].as_str().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(text).unwrap(),
            result["structuredContent"]
        );
        result["structuredContent"].clone()
    }

    /// A tool's error message; panics if the tool succeeded.
    fn fails(&mut self, tool: &str, arguments: Value) -> String {
        let result = self.call(tool, arguments);
        assert_eq!(result["isError"], true, "{result}");
        result["content"][0]["text"].as_str().unwrap().to_string()
    }

    /// The server still answers.
    fn assert_alive(&mut self) {
        assert_eq!(self.request("ping", json!({}))["result"], json!({}));
    }

    /// Close stdin: the server must exit with 0 and have written nothing more.
    fn finish(mut self) {
        drop(self.stdin.take());
        let mut rest = String::new();
        std::io::Read::read_to_string(&mut self.stdout, &mut rest).unwrap();
        assert_eq!(rest, "", "unanswered output after EOF");
        assert!(self.child.wait().unwrap().success());
    }
}

fn initialize_params(version: &str) -> Value {
    json!({
        "protocolVersion": version,
        "capabilities": {},
        "clientInfo": { "name": "test", "version": "0" },
    })
}

/// The CLI's stdout and stderr for `args`.
fn cli(args: &[&str]) -> (String, String) {
    let out = Command::new(BIN).args(args).output().unwrap();
    (
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn line_after<'a>(text: &'a str, prefix: &str) -> &'a str {
    text.lines()
        .find_map(|l| l.strip_prefix(prefix))
        .unwrap_or_else(|| panic!("no line starting with {prefix:?} in:\n{text}"))
        .trim()
}

#[test]
fn initialize_handshake() {
    for (asked, answered) in [
        ("2025-06-18", "2025-06-18"),
        ("2025-03-26", "2025-03-26"),
        ("2024-11-05", "2024-11-05"),
        ("1999-01-01", "2025-06-18"),
    ] {
        let mut server = Server::start();
        let reply = server.request("initialize", initialize_params(asked));
        let result = &reply["result"];
        assert_eq!(result["protocolVersion"], answered);
        assert_eq!(result["serverInfo"]["name"], "evocation");
        assert_eq!(result["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(result["capabilities"], json!({ "tools": {} }));
        // A notification gets no answer: the next line is the ping's.
        server.send_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        server.assert_alive();
        server.finish();
    }
}

#[test]
fn tools_list_names_all_six_tools_with_input_schemas() {
    let mut server = Server::ready();
    let tools = server.request("tools/list", json!({}))["result"]["tools"].clone();
    let mut names: Vec<&str> = tools
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "hunt",
            "list_apps",
            "replay",
            "run",
            "shrink",
            "trace_window"
        ]
    );
    for tool in tools.as_array().unwrap() {
        let schema = &tool["inputSchema"];
        assert_eq!(schema["type"], "object", "{tool}");
        assert!(schema["properties"].is_object(), "{tool}");
        assert!(
            tool["description"].as_str().is_some_and(|d| !d.is_empty()),
            "{tool}"
        );
        assert_eq!(tool["annotations"]["readOnlyHint"], true, "{tool}");
    }
    let apps = server.ok("list_apps", json!({}));
    assert_eq!(apps["apps"][0]["name"], "lock-service");
    assert_eq!(apps["apps"][0]["default_variant"], "buggy");
    server.finish();
}

#[test]
fn run_gives_the_same_hash_and_violation_as_the_cli() {
    let (stdout, _) = cli(&[
        "run",
        "--app",
        "lock-service",
        "--variant",
        "buggy",
        "--seed",
        "11",
    ]);
    let mut server = Server::ready();
    let run = server.ok("run", json!({ "app": "lock-service", "seed": 11 }));
    assert_eq!(run["variant"], "buggy"); // the default variant
    let outcome = &run["outcome"];
    assert_eq!(outcome["kind"], "violation");
    assert_eq!(outcome["invariant"], "no-stale-write");
    assert_eq!(outcome["event_index"], 1562);
    assert_eq!(outcome["time_us"], 4_729_088);
    assert_eq!(outcome["text"], line_after(&stdout, "outcome:"));
    let trace = format!(
        "{} entries, hash {}",
        run["entries"],
        run["trace_hash"].as_str().unwrap()
    );
    assert_eq!(trace, line_after(&stdout, "trace:"));
    assert_eq!(
        run["commands"],
        json!([
            "evocation run --app lock-service --variant buggy --seed 11",
            "evocation shrink --app lock-service --variant buggy --seed 11 --out min.json",
            "evocation tui --app lock-service --variant buggy --seed 11",
        ])
    );
    // A seed as a decimal string is the same seed.
    let again = server.ok("run", json!({ "app": "lock-service", "seed": "11" }));
    assert_eq!(again["trace_hash"], run["trace_hash"]);

    // `replay` of a gallery file matches `evocation replay --file`.
    let file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../apps/lock-service/scenarios/stale-write.json"
    );
    let (stdout, _) = cli(&["replay", "--app", "lock-service", "--file", file]);
    let replay = server.ok("replay", json!({ "app": "lock-service", "file": file }));
    assert_eq!(replay["outcome"]["text"], line_after(&stdout, "outcome:"));
    assert!(line_after(&stdout, "trace:").ends_with(replay["trace_hash"].as_str().unwrap()));
    assert!(
        replay["commands"][0]
            .as_str()
            .unwrap()
            .starts_with("evocation replay ")
    );
    server.finish();
}

#[test]
fn hunt_gives_the_same_lowest_seed_as_the_cli() {
    let (stdout, _) = cli(&["hunt", "--app", "lock-service", "--seeds", "0..200"]);
    let mut server = Server::ready();
    let hunt = server.ok("hunt", json!({ "app": "lock-service", "seeds": "0..200" }));
    assert_eq!(
        hunt["failing_seed"].to_string(),
        line_after(&stdout, "lowest failing seed:")
    );
    assert_eq!(hunt["outcome"]["text"], line_after(&stdout, "outcome:"));
    assert_eq!(hunt["searched"], "0..200");
    // The commands include the hints `hunt` prints, word for word.
    let commands: Vec<&str> = hunt["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap())
        .collect();
    assert!(
        commands.contains(&line_after(&stdout, "replay:")),
        "{commands:?}"
    );
    assert!(
        commands.contains(&line_after(&stdout, "shrink:")),
        "{commands:?}"
    );
    // One thread finds the same seed.
    let alone = server.ok(
        "hunt",
        json!({ "app": "lock-service", "seeds": "0..200", "jobs": 1 }),
    );
    assert_eq!(alone["failing_seed"], hunt["failing_seed"]);
    // A clean range reports null.
    let clean = server.ok(
        "hunt",
        json!({ "app": "lock-service", "variant": "fenced", "seeds": "0..20" }),
    );
    assert_eq!(clean["failing_seed"], Value::Null);
    assert_eq!(clean["outcome"], Value::Null);
    server.finish();
}

#[test]
fn shrink_output_passed_to_run_still_violates_the_same_invariant() {
    let (stdout, _) = cli(&["shrink", "--app", "lock-service", "--seed", "11"]);
    let mut server = Server::ready();
    let shrunk = server.ok("shrink", json!({ "app": "lock-service", "seed": 11 }));
    assert_eq!(shrunk["input"]["invariant"], "no-stale-write");
    assert_eq!(shrunk["shrunk"]["text"], line_after(&stdout, "shrunk:"));
    // The same counts as the CLI, and the same scenario.
    let faults = format!(
        "{} -> {}",
        shrunk["faults"]["before"], shrunk["faults"]["after"]
    );
    assert_eq!(faults, line_after(&stdout, "faults:"));
    let ops = format!("{} -> {}", shrunk["ops"]["before"], shrunk["ops"]["after"]);
    assert_eq!(ops, line_after(&stdout, "ops:"));
    let cli_scenario: Value = serde_json::from_str(line_after(&stdout, "scenario:")).unwrap();
    assert_eq!(shrunk["scenario"], cli_scenario);
    assert_eq!(shrunk["deadline_us"]["after"], cli_scenario["deadline"]);

    // Passed back as an object, and as a string, it still fails the same way.
    let scenario = shrunk["scenario"].clone();
    for given in [scenario.clone(), json!(scenario.to_string())] {
        let run = server.ok("run", json!({ "app": "lock-service", "scenario": given }));
        assert_eq!(run["outcome"]["kind"], "violation");
        assert_eq!(run["outcome"]["invariant"], "no-stale-write");
        assert_eq!(run["outcome"], shrunk["shrunk"]);
        assert!(
            run["commands"][0]
                .as_str()
                .unwrap()
                .ends_with("--file scenario.json")
        );
    }
    // Shrinking a scenario that passes is an error, as in the CLI.
    let (_, stderr) = cli(&[
        "shrink",
        "--app",
        "lock-service",
        "--variant",
        "fenced",
        "--seed",
        "11",
    ]);
    let message = server.fails(
        "shrink",
        json!({ "app": "lock-service", "variant": "fenced", "seed": 11 }),
    );
    assert_eq!(format!("error: {message}"), stderr.trim());
    server.finish();
}

#[test]
fn trace_window_ends_at_the_violation_and_respects_the_radius() {
    let mut server = Server::ready();
    let window = server.ok(
        "trace_window",
        json!({ "app": "lock-service", "seed": 11, "radius": 5 }),
    );
    assert_eq!(window["total_entries"], 1563);
    assert_eq!(window["to"], 1562);
    assert_eq!(window["from"], 1557);
    let entries = window["entries"].as_array().unwrap();
    let indices: Vec<u64> = entries
        .iter()
        .map(|e| e["index"].as_u64().unwrap())
        .collect();
    assert_eq!(indices, (1557..=1562).collect::<Vec<_>>());
    assert_eq!(entries.last().unwrap()["event"]["type"], "Violation");
    // Entries have the trace's JSON lines shape, plus their index.
    assert!(entries[0]["time"].is_u64() && entries[0]["event"]["type"].is_string());
    // States at the violation: n1 is the resource that took token 8 after 11.
    let states = window["states"].as_array().unwrap();
    assert_eq!(states.len(), 5);
    assert_eq!(states[1]["state"]["role"], "resource");
    assert_eq!(states[1]["state"]["last"], 8);
    assert_eq!(states[1]["state"]["highest"], 11);

    // Default radius 20; a window near the start is cut at entry 0.
    let window = server.ok("trace_window", json!({ "app": "lock-service", "seed": 11 }));
    assert_eq!(window["entries"].as_array().unwrap().len(), 21);
    let start = server.ok(
        "trace_window",
        json!({ "app": "lock-service", "seed": 11, "around": 2, "radius": 3 }),
    );
    assert_eq!(
        (start["from"].as_u64(), start["to"].as_u64()),
        (Some(0), Some(5))
    );

    // A crashed node has no state (section 14): n2 crashes at 1.953148 s.
    let crash = server.ok(
        "trace_window",
        json!({ "app": "lock-service", "seed": 11, "around": 700, "radius": 0 }),
    );
    assert_eq!(crash["states"][2]["status"], "crashed");
    assert_eq!(crash["states"][2]["state"], Value::Null);

    // Limits.
    let too_wide = server.fails(
        "trace_window",
        json!({ "app": "lock-service", "seed": 11, "radius": 101 }),
    );
    assert!(too_wide.contains("radius 101"), "{too_wide}");
    let too_far = server.fails(
        "trace_window",
        json!({ "app": "lock-service", "seed": 11, "around": 1563 }),
    );
    assert!(too_far.contains("past the last entry (1562)"), "{too_far}");
    server.finish();
}

#[test]
fn errors_are_reported_and_the_server_keeps_answering() {
    let mut server = Server::ready();

    server.send_line("{not json");
    let reply = server.read();
    assert_eq!(reply["error"]["code"], -32700, "{reply}");
    assert_eq!(reply["id"], Value::Null);
    server.assert_alive();

    let reply = server.request("no/such/method", json!({}));
    assert_eq!(reply["error"]["code"], -32601, "{reply}");
    server.assert_alive();

    let reply = server.request(
        "tools/call",
        json!({ "name": "no_such_tool", "arguments": {} }),
    );
    assert_eq!(reply["error"]["code"], -32602, "{reply}");
    server.assert_alive();

    // A tool error carries the CLI's message.
    let (_, stderr) = cli(&["run", "--app", "nope", "--seed", "1"]);
    let message = server.fails("run", json!({ "app": "nope", "seed": 1 }));
    assert_eq!(format!("error: {message}"), stderr.trim());
    server.assert_alive();

    let message = server.fails(
        "hunt",
        json!({ "app": "lock-service", "seeds": "0..100001" }),
    );
    assert!(message.contains("at most 100000"), "{message}");
    assert!(
        server.ok("hunt", json!({ "app": "lock-service", "seeds": "0..1" }))["failing_seed"]
            .is_null()
    );
    server.assert_alive();

    // Bad arguments are tool errors too.
    for (tool, arguments, expected) in [
        (
            "run",
            json!({ "app": "lock-service" }),
            "exactly one of seed",
        ),
        (
            "run",
            json!({ "app": "lock-service", "seed": 1, "file": "x.json" }),
            "exactly one of seed",
        ),
        (
            "run",
            json!({ "app": "lock-service", "seed": -1 }),
            "whole number",
        ),
        (
            "run",
            json!({ "app": "lock-service", "seed": 1, "sed": 2 }),
            "unknown argument 'sed'",
        ),
        ("run", json!({ "seed": 1 }), "'app'"),
        (
            "replay",
            json!({ "app": "lock-service", "seed": 1 }),
            "unknown argument 'seed'",
        ),
        (
            "list_apps",
            json!({ "app": "lock-service" }),
            "unknown argument 'app': list_apps takes no arguments",
        ),
        (
            "shrink",
            json!({ "app": "lock-service", "file": "a.json", "swarm": true }),
            "swarm needs a seed",
        ),
        (
            "hunt",
            json!({ "app": "lock-service", "jobs": 257 }),
            "jobs must be 1 to 256",
        ),
        (
            "hunt",
            json!({ "app": "lock-service", "seeds": "5..5" }),
            "empty",
        ),
        (
            "run",
            json!({ "app": "lock-service", "scenario": "{}" }),
            "",
        ),
        (
            "replay",
            json!({ "app": "lock-service", "file": "/no/such/file.json" }),
            "cannot read",
        ),
    ] {
        let message = server.fails(tool, arguments.clone());
        assert!(message.contains(expected), "{tool} {arguments}: {message}");
    }
    server.assert_alive();
    server.finish();
}

#[test]
fn the_same_call_twice_gives_identical_results() {
    let mut server = Server::ready();
    for (tool, arguments) in [
        ("run", json!({ "app": "raft-kv", "seed": 3, "swarm": true })),
        ("hunt", json!({ "app": "lock-service", "seeds": "0..100" })),
        ("shrink", json!({ "app": "lock-service", "seed": 11 })),
        (
            "trace_window",
            json!({ "app": "raft-kv", "variant": "stale-reads", "seed": 53 }),
        ),
    ] {
        let first = server.call(tool, arguments.clone());
        let second = server.call(tool, arguments);
        assert_eq!(first, second, "{tool}");
        // Byte for byte, not just equal values.
        assert_eq!(first.to_string(), second.to_string(), "{tool}");
    }
    server.finish();
}
