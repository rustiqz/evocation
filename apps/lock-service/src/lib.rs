//! Lease-based lock service with a planted mutual-exclusion bug (milestone M3).
//!
//! Three roles share one cluster:
//! - node 0, the **coordinator**, hands out time-limited leases with increasing
//!   *fencing tokens*;
//! - node 1, the **resource**, is the thing the lock protects (think: a file);
//! - nodes 2.., the **lockers**, take a lease and then write to the resource.
//!
//! The `buggy` variant's resource trusts every write. A locker whose lease ran
//! out can still have a write in flight (delayed message, slow clock), and that
//! stale write lands after a newer holder's. The `fenced` variant's resource
//! rejects writes carrying an older token, which closes the hole.

mod coordinator;
mod invariant;
mod locker;
mod resource;
#[cfg(test)]
mod tests;

use coordinator::Coordinator;
use evocation_core::{
    AppSpec, Ctx, Duration, Failure, Node, NodeId, Outcome, RequestId, RunReport, Scenario,
    Simulation, Time,
};
pub use invariant::StaleWriteCheck;
use locker::Locker;
use resource::Resource;
use serde::{Deserialize, Serialize};

const COORDINATOR: NodeId = NodeId(0);
/// The node whose disk holds the accepted writes ([`StaleWriteCheck`] reads it).
pub const RESOURCE: NodeId = NodeId(1);

/// How long a lease lasts. Short, so that faults (10 ms to 2 s) can outlast it.
const LEASE_TTL: Duration = Duration::millis(300);

/// A locker starts work only if at least this much of its lease is left.
const LEASE_MARGIN: Duration = Duration::millis(50);

/// The coordinator keeps a lease this much longer than the TTL before it hands
/// the lock to someone else. Without faults, a write sent after a passed check
/// arrives at most `TTL - margin + work (100 ms) + network (20 ms)` after the
/// request was sent, which is under `TTL + grace`. So the bug only shows when a
/// fault stretches the work. It is not a fix: faults are longer than this.
const EXPIRY_GRACE: Duration = Duration::millis(100);

/// How long the coordinator holds a lease before it expires.
const LEASE_HOLD: Duration = Duration(LEASE_TTL.0 + EXPIRY_GRACE.0);

