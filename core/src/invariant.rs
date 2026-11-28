//! Invariants: properties that must hold after every single event.
//!
//! "Safety" bugs (two leaders, a lost acknowledged write) are moments in time
//! where the cluster is in a bad state. Because the simulator pauses between
//! events, it can look at the whole cluster at each of those moments, which no
//! real deployment can do. The first time an invariant fails, the run stops and
//! the trace up to that point is the bug report.

use crate::disk::Disk;
use crate::id::NodeId;
use crate::node::Node;
use crate::sim::{HistoryEntry, Simulation};
use crate::time::Time;

/// A read-only view of the whole cluster, handed to invariants.
/// Invariants see the truth (true time, every node, every disk); nodes never do.
pub struct World<'a, N: Node> {
    sim: &'a Simulation<N>,
}

impl<'a, N: Node> World<'a, N> {
    pub(crate) fn new(sim: &'a Simulation<N>) -> Self {
        World { sim }
    }

    /// True (not skewed) virtual time.
    pub fn now(&self) -> Time {
        self.sim.now()
    }

    /// Every node id in the cluster, crashed or not.
    pub fn nodes(&self) -> impl Iterator<Item = NodeId> + use<N> {
        (0..self.sim.node_count()).map(NodeId)
    }

    /// The node's state, or `None` while it is crashed.
    pub fn node(&self, id: NodeId) -> Option<&N> {
        self.sim.node(id)
    }

    /// The node's disk. It survives crashes, so this works for a crashed node too.
    pub fn disk(&self, id: NodeId) -> Option<&Disk> {
        self.sim.disk(id)
    }

    /// What clients have asked for and been told so far.
    pub fn history(&self) -> impl Iterator<Item = &'a HistoryEntry<N>> {
        self.sim.history()
    }
}

/// A named property of the cluster.
pub trait Invariant<N: Node> {
    /// Shown in violation reports. Shrinking keeps a failure only if it names
    /// the same invariant, so keep it stable.
    fn name(&self) -> &str;

    /// `Ok` if the property holds in this world; otherwise a message explaining
    /// how it broke. `&mut self` lets an invariant remember earlier worlds
    /// (for example "a term never goes backwards").
    fn check(&mut self, world: &World<N>) -> Result<(), String>;
}
