//! The boundary between an app (lock service, Raft, ...) and its front ends.
//!
//! An app is generic inside (its own node type, its own request type). The CLI
//! and the web page cannot be generic over every app, so each app hands them an
//! [`AppSpec`]: plain functions that take and return strings and traces.

use crate::sim::Outcome;
use crate::trace::Trace;

/// Everything a front end needs to show one finished run.
#[derive(Clone, Debug)]
pub struct RunReport {
    pub outcome: Outcome,
    pub trace: Trace,
    /// `trace.hash()`, kept here so callers can compare runs cheaply.
    pub trace_hash: u64,
}

/// A type-erased app. Errors are plain messages meant for the user. Unknown
/// variants and bad scenario JSON are errors, never panics.
pub struct AppSpec {
    pub name: &'static str,
    pub description: &'static str,
    /// Versions of the app to test; the first is the default.
    pub variants: &'static [&'static str],
    /// A scenario derived from a seed, as JSON.
    pub generate: fn(variant: &str, seed: u64) -> Result<String, String>,
    /// Like `generate`, but in swarm mode: the seed also picks which kinds of
    /// random fault are on and how many there are
    /// ([`crate::Scenario::with_swarm_faults`]). Faults a variant adds on
    /// purpose (`Amnesia`, `LyingDisk`) are added as usual.
    pub generate_swarm: fn(variant: &str, seed: u64) -> Result<String, String>,
    /// Run a scenario given as JSON: build the nodes, add the invariants, run.
    pub run: fn(variant: &str, scenario_json: &str) -> Result<RunReport, String>,
    /// Like `run`, but returns only the outcome: no trace copy, no hash.
    /// Much cheaper, for callers that run many scenarios (hunting, shrinking).
    pub check: fn(variant: &str, scenario_json: &str) -> Result<Outcome, String>,
    /// Shrink a failing scenario (see [`crate::shrink`]); returns the smaller
    /// scenario as JSON. A scenario that does not end in a violation is an error.
    pub shrink: fn(variant: &str, scenario_json: &str) -> Result<String, String>,
}