/// Everything the three roles say to each other.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Msg {
    /// Locker to coordinator. `req` is the locker's own request number; replies
    /// echo it so a locker can tell a fresh reply from a leftover one.
    Acquire {
        req: u64,
    },
    Granted {
        req: u64,
        token: u64,
        ttl: Duration,
    },
    Denied {
        req: u64,
    },
    /// Locker to coordinator: done with the lease for `token`.
    Release {
        token: u64,
    },
    /// Locker to resource.
    Write {
        token: u64,
    },
    /// Resource to locker.
    WriteReply {
        token: u64,
        accepted: bool,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Timer {
    /// Locker: time to ask for the lock.
    Try,
    /// Locker: no answer to request `req`; give up.
    GiveUp { req: u64 },
    /// Locker: think time is over; check the lease and maybe start work.
    Think { token: u64 },
    /// Locker: work is done; write to the resource.
    Work { token: u64 },
    /// Locker: no reply to the write for `token`.
    ReplyTimeout { token: u64 },
    /// Coordinator: the lease for `token` has run out.
    Expire { token: u64 },
}

/// One node of the cluster: which role it plays is decided by its id.
pub enum LockNode {
    Coordinator(Coordinator),
    Resource(Resource),
    Locker(Locker),
}

/// The knobs that make a cluster. Only `fenced` differs between the two public
/// variants; `coordinator_fsync` exists so tests can show that skipping the
/// coordinator's fsync really is caught.
#[derive(Clone, Copy, Debug)]
struct Config {
    fenced: bool,
    coordinator_fsync: bool,
}

impl Config {
    fn build(self, id: NodeId, _peers: &[NodeId]) -> LockNode {
        match id {
            COORDINATOR => LockNode::Coordinator(Coordinator::new(self.coordinator_fsync)),
            RESOURCE => LockNode::Resource(Resource::new(self.fenced)),
            _ => LockNode::Locker(Locker::new()),
        }
    }
}

// The roles implement the handlers; this just routes to the right one.
impl Node for LockNode {
    type Msg = Msg;
    type Timer = Timer;
    /// The lock service has no outside clients: lockers are nodes, so that
    /// pauses and clock skew apply to them. Requests are ignored.
    type Request = ();
    type Response = ();

    fn on_start(&mut self, ctx: &mut Ctx<Self>) {
        match self {
            LockNode::Coordinator(_) | LockNode::Resource(_) => {}
            LockNode::Locker(n) => n.on_start(ctx),
        }
    }
    fn on_restart(&mut self, ctx: &mut Ctx<Self>) {
        match self {
            LockNode::Coordinator(n) => n.on_restart(ctx),
            LockNode::Resource(n) => n.on_restart(ctx),
            LockNode::Locker(n) => n.on_restart(ctx),
        }
    }
    fn on_message(&mut self, ctx: &mut Ctx<Self>, from: NodeId, msg: Msg) {
        match self {
            LockNode::Coordinator(n) => n.on_message(ctx, from, msg),
            LockNode::Resource(n) => n.on_message(ctx, from, msg),
            LockNode::Locker(n) => n.on_message(ctx, msg),
        }
    }
    fn on_request(&mut self, _: &mut Ctx<Self>, _: RequestId, _: ()) {}
    fn on_timer(&mut self, ctx: &mut Ctx<Self>, timer: Timer) {
        match self {
            LockNode::Coordinator(n) => n.on_timer(ctx, timer),
            LockNode::Resource(_) => {}
            LockNode::Locker(n) => n.on_timer(ctx, timer),
        }
    }
    /// What the playground's state panel shows. Each role names itself.
    fn describe(&self) -> serde_json::Value {
        match self {
            LockNode::Coordinator(n) => n.describe(),
            LockNode::Resource(n) => n.describe(),
            LockNode::Locker(n) => n.describe(),
        }
    }
}

// ----- the AppSpec front door -----

/// A cluster needs a coordinator, a resource and at least one locker.
const MIN_NODES: u32 = 3;
/// Generous for a lock service, and keeps hostile scenario files cheap.
const MAX_NODES: u32 = 16;
/// Hostile scenario files must not be able to run (almost) forever.
const MAX_EVENTS: u64 = 200_000;

/// The public variants: the buggy resource first (it is the default, because
/// finding the bug is the point of the demo).
const VARIANTS: [&str; 2] = ["buggy", "fenced"];

fn config(variant: &str) -> Result<Config, String> {
    let fenced = match variant {
        "buggy" => false,
        "fenced" => true,
        other => {
            return Err(format!(
                "unknown variant '{other}' (expected one of: {})",
                VARIANTS.join(", ")
            ));
        }
    };
    Ok(Config {
        fenced,
        coordinator_fsync: true,
    })
}

/// A scenario for `seed`: five nodes, torn writes, and a dozen random faults
/// (crashes, pauses, partitions, clock skew, network storms) over ten seconds.
fn generate_scenario(seed: u64) -> Scenario<()> {
    scenario_with(seed, false)
}

/// The same, or in swarm mode a seed-chosen mix and number of random faults.
fn scenario_with(seed: u64, swarm: bool) -> Scenario<()> {
    let mut scenario = Scenario::new(seed, 5, Time(10_000_000));
    scenario.torn_writes = true;
    if swarm {
        scenario.with_swarm_faults()
    } else {
        scenario.with_random_faults(12)
    }
}

fn generate(variant: &str, seed: u64) -> Result<String, String> {
    config(variant)?; // reject unknown variants even though both share a scenario
    serde_json::to_string(&generate_scenario(seed)).map_err(|e| e.to_string())
}

fn generate_swarm(variant: &str, seed: u64) -> Result<String, String> {
    config(variant)?;
    serde_json::to_string(&scenario_with(seed, true)).map_err(|e| e.to_string())
}

/// Build the cluster for a scenario, with its invariant. Rejects scenarios the
/// app cannot run, so that no scenario JSON can cause a panic.
fn simulation(config: Config, scenario: Scenario<()>) -> Result<Simulation<LockNode>, String> {
    if !(MIN_NODES..=MAX_NODES).contains(&scenario.nodes) {
        return Err(format!(
            "the lock service needs {MIN_NODES} to {MAX_NODES} nodes, got {}",
            scenario.nodes
        ));
    }
    if scenario.max_events > MAX_EVENTS {
        return Err(format!(
            "max_events {} is above the limit of {MAX_EVENTS}",
            scenario.max_events
        ));
    }
    let mut sim = Simulation::new(scenario, move |id, peers| config.build(id, peers));
    sim.add_invariant(invariant::NoStaleWrite::default());
    Ok(sim)
}

/// Run a scenario with an explicit configuration and keep the trace.
fn run_with(config: Config, scenario: Scenario<()>) -> Result<RunReport, String> {
    let mut sim = simulation(config, scenario)?;
    let outcome = sim.run();
    let trace = sim.into_trace(); // moved out, not copied
    Ok(RunReport {
        outcome,
        trace_hash: trace.hash(),
        trace,
    })
}

/// Run a scenario with an explicit configuration; only the outcome.
fn check_with(config: Config, scenario: Scenario<()>) -> Result<Outcome, String> {
    Ok(simulation(config, scenario)?.run())
}

fn parse(scenario_json: &str) -> Result<Scenario<()>, String> {
    serde_json::from_str(scenario_json).map_err(|e| format!("bad scenario: {e}"))
}

fn run(variant: &str, scenario_json: &str) -> Result<RunReport, String> {
    run_with(config(variant)?, parse(scenario_json)?)
}

fn check(variant: &str, scenario_json: &str) -> Result<Outcome, String> {
    check_with(config(variant)?, parse(scenario_json)?)
}

/// Shrink a failing scenario with an explicit configuration.
fn shrink_with(config: Config, scenario: &Scenario<()>) -> Result<Scenario<()>, String> {
    // Say clearly why a scenario cannot be shrunk before handing it over.
    let outcome = check_with(config, scenario.clone())?;
    if Failure::of(&outcome).is_none() {
        return Err(format!(
            "the scenario does not fail an invariant (outcome: {outcome:?}), so there is nothing to shrink"
        ));
    }
    // Shrinking only deletes faults and lowers the deadline, so every candidate
    // is as valid as the input and `check_with` cannot fail on it.
    evocation_core::shrink(scenario, |candidate| {
        Failure::of(&check_with(config, candidate.clone()).ok()?)
    })
}

fn shrink(variant: &str, scenario_json: &str) -> Result<String, String> {
    let small = shrink_with(config(variant)?, &parse(scenario_json)?)?;
    serde_json::to_string(&small).map_err(|e| e.to_string())
}

/// For runtimes outside the simulator (`evocation-real`, R9.1): the node
/// factory of `variant`. Node `id` gets its role from its id, as in a
/// simulation; a cluster needs at least three nodes.
pub fn node_factory(variant: &str) -> Result<impl Fn(NodeId, &[NodeId]) -> LockNode, String> {
    let config = config(variant)?;
    Ok(move |id, peers: &[NodeId]| config.build(id, peers))
}

pub fn app() -> AppSpec {
    AppSpec {
        name: "lock-service",
        description: "Lease-based lock with fencing tokens; the buggy variant accepts stale writes",
        variants: &VARIANTS,
        generate,
        generate_swarm,
        run,
        check,
        shrink,
    }
}
