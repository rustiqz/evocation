//! What the real runtime knows about each app: how to build its nodes,
//! whether it has a client process, how to judge a run, and which moment the
//! `holder` nemesis waits for.

use crate::client::{self, ClientArgs};
use crate::disk;
use crate::driver::ClientOp;
use crate::node::{self, NodeArgs};
use evocation_core::lin::Operation;
use evocation_core::{Event, NodeId, Time};
use serde::Serialize;
use std::path::Path;

/// Nodes in a real lock-service cluster: coordinator, resource, 3 lockers.
pub const LOCK_SERVICE_NODES: u32 = 5;
/// Servers in a real raft-kv cluster, as in the simulator.
pub const RAFT_KV_NODES: u32 = 5;
/// The raft-kv variants whose bug is in the servers' code. The others
/// (amnesia, lying-fsync, rollback) break the environment, which only the
/// simulator does.
const RAFT_KV_VARIANTS: [&str; 4] = ["correct", "stale-reads", "figure-8", "lease-reads"];

/// The cluster size for `app`, after checking that `variant` exists.
pub fn cluster_size(app: &str, variant: &str) -> Result<u32, String> {
    match app {
        "lock-service" => lock_service::node_factory(variant).map(|_| LOCK_SERVICE_NODES),
        "raft-kv" => {
            let _check_variant = raft_kv::node_factory(variant)?;
            if RAFT_KV_VARIANTS.contains(&variant) {
                Ok(RAFT_KV_NODES)
            } else {
                Err(format!(
                    "raft-kv variant '{variant}' breaks the environment, which only the \
                     simulator does; on a real cluster use one of: {}",
                    RAFT_KV_VARIANTS.join(", ")
                ))
            }
        }
        other => Err(format!(
            "unknown app '{other}' (expected: lock-service, raft-kv)"
        )),
    }
}

/// The nemesis when `--nemesis` is not given: lock-service's lease bug needs
/// the `holder` pause; raft-kv gets the random faults that need no root.
pub fn default_nemesis(app: &str) -> &'static str {
    match app {
        "lock-service" => "both",
        _ => "random",
    }
}

/// Whether the app's workload comes from a client process (raft-kv) or from
/// its own nodes (lock-service's lockers).
pub fn has_clients(app: &str) -> bool {
    app == "raft-kv"
}

/// Run one node process (see `node::run`).
pub fn run_node(args: &NodeArgs) -> Result<(), String> {
    match args.app.as_str() {
        "lock-service" => node::run(args, lock_service::node_factory(&args.variant)?),
        "raft-kv" => node::run(args, raft_kv::node_factory(&args.variant)?),
        other => Err(format!("app '{other}' does not run on a real cluster")),
    }
}

/// Run the client process (see `client::run`).
pub fn run_client(args: &ClientArgs) -> Result<(), String> {
    match args.app.as_str() {
        "raft-kv" => client::run(args),
        other => Err(format!("app '{other}' has no client process")),
    }
}

/// The verdict of a finished run, from the app's own check.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Verdict {
    /// True if the property held.
    pub ok: bool,
    pub invariant: String,
    pub message: String,
}

/// Judge a run. For lock-service: the no-stale-write check over the
/// resource's accepted list in its disk file in `dir`, which the resource
/// appends to and fsyncs before every reply. For raft-kv: the
/// linearizability check over the client process's history.
pub fn verdict(app: &str, dir: &Path, client_ops: &[ClientOp]) -> Result<Verdict, String> {
    match app {
        "raft-kv" => raft_kv_verdict(client_ops),
        "lock-service" => {
            let path = disk_path(dir, lock_service::RESOURCE);
            let disk =
                disk::load(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            let mut check = lock_service::StaleWriteCheck::default();
            let invariant = "no-stale-write".to_string();
            Ok(match check.observe(&disk) {
                Ok(()) => Verdict {
                    ok: true,
                    invariant,
                    message: format!("{} accepted writes, all in token order", check.accepted()),
                },
                Err(message) => Verdict {
                    ok: false,
                    invariant,
                    message,
                },
            })
        }
        other => Err(format!("app '{other}' does not run on a real cluster")),
    }
}

fn raft_kv_verdict(client_ops: &[ClientOp]) -> Result<Verdict, String> {
    let mut ops = Vec::with_capacity(client_ops.len());
    for op in client_ops {
        let request: raft_kv::Request = serde_json::from_value(op.request.clone())
            .map_err(|e| format!("op {}: bad request from the client: {e}", op.op))?;
        let returned = match &op.returned {
            Some(r) => Some((
                Time(r.at_us),
                serde_json::from_value::<raft_kv::Response>(r.response.clone())
                    .map_err(|e| format!("op {}: bad response from the client: {e}", op.op))?,
            )),
            None => None,
        };
        let invoked = Time(op.invoked_us);
        ops.push((
            op.op,
            Operation {
                invoked,
                request,
                returned,
            },
        ));
    }
    let answered = ops.iter().filter(|(_, o)| o.returned.is_some()).count();
    let not_leader = ops
        .iter()
        .filter(|(_, o)| matches!(o.returned, Some((_, raft_kv::Response::NotLeader { .. }))))
        .count();
    let summary = format!(
        "{} operations: {} answered ({not_leader} of them NotLeader), {} pending",
        ops.len(),
        answered,
        ops.len() - answered
    );
    Ok(match raft_kv::linearizability::check_real(ops) {
        Ok(()) => Verdict {
            ok: true,
            invariant: raft_kv::linearizability::LINEARIZABILITY.to_string(),
            message: format!("{summary}; linearizable"),
        },
        Err((invariant, message)) => Verdict {
            ok: false,
            invariant: invariant.to_string(),
            message: format!("{summary}; {message}"),
        },
    })
}

/// The `holder` nemesis waits for this: node `node` has just passed its
/// lease check and started work. For lock-service, a locker set its `Work`
/// timer; a pause now outlasts the lease while the write is still to come.
pub fn starts_work(app: &str, node: NodeId, event: &Event) -> bool {
    match (app, event) {
        ("lock-service", Event::TimerSet { timer, .. }) => {
            node.0 >= 2 && timer.get("Work").is_some()
        }
        _ => false,
    }
}

/// Node `id`'s disk file in the run's directory.
pub fn disk_path(dir: &Path, id: NodeId) -> std::path::PathBuf {
    dir.join(format!("node-{}.json", id.0))
}
