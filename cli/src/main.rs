//! Evocation command line: list apps, run or replay one scenario, hunt for a
//! failing seed across many threads, and shrink a failure. `evocation mcp`
//! offers the same commands to AI agents (see `mcp.rs`).
//!
//! This crate and `evocation-real` are the only ones that touch files and
//! threads. Each simulation still runs on a single thread; `hunt` only runs
//! many independent simulations side by side. `real` runs an app on real
//! processes instead (see the `evocation-real` crate).
//!
//! Exit codes: 0 clean, 1 violation or event limit, 2 usage or input error.
//!
//! Nothing here uses `println!`: it panics when stdout fails. All output goes
//! through [`Out`], which treats a closed pipe (`evocation hunt | head -1`) as
//! "stop printing" and any other write error as exit code 2.

// `println!` and friends panic on write errors; output goes through `Out`.
#![deny(clippy::print_stdout, clippy::print_stderr)]

mod mcp;
mod tui;

use clap::{Args, Parser, Subcommand};
use evocation_core::{AppSpec, Outcome, Time};
use rayon::prelude::*;
use std::io::{self, IsTerminal, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "evocation",
    version,
    about = "Deterministic simulation testing for distributed algorithms"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List the apps and their variants.
    List,
    /// Run the scenario generated from one seed.
    Run {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        seed: u64,
        #[command(flatten)]
        mode: Mode,
        /// Write the trace here, as JSON lines.
        #[arg(long)]
        trace: Option<PathBuf>,
    },
    /// Run many seeds in parallel and report the lowest failing one.
    Hunt {
        #[command(flatten)]
        target: Target,
        /// Seeds to try, as START..END (END excluded).
        #[arg(long, default_value = "0..10000", value_parser = parse_seeds)]
        seeds: Range<u64>,
        /// Worker threads, 1 to 256 (default: one per CPU).
        #[arg(long, value_parser = clap::value_parser!(u16).range(1..=MAX_JOBS))]
        jobs: Option<u16>,
        #[command(flatten)]
        mode: Mode,
        /// Check every seed and list every failing one, in seed order,
        /// instead of stopping at the lowest.
        #[arg(long)]
        all: bool,
        /// With --all: one JSON line per failure, then a summary line.
        #[arg(long, requires = "all")]
        json: bool,
    },
    /// Run a scenario saved as JSON.
    Replay {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        file: PathBuf,
        /// Write the trace here, as JSON lines.
        #[arg(long)]
        trace: Option<PathBuf>,
    },
    /// Shrink a failing scenario to a small one that fails the same invariant.
    Shrink {
        #[command(flatten)]
        target: Target,
        #[command(flatten)]
        source: Source,
        /// Generate the seed's scenario in swarm mode (see `run --help`).
        ///
        /// Only with --seed: a file already holds its faults.
        #[arg(long, conflicts_with = "file")]
        swarm: bool,
        /// Write the shrunk scenario here, as JSON.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Step through one run's trace in the terminal.
    ///
    /// The scenario (from a seed, as `run`, or a file, as `replay`) runs once;
    /// stepping only moves through the finished trace. Keys: up/down or j/k
    /// one event, PgUp/PgDn one page, Home/End, v the violation, t a time in
    /// ms, q quit. Exit code as for `run`.
    Tui {
        #[command(flatten)]
        target: Target,
        #[command(flatten)]
        source: Source,
        /// Generate the seed's scenario in swarm mode (see `run --help`).
        ///
        /// Only with --seed: a file already holds its faults.
        #[arg(long, conflicts_with = "file")]
        swarm: bool,
    },
    /// Run the app on a real cluster: one process per node on 127.0.0.1.
    ///
    /// Each node is an `evocation real-node` process with one TCP port per
    /// link, the monotonic clock and a disk file that is fsynced and renamed.
    /// For raft-kv an `evocation real-client` process sends the workload and
    /// records the history. The nemesis pauses nodes (SIGSTOP/SIGCONT),
    /// crashes them (SIGKILL, then a restart on the same disk), and with
    /// sudo partitions them (iptables) and slows their links (tc netem).
    /// Linux. At the end the app's own check judges the run: no-stale-write
    /// for lock-service, linearizability for raft-kv. Exit 0 if it holds, 1
    /// if not.
    Real {
        #[command(flatten)]
        target: Target,
        /// How long to run, in seconds (1 to 3600).
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..=3600))]
        duration: u64,
        /// Faults to inject: none, or a comma list of holder (pause the lock
        /// holder past its lease right after its lease check), pause, crash,
        /// partition and netem; every 0.5 to 2 s one of the random kinds hits.
        /// Shorthands: random = pause,crash; both = holder,pause,crash; all =
        /// pause,crash,partition,netem. partition and netem run iptables and
        /// tc through `sudo -n` (see ops/real-sudoers). Default: both for
        /// lock-service, random for raft-kv.
        #[arg(long)]
        nemesis: Option<String>,
        /// Keys the nodes' randomness and the random nemesis.
        #[arg(long, default_value_t = 0)]
        seed: u64,
        /// First of n * n ports on 127.0.0.1, one per link (node x accepts
        /// peer y on PORT + x * n + y, clients on PORT + x * n + x). Default:
        /// free ports chosen by the system.
        #[arg(long)]
        port: Option<u16>,
        /// Write the run record here, as JSON: faults, event counts, notable
        /// events, the client's history and the verdict. Every node event
        /// goes to a JSON-lines file next to it (record.json:
        /// record.events.jsonl).
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// One node process of `evocation real` (started by it, not by hand).
    #[command(hide = true)]
    RealNode {
        #[arg(long)]
        app: String,
        #[arg(long)]
        variant: String,
        #[arg(long)]
        id: u32,
        /// Every link's port, row by row, comma separated.
        #[arg(long, value_delimiter = ',')]
        ports: Vec<u16>,
        #[arg(long)]
        disk: PathBuf,
        #[arg(long)]
        seed: u64,
        #[arg(long)]
        incarnation: u64,
    },
    /// The client process of `evocation real` (started by it, not by hand).
    #[command(hide = true)]
    RealClient {
        #[arg(long)]
        app: String,
        #[arg(long, value_delimiter = ',')]
        ports: Vec<u16>,
        #[arg(long)]
        seed: u64,
    },
    /// Serve the commands to AI agents over MCP (Model Context Protocol).
    ///
    /// JSON-RPC 2.0 on stdin and stdout, one message per line; no network.
    /// Tools: list_apps, run, replay, hunt, shrink and trace_window, with the
    /// same results as the commands above. Ends at the end of stdin.
    Mcp,
}

