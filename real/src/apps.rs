//! What the real runtime knows about each app: how to build its nodes, how
//! to judge a run, and which moment the `holder` nemesis waits for. Only
//! lock-service runs on a real cluster so far; raft-kv comes next
//! (`feat/m9-real-raft`).

use crate::disk;
use crate::node::{self, NodeArgs};
use evocation_core::{Event, NodeId};
use serde::Serialize;
use std::path::Path;

/// Nodes in a real lock-service cluster: coordinator, resource, 3 lockers.
pub const LOCK_SERVICE_NODES: u32 = 5;

/// The cluster size for `app`, after checking that `variant` exists.
pub fn cluster_size(app: &str, variant: &str) -> Result<u32, String> {
    match app {
        "lock-service" => lock_service::node_factory(variant).map(|_| LOCK_SERVICE_NODES),
        "raft-kv" => Err(
            "raft-kv does not run on a real cluster yet (it comes with feat/m9-real-raft)".into(),
        ),
        other => Err(format!("unknown app '{other}' (expected: lock-service)")),
    }
}

/// Run one node process (see `node::run`).
pub fn run_node(args: &NodeArgs) -> Result<(), String> {
    match args.app.as_str() {
        "lock-service" => node::run(args, lock_service::node_factory(&args.variant)?),
        other => Err(format!("app '{other}' does not run on a real cluster")),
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

/// Judge a run from the nodes' disk files in `dir`. For lock-service: the
/// no-stale-write check over the resource's accepted list, which the
/// resource appends to and fsyncs before every reply.
pub fn verdict(app: &str, dir: &Path) -> Result<Verdict, String> {
    match app {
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
