//! Evocation command line: list apps, run or replay one scenario, hunt for a
//! failing seed across many threads, and shrink a failure.
//!
//! This is the only crate that touches files and threads. Each simulation still
//! runs on a single thread; `hunt` only runs many independent simulations side
//! by side.
//!
//! Exit codes: 0 clean, 1 violation or event limit, 2 usage or input error.

use clap::{Args, Parser, Subcommand};
use evocation_core::{AppSpec, Outcome, Time};
use rayon::prelude::*;
use std::num::NonZeroUsize;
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
        /// Worker threads (default: one per CPU).
        #[arg(long)]
        jobs: Option<NonZeroUsize>,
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
        /// Write the shrunk scenario here, as JSON.
        #[arg(long)]
        out: Option<PathBuf>,
    },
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

/// Every app the CLI knows about.
fn apps() -> Vec<AppSpec> {
    vec![lock_service::app()]
}

fn main() -> ExitCode {
    // Clap prints usage errors itself and exits with code 2.
    let cli = Cli::parse();
    match execute(cli.command) {
        Ok(exit) => ExitCode::from(exit as u8),
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::from(2)
        }
    }
}

/// Run one command. `Err` is a usage or input error.
fn execute(command: Command) -> Result<Exit, String> {
    match command {
        Command::List => {
            for app in apps() {
                println!("{}: {}", app.name, app.description);
                let (default, others) = app.variants.split_first().unwrap_or((&"", &[]));
                let others: String = others.iter().map(|v| format!(", {v}")).collect();
                println!("  variants: {default} (default){others}");
            }
            Ok(Exit::Clean)
        }
        Command::Run {
            target,
            seed,
            trace,
        } => {
            let (app, variant) = resolve(&target)?;
            let scenario = (app.generate)(&variant, seed)?;
            println!("{} ({variant}), seed {seed}", app.name);
            run_and_report(&app, &variant, &scenario, trace.as_deref())
        }
        Command::Replay {
            target,
            file,
            trace,
        } => {
            let (app, variant) = resolve(&target)?;
            let scenario = read(&file)?;
            println!("{} ({variant}), scenario {}", app.name, file.display());
            run_and_report(&app, &variant, &scenario, trace.as_deref())
        }
        Command::Hunt {
            target,
            seeds,
            jobs,
        } => {
            let (app, variant) = resolve(&target)?;
            hunt_command(&app, &variant, seeds, jobs)
        }
        Command::Shrink {
            target,
            source,
            out,
        } => {
            let (app, variant) = resolve(&target)?;
            let scenario = match (source.seed, &source.file) {
                (Some(seed), _) => (app.generate)(&variant, seed)?,
                (None, Some(file)) => read(file)?,
                (None, None) => unreachable!("clap requires --seed or --file"),
            };
            shrink_command(&app, &variant, &scenario, out.as_deref())
        }
    }
}

/// Find the app and check the variant, so every command fails the same way.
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
    app: &AppSpec,
    variant: &str,
    scenario: &str,
    trace_out: Option<&Path>,
) -> Result<Exit, String> {
    let report = (app.run)(variant, scenario)?;
    println!("outcome: {}", describe(&report.outcome));
    println!(
        "trace:   {} entries, hash {:016x}",
        report.trace.entries.len(),
        report.trace_hash
    );
    if let Some(path) = trace_out {
        write(path, &report.trace.to_json_lines())?;
        println!("trace written to {}", path.display());
    }
    Ok(exit_for(&report.outcome))
}

fn hunt_command(
    app: &AppSpec,
    variant: &str,
    seeds: Range<u64>,
    jobs: Option<NonZeroUsize>,
) -> Result<Exit, String> {
    let mut pool = rayon::ThreadPoolBuilder::new();
    if let Some(jobs) = jobs {
        pool = pool.num_threads(jobs.get());
    }
    let pool = pool
        .build()
        .map_err(|e| format!("cannot start threads: {e}"))?;
    println!(
        "hunting {} ({variant}) over seeds {}..{} with {} jobs",
        app.name,
        seeds.start,
        seeds.end,
        pool.current_num_threads()
    );
    let check = |seed| {
        let scenario = (app.generate)(variant, seed)?;
        (app.run)(variant, &scenario).map(|report| report.outcome)
    };
    match pool.install(|| hunt(seeds.clone(), check))? {
        None => {
            println!("no failure in seeds {}..{}", seeds.start, seeds.end);
            Ok(Exit::Clean)
        }
        Some((seed, outcome)) => {
            println!("lowest failing seed: {seed}");
            println!("outcome: {}", describe(&outcome));
            let args = format!("--app {} --variant {variant} --seed {seed}", app.name);
            println!("replay:  evocation run {args}");
            println!("shrink:  evocation shrink {args} --out min.json");
            Ok(Exit::Failed)
        }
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

fn shrink_command(
    app: &AppSpec,
    variant: &str,
    scenario: &str,
    out: Option<&Path>,
) -> Result<Exit, String> {
    let before = (app.run)(variant, scenario)?.outcome;
    println!("{} ({variant})", app.name);
    println!("input:   {}", describe(&before));
    let small = (app.shrink)(variant, scenario)?;
    let after = (app.run)(variant, &small)?.outcome;
    println!("shrunk:  {}", describe(&after));
    println!("scenario: {small}");
    if let Some(path) = out {
        write(path, &format!("{small}\n"))?;
        println!("written to {}", path.display());
    }
    // The shrunk scenario fails by construction: report it like `run` would.
    Ok(exit_for(&after))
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
    fn hunt_reports_the_lowest_error() {
        let broken = |seed: u64| match seed {
            5 => Err("broken".to_string()),
            _ => Ok(Outcome::Completed),
        };
        assert_eq!(hunt(0..10, broken), Err("seed 5: broken".into()));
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