/// Which app, and which version of it.
#[derive(Args)]
struct Target {
    #[arg(long)]
    app: String,
    /// Defaults to the app's first variant.
    #[arg(long)]
    variant: Option<String>,
}

/// How a seed becomes a scenario.
#[derive(Args)]
struct Mode {
    /// Swarm testing: the seed also picks the fault kinds and count.
    ///
    /// Groce et al., 2012. Each seed turns on a non-empty subset of the random
    /// fault kinds (crash, pause, partition, link cut, clock skew, network
    /// storm) and picks 6, 12, 24 or 48 faults. Faults a variant always adds
    /// stay. A seed gives a different scenario with --swarm than without, so
    /// pass it to run, hunt and shrink alike.
    #[arg(long)]
    swarm: bool,
}

/// Where a scenario comes from: exactly one of a seed or a file.
#[derive(Args)]
#[group(required = true, multiple = false)]
struct Source {
    #[arg(long)]
    seed: Option<u64>,
    #[arg(long)]
    file: Option<PathBuf>,
}

/// How a command ended, as the process exit code.
#[derive(Debug, PartialEq)]
enum Exit {
    Clean = 0,
    Failed = 1,
}

/// More threads than this is a typo, not a machine.
const MAX_JOBS: i64 = 256;

/// Standard output that never panics.
struct Out {
    /// Where lines go: stdout, or a buffer in tests.
    sink: Box<dyn Write>,
    /// The reader went away (a closed pipe): stop printing, keep working.
    closed: bool,
    /// Any other write error. Printing stops and the command exits with 2.
    error: Option<String>,
}

impl Out {
    fn stdout() -> Out {
        Out::to(Box::new(io::stdout()))
    }

    fn to(sink: Box<dyn Write>) -> Out {
        Out {
            sink,
            closed: false,
            error: None,
        }
    }

    fn line(&mut self, text: std::fmt::Arguments) {
        if self.closed || self.error.is_some() {
            return;
        }
        let result = writeln!(self.sink, "{text}");
        self.record(result);
    }

    fn record(&mut self, result: io::Result<()>) {
        match result {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => self.closed = true,
            Err(e) => self.error = Some(format!("cannot write to stdout: {e}")),
        }
    }

    /// Flush what is left; `Err` if any write failed (other than a closed pipe).
    fn finish(mut self) -> Result<(), String> {
        if !self.closed && self.error.is_none() {
            let result = self.sink.flush();
            self.record(result);
        }
        self.error.map_or(Ok(()), Err)
    }
}

/// `say!(out, "...", args)`: print one line through `out`.
macro_rules! say {
    ($out:expr, $($arg:tt)*) => {
        $out.line(format_args!($($arg)*))
    };
}

/// Every app the CLI knows about.
fn apps() -> Vec<AppSpec> {
    vec![lock_service::app(), raft_kv::app()]
}

fn main() -> ExitCode {
    // Clap prints usage errors itself (ignoring write errors) and exits with 2.
    let cli = Cli::parse();
    let mut out = Out::stdout();
    let result = execute(cli.command, &mut out);
    let printed = out.finish();
    match result.and_then(|exit| printed.map(|()| exit)) {
        Ok(exit) => ExitCode::from(exit as u8),
        Err(message) => {
            // If stderr fails too there is no one left to tell.
            let _ = writeln!(io::stderr(), "error: {message}");
            ExitCode::from(2)
        }
    }
}

/// Run one command. `Err` is a usage or input error.
fn execute(command: Command, out: &mut Out) -> Result<Exit, String> {
    match command {
        Command::List => {
            for app in apps() {
                say!(out, "{}: {}", app.name, app.description);
                let (default, others) = app.variants.split_first().unwrap_or((&"", &[]));
                let others: String = others.iter().map(|v| format!(", {v}")).collect();
                say!(out, "  variants: {default} (default){others}");
            }
            Ok(Exit::Clean)
        }
        Command::Run {
            target,
            seed,
            mode,
            trace,
        } => {
            let (app, variant) = resolve(&target)?;
            let scenario = generate(&app, &variant, seed, mode.swarm)?;
            let swarm = if mode.swarm { ", swarm" } else { "" };
            say!(out, "{} ({variant}), seed {seed}{swarm}", app.name);
            run_and_report(out, &app, &variant, &scenario, trace.as_deref())
        }
        Command::Replay {
            target,
            file,
            trace,
        } => {
            let (app, variant) = resolve(&target)?;
            let scenario = read(&file)?;
            say!(out, "{} ({variant}), scenario {}", app.name, file.display());
            run_and_report(out, &app, &variant, &scenario, trace.as_deref())
        }
        Command::Hunt {
            target,
            seeds,
            jobs,
            mode,
            all,
            json,
        } => {
            let (app, variant) = resolve(&target)?;
            if all {
                hunt_all_command(out, &app, &variant, seeds, jobs, mode.swarm, json)
            } else {
                hunt_command(out, &app, &variant, seeds, jobs, mode.swarm)
            }
        }
        Command::Shrink {
            target,
            source,
            swarm,
            out: out_path,
        } => {
            let (app, variant) = resolve(&target)?;
            let scenario = match (source.seed, &source.file) {
                (Some(seed), _) => generate(&app, &variant, seed, swarm)?,
                (None, Some(file)) => read(file)?,
                (None, None) => return Err("give --seed or --file".into()), // clap prevents this
            };
            shrink_command(out, &app, &variant, &scenario, out_path.as_deref())
        }
        Command::Mcp => mcp::serve(io::stdin().lock(), io::stdout()),
        Command::Real {
            target,
            duration,
            nemesis,
            seed,
            port,
            out: out_path,
        } => {
            let (app, variant) = resolve(&target)?;
            let options = evocation_real::Options {
                app: app.name.to_string(),
                variant,
                duration: std::time::Duration::from_secs(duration),
                nemesis: evocation_real::Nemesis::parse(
                    nemesis
                        .as_deref()
                        .unwrap_or(evocation_real::default_nemesis(app.name)),
                )?,
                seed,
                port,
                program: std::env::current_exe()
                    .map_err(|e| format!("cannot find the evocation binary: {e}"))?,
                // Next to the record: record.json gets record.events.jsonl.
                events: out_path
                    .as_deref()
                    .map(|p| p.with_extension("events.jsonl")),
            };
            real_command(out, &options, out_path.as_deref())
        }
        Command::RealNode {
            app,
            variant,
            id,
            ports,
            disk,
            seed,
            incarnation,
        } => {
            let args = evocation_real::NodeArgs {
                app,
                variant,
                id,
                ports,
                disk,
                seed,
                incarnation,
            };
            evocation_real::run_node(&args).map(|()| Exit::Clean)
        }
        Command::RealClient { app, ports, seed } => {
            let args = evocation_real::ClientArgs { app, ports, seed };
            evocation_real::run_client(&args).map(|()| Exit::Clean)
        }
        Command::Tui {
            target,
            source,
            swarm,
        } => {
            // Check first, so `evocation tui ... | cat` fails cleanly.
            if !io::stdout().is_terminal() {
                return Err("tui needs a terminal (stdout is not one)".into());
            }
            let (app, variant) = resolve(&target)?;
            let (scenario, from) = match (source.seed, &source.file) {
                (Some(seed), _) => {
                    let swarm_note = if swarm { ", swarm" } else { "" };
                    let scenario = generate(&app, &variant, seed, swarm)?;
                    (scenario, format!("seed {seed}{swarm_note}"))
                }
                (None, Some(file)) => (read(file)?, format!("file {}", file.display())),
                (None, None) => return Err("give --seed or --file".into()), // clap prevents this
            };
            // The one and only run: the viewer just walks its trace.
            let report = (app.run)(&variant, &scenario)?;
            let exit = exit_for(&report.outcome);
            let title = format!("{} ({variant}), {from}", app.name);
            tui::show(tui::Viewer::new(title, &scenario, report)?)?;
            Ok(exit)
        }
    }
}

/// The scenario for a seed, as JSON, in normal or swarm mode.
fn generate(app: &AppSpec, variant: &str, seed: u64, swarm: bool) -> Result<String, String> {
    if swarm {
        (app.generate_swarm)(variant, seed)
    } else {
        (app.generate)(variant, seed)
    }
}

/// Find the app and check the variant, so every command fails the same way.
/// `evocation real`: run the cluster, print a summary, write the record.
fn real_command(
    out: &mut Out,
    options: &evocation_real::Options,
    record_path: Option<&Path>,
) -> Result<Exit, String> {
    say!(
        out,
        "{} ({}) on a real cluster for {} s, nemesis {}",
        options.app,
        options.variant,
        options.duration.as_secs(),
        options.nemesis.name()
    );
    let record = evocation_real::run(options)?;
    let count = |kind: &str| record.faults.iter().filter(|f| f.kind == kind).count();
    say!(
        out,
        "{} node processes on 127.0.0.1, {} ports from {}; faults: {} pauses, {} crashes, {} partitions, {} netem; {} events recorded, {} client operations",
        record.nodes,
        record.ports.len(),
        record.ports.iter().min().copied().unwrap_or(0),
        count("pause"),
        count("crash"),
        count("partition"),
        count("netem"),
        record.events.total,
        record.client_ops.len()
    );
    let verdict = &record.verdict;
    let held = if verdict.ok { "holds" } else { "VIOLATED" };
    say!(
        out,
        "verdict: {} {held}: {}",
        verdict.invariant,
        verdict.message
    );
    if let Some(path) = record_path {
        let body = serde_json::to_vec_pretty(&record).map_err(|e| e.to_string())?;
        std::fs::write(path, body).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        say!(out, "record: {}", path.display());
        if let Some(events) = &record.events.file {
            say!(out, "events: {}", events.display());
        }
    }
    Ok(if verdict.ok {
        Exit::Clean
    } else {
        Exit::Failed
    })
}

fn resolve(target: &Target) -> Result<(AppSpec, String), String> {
    let all = apps();
    let names: Vec<&str> = all.iter().map(|a| a.name).collect();
    let names = names.join(", ");
    let app = all
        .into_iter()
        .find(|a| a.name == target.app)
        .ok_or_else(|| format!("unknown app '{}' (expected one of: {names})", target.app))?;
    let variant = match &target.variant {
        None => app
            .variants
            .first()
            .ok_or_else(|| format!("{} has no variants", app.name))?
            .to_string(),
        Some(v) if app.variants.contains(&v.as_str()) => v.clone(),
        Some(v) => {
            return Err(format!(
                "unknown variant '{v}' for {} (expected one of: {})",
                app.name,
                app.variants.join(", ")
            ));
        }
    };
    Ok((app, variant))
}

/// `run` and `replay`: run one scenario, print the outcome and trace hash.
fn run_and_report(
    out: &mut Out,
    app: &AppSpec,
    variant: &str,
    scenario: &str,
    trace_out: Option<&Path>,
) -> Result<Exit, String> {
    let report = (app.run)(variant, scenario)?;
    say!(out, "outcome: {}", describe(&report.outcome));
    say!(
        out,
        "trace:   {} entries, hash {:016x}",
        report.trace.entries.len(),
        report.trace_hash
    );
    if let Some(path) = trace_out {
        write(path, &report.trace.to_json_lines())?;
        say!(out, "trace written to {}", path.display());
    }
    Ok(exit_for(&report.outcome))
}

fn hunt_command(
    out: &mut Out,
    app: &AppSpec,
    variant: &str,
    seeds: Range<u64>,
    jobs: Option<u16>,
    swarm: bool,
) -> Result<Exit, String> {
    let pool = thread_pool(jobs)?;
    let mode = if swarm { ", swarm" } else { "" };
    say!(
        out,
        "hunting {} ({variant}{mode}) over seeds {}..{} with {} jobs",
        app.name,
        seeds.start,
        seeds.end,
        pool.current_num_threads()
    );
    match hunt_app(&pool, app, variant, seeds.clone(), swarm)? {
        None => {
            say!(out, "no failure in seeds {}..{}", seeds.start, seeds.end);
            Ok(Exit::Clean)
        }
        Some((seed, outcome)) => {
            say!(out, "lowest failing seed: {seed}");
            say!(out, "outcome: {}", describe(&outcome));
            let hints = hunt_hints(app, variant, seed, swarm, &outcome);
            say!(out, "replay:  {}", hints.replay);
            if let Some(shrink) = hints.shrink {
                say!(out, "shrink:  {shrink}");
            }
            Ok(Exit::Failed)
        }
    }
}

/// `hunt --all`: every failing seed in the range, in seed order. With `json`,
/// one line per failure, `{"seed", "outcome": {"kind", "invariant"?}}`, then
/// `{"searched": "START..END", "failures": N}` (the hunt farm reads these).
fn hunt_all_command(
    out: &mut Out,
    app: &AppSpec,
    variant: &str,
    seeds: Range<u64>,
    jobs: Option<u16>,
    swarm: bool,
    json: bool,
) -> Result<Exit, String> {
    let pool = thread_pool(jobs)?;
    let searched = format!("{}..{}", seeds.start, seeds.end);
    if !json {
        let mode = if swarm { ", swarm" } else { "" };
        say!(
            out,
            "hunting {} ({variant}{mode}) over seeds {searched} with {} jobs, every failure",
            app.name,
            pool.current_num_threads()
        );
    }
    let check = |seed| (app.check)(variant, &generate(app, variant, seed, swarm)?);
    let failures = pool.install(|| hunt_all(seeds, check))?;
    for (seed, outcome) in &failures {
        if json {
            let outcome = match outcome {
                Outcome::Violation { invariant, .. } => {
                    serde_json::json!({ "kind": "violation", "invariant": invariant })
                }
                Outcome::EventLimit => serde_json::json!({ "kind": "event_limit" }),
                Outcome::Completed => unreachable!("hunt_all returns failures only"),
            };
            say!(
                out,
                "{}",
                serde_json::json!({ "seed": seed, "outcome": outcome })
            );
        } else {
            say!(out, "seed {seed}: {}", describe(outcome));
        }
    }
    let count = failures.len();
    if json {
        say!(
            out,
            "{}",
            serde_json::json!({ "searched": searched, "failures": count })
        );
    } else if count == 0 {
        say!(out, "no failure in seeds {searched}");
    } else {
        let s = if count == 1 { "" } else { "s" };
        say!(out, "{count} failing seed{s} in seeds {searched}");
    }
    Ok(if count == 0 {
        Exit::Clean
    } else {
        Exit::Failed
    })
}

/// A thread pool for `hunt`: `jobs` threads, or one per CPU.
fn thread_pool(jobs: Option<u16>) -> Result<rayon::ThreadPool, String> {
    let mut pool = rayon::ThreadPoolBuilder::new();
    if let Some(jobs) = jobs {
        pool = pool.num_threads(jobs.into());
    }
    pool.build()
        .map_err(|e| format!("cannot start threads: {e}"))
}

/// Hunt an app's seeds on `pool`: the lowest failing seed and its outcome.
fn hunt_app(
    pool: &rayon::ThreadPool,
    app: &AppSpec,
    variant: &str,
    seeds: Range<u64>,
    swarm: bool,
) -> Result<Option<(u64, Outcome)>, String> {
    // `check` skips copying and hashing the trace: hunting only needs outcomes.
    let check = |seed| (app.check)(variant, &generate(app, variant, seed, swarm)?);
    pool.install(|| hunt(seeds, check))
}

/// The commands `hunt` suggests for a failing seed.
struct HuntHints {
    replay: String,
    /// Only a violation can be shrunk; an event limit cannot.
    shrink: Option<String>,
}

fn hunt_hints(
    app: &AppSpec,
    variant: &str,
    seed: u64,
    swarm: bool,
    outcome: &Outcome,
) -> HuntHints {
    // The hints must rebuild the same scenario, so they keep --swarm.
    let swarm = if swarm { " --swarm" } else { "" };
    let args = format!(
        "--app {} --variant {variant} --seed {seed}{swarm}",
        app.name
    );
    HuntHints {
        replay: format!("evocation run {args}"),
        shrink: matches!(outcome, Outcome::Violation { .. })
            .then(|| format!("evocation shrink {args} --out min.json")),
    }
}

/// Check every seed in parallel and return the lowest one that fails
/// (violation or event limit), or the lowest one that errors, whichever comes
/// first. `find_map_first` makes the answer independent of thread timing:
/// a hit at a higher seed only stops work above it, never below.
fn hunt(
    seeds: Range<u64>,
    check: impl Fn(u64) -> Result<Outcome, String> + Sync,
) -> Result<Option<(u64, Outcome)>, String> {
    let first = seeds
        .into_par_iter()
        .find_map_first(|seed| match check(seed) {
            Ok(Outcome::Completed) => None,
            Ok(outcome) => Some(Ok((seed, outcome))),
            Err(e) => Some(Err(format!("seed {seed}: {e}"))),
        });
    first.transpose()
}

/// Check every seed in parallel and return every failure (violation or event
/// limit) in seed order, or the error of the lowest seed that errors. Rayon
/// collects in the iterator's order, so the list does not depend on thread
/// timing.
fn hunt_all(
    seeds: Range<u64>,
    check: impl Fn(u64) -> Result<Outcome, String> + Sync,
) -> Result<Vec<(u64, Outcome)>, String> {
    let results: Vec<Result<(u64, Outcome), String>> = seeds
        .into_par_iter()
        .filter_map(|seed| match check(seed) {
            Ok(Outcome::Completed) => None,
            Ok(outcome) => Some(Ok((seed, outcome))),
            Err(e) => Some(Err(format!("seed {seed}: {e}"))),
        })
        .collect();
    results.into_iter().collect()
}

fn shrink_command(
    out: &mut Out,
    app: &AppSpec,
    variant: &str,
    scenario: &str,
    out_path: Option<&Path>,
) -> Result<Exit, String> {
    let Shrunk {
        after,
        big,
        little,
        small,
        ..
    } = shrink_scenario(app, variant, scenario, |before| {
        // Printed before shrinking starts, so it shows even if shrinking fails.
        say!(out, "{} ({variant})", app.name);
        say!(out, "input:    {}", describe(before));
    })?;
    say!(out, "shrunk:   {}", describe(&after));
    say!(out, "faults:   {} -> {}", big.faults, little.faults);
    say!(out, "ops:      {} -> {}", big.ops, little.ops);
    say!(
        out,
        "deadline: {} -> {}",
        seconds(big.deadline),
        seconds(little.deadline)
    );
    say!(out, "scenario: {small}");
    if let Some(path) = out_path {
        write(path, &format!("{small}\n"))?;
        say!(out, "written to {}", path.display());
    }
    // The shrunk scenario fails by construction: report it like `run` would.
    Ok(exit_for(&after))
}

/// A shrink's result: the outcomes and sizes before and after, and the
/// shrunk scenario's JSON.
struct Shrunk {
    before: Outcome,
    after: Outcome,
    big: Size,
    little: Size,
    small: String,
}

/// `on_input` sees the input's outcome before shrinking starts.
fn shrink_scenario(
    app: &AppSpec,
    variant: &str,
    scenario: &str,
    on_input: impl FnOnce(&Outcome),
) -> Result<Shrunk, String> {
    let big = Size::of(scenario)?;
    let before = (app.check)(variant, scenario)?;
    on_input(&before);
    let small = (app.shrink)(variant, scenario)?;
    let after = (app.check)(variant, &small)?;
    let little = Size::of(&small)?;
    Ok(Shrunk {
        before,
        after,
        big,
        little,
        small,
    })
}

/// What the shrink summary shows of a scenario. The CLI does not know the
/// app's request type, so it reads these fields from the JSON directly.
struct Size {
    faults: usize,
    ops: usize,
    deadline: Time,
}

impl Size {
    fn of(scenario_json: &str) -> Result<Size, String> {
        let value: serde_json::Value =
            serde_json::from_str(scenario_json).map_err(|e| format!("bad scenario: {e}"))?;
        let count = |key: &str| {
            value[key]
                .as_array()
                .map(Vec::len)
                .ok_or_else(|| format!("bad scenario: no '{key}' list"))
        };
        let deadline = value["deadline"]
            .as_u64()
            .ok_or("bad scenario: no deadline")?;
        Ok(Size {
            faults: count("faults")?,
            ops: count("ops")?,
            deadline: Time(deadline),
        })
    }
}

fn exit_for(outcome: &Outcome) -> Exit {
    match outcome {
        Outcome::Completed => Exit::Clean,
        Outcome::EventLimit | Outcome::Violation { .. } => Exit::Failed,
    }
}

/// One line (plus the message) for humans.
fn describe(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Completed => "completed, no invariant violated".into(),
        Outcome::EventLimit => "hit the event limit (a livelock?), counted as a failure".into(),
        Outcome::Violation {
            invariant,
            event_index,
            time,
            message,
        } => format!(
            "violation of {invariant} at {} (trace entry {event_index}): {message}",
            seconds(*time)
        ),
    }
}

/// Virtual time in seconds, to the microsecond.
fn seconds(t: Time) -> String {
    format!("{}.{:06} s", t.0 / 1_000_000, t.0 % 1_000_000)
}

/// `START..END` with `START < END`.
fn parse_seeds(text: &str) -> Result<Range<u64>, String> {
    let (start, end) = text
        .split_once("..")
        .ok_or_else(|| format!("expected START..END, got '{text}'"))?;
    let number = |s: &str| {
        s.parse::<u64>()
            .map_err(|e| format!("bad seed '{s}' in '{text}': {e}"))
    };
    let (start, end) = (number(start)?, number(end)?);
    if start >= end {
        return Err(format!("the range '{text}' is empty"));
    }
    Ok(start..end)
}

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))
}

fn write(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn violation() -> Outcome {
        Outcome::Violation {
            invariant: "x".into(),
            event_index: 0,
            time: Time(0),
            message: String::new(),
        }
    }

    /// A fake app: seeds 7 and 9 fail.
    fn fake(seed: u64) -> Result<Outcome, String> {
        Ok(match seed {
            7 => Outcome::EventLimit,
            9 => violation(),
            _ => Outcome::Completed,
        })
    }

    #[test]
    fn hunt_counts_the_event_limit_as_a_failure() {
        assert_eq!(hunt(0..100, fake), Ok(Some((7, Outcome::EventLimit))));
        assert_eq!(hunt(8..100, fake), Ok(Some((9, violation()))));
        assert_eq!(hunt(10..100, fake), Ok(None));
    }

    #[test]
    fn hunt_finds_the_lowest_failure_whatever_the_thread_count() {
        // Many failures, and the lowest one is slow: a racing thread would
        // find a higher one first.
        let slow = |seed: u64| {
            if seed == 300 {
                std::hint::black_box((0..2_000_000u64).fold(0u64, |a, b| a.wrapping_add(b * b)));
            }
            Ok(if seed >= 300 && seed.is_multiple_of(3) {
                violation()
            } else {
                Outcome::Completed
            })
        };
        for jobs in [1, 2, 8] {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(jobs)
                .build()
                .unwrap();
            let found = pool.install(|| hunt(0..10_000, slow)).unwrap();
            assert_eq!(found.map(|f| f.0), Some(300), "{jobs} jobs");
        }
    }

    #[test]
    fn hunt_all_lists_every_failure_in_seed_order_whatever_the_thread_count() {
        // Every third seed from 300 fails, and the first one is slow.
        let slow = |seed: u64| {
            if seed == 300 {
                std::hint::black_box((0..2_000_000u64).fold(0u64, |a, b| a.wrapping_add(b * b)));
            }
            Ok(if seed >= 300 && seed.is_multiple_of(3) {
                violation()
            } else {
                Outcome::Completed
            })
        };
        let expected: Vec<u64> = (300..1_000).step_by(3).collect();
        for jobs in [1, 2, 8] {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(jobs)
                .build()
                .unwrap();
            let found = pool.install(|| hunt_all(0..1_000, slow)).unwrap();
            let seeds: Vec<u64> = found.iter().map(|f| f.0).collect();
            assert_eq!(seeds, expected, "{jobs} jobs");
        }
        assert_eq!(
            hunt_all(0..100, fake),
            Ok(vec![(7, Outcome::EventLimit), (9, violation())])
        );
        // The lowest error wins, even with failures below it.
        let broken = |seed: u64| match seed {
            5 | 50 => Err("broken".to_string()),
            _ => fake(seed),
        };
        assert_eq!(hunt_all(0..100, broken), Err("seed 5: broken".into()));
    }

    #[test]
    fn hunt_reports_the_lowest_error() {
        let broken = |seed: u64| match seed {
            5 => Err("broken".to_string()),
            _ => Ok(Outcome::Completed),
        };
        assert_eq!(hunt(0..10, broken), Err("seed 5: broken".into()));
    }

    /// A buffer the test can read after `Out` took ownership of a handle.
    #[derive(Clone, Default)]
    struct Shared(std::rc::Rc<std::cell::RefCell<Vec<u8>>>);

    impl Write for Shared {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A fake app whose scenario is just the seed: seed 3 hits the event
    /// limit and seed 5 violates an invariant.
    fn fake_app() -> AppSpec {
        fn generate(_: &str, seed: u64) -> Result<String, String> {
            Ok(seed.to_string())
        }
        /// Swarm mode moves every failure up by one seed.
        fn generate_swarm(_: &str, seed: u64) -> Result<String, String> {
            Ok((seed + 1).to_string())
        }
        fn check(_: &str, scenario: &str) -> Result<Outcome, String> {
            Ok(match scenario {
                "3" => Outcome::EventLimit,
                "5" => violation(),
                _ => Outcome::Completed,
            })
        }
        fn run(_: &str, _: &str) -> Result<evocation_core::RunReport, String> {
            Err("not used".into())
        }
        fn shrink(_: &str, _: &str) -> Result<String, String> {
            Err("not used".into())
        }
        AppSpec {
            name: "fake",
            description: "",
            variants: &["v"],
            generate,
            generate_swarm,
            run,
            check,
            shrink,
        }
    }

    fn hunt_output(seeds: Range<u64>, swarm: bool) -> (Exit, String) {
        let buffer = Shared::default();
        let mut out = Out::to(Box::new(buffer.clone()));
        let exit = hunt_command(&mut out, &fake_app(), "v", seeds, Some(2), swarm).unwrap();
        out.finish().unwrap();
        let text = String::from_utf8(buffer.0.borrow().clone()).unwrap();
        (exit, text)
    }

    #[test]
    fn hunt_hints_at_shrinking_only_for_a_violation() {
        let (exit, text) = hunt_output(0..10, false);
        assert_eq!(exit, Exit::Failed);
        assert!(text.contains("lowest failing seed: 3"), "{text}");
        assert!(text.contains("event limit"), "{text}");
        assert!(text.contains("replay:  evocation run"), "{text}");
        assert!(!text.contains("shrink"), "{text}");

        let (exit, text) = hunt_output(4..10, false);
        assert_eq!(exit, Exit::Failed);
        assert!(text.contains("lowest failing seed: 5"), "{text}");
        assert!(text.contains("replay:  evocation run"), "{text}");
        assert!(text.contains("shrink:  evocation shrink"), "{text}");
        assert!(!text.contains("swarm"), "{text}");
    }

    #[test]
    fn swarm_hunts_swarm_scenarios_and_its_hints_keep_the_flag() {
        // In swarm mode seed 4 builds scenario "5", the violation.
        let (exit, text) = hunt_output(4..10, true);
        assert_eq!(exit, Exit::Failed);
        assert!(text.contains("(v, swarm)"), "{text}");
        assert!(text.contains("lowest failing seed: 4"), "{text}");
        let args = "--app fake --variant v --seed 4 --swarm";
        assert!(
            text.contains(&format!("replay:  evocation run {args}\n")),
            "{text}"
        );
        assert!(
            text.contains(&format!("shrink:  evocation shrink {args} --out min.json")),
            "{text}"
        );
    }

    #[test]
    fn output_errors_are_reported_and_a_closed_pipe_is_not() {
        /// A sink that fails every write with `kind`.
        struct Failing(io::ErrorKind);
        impl Write for Failing {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(self.0.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(self.0.into())
            }
        }
        let mut out = Out::to(Box::new(Failing(io::ErrorKind::BrokenPipe)));
        say!(out, "lost");
        assert_eq!(out.finish(), Ok(()));

        let mut out = Out::to(Box::new(Failing(io::ErrorKind::StorageFull)));
        say!(out, "lost");
        assert!(out.finish().unwrap_err().contains("cannot write to stdout"));
    }

    #[test]
    fn seed_ranges() {
        assert_eq!(parse_seeds("0..10000"), Ok(0..10_000));
        for bad in [
            "",
            "5",
            "5..5",
            "9..3",
            "a..3",
            "1..-2",
            "0..99999999999999999999",
        ] {
            assert!(parse_seeds(bad).is_err(), "{bad:?}");
        }
    }
}
