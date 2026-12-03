//! Evocation core: run a whole simulated cluster in one thread, driven by data
//! derived from a single seed.
//!
//! Reading order: [`time`] -> [`node`] -> [`scenario`] -> [`sim`] -> [`invariant`]
//! -> [`shrink`].

pub mod app;
pub mod disk;
pub mod host;
pub mod id;
pub mod invariant;
pub mod lin;
pub mod net;
pub mod node;
pub mod queue;
pub mod rng;
pub mod scenario;
pub mod shrink;
pub mod sim;
pub mod time;
pub mod trace;

pub use app::{AppSpec, RunReport};
pub use disk::Disk;
pub use id::{ClientId, Endpoint, NodeId, RequestId, TimerId};
pub use invariant::{Invariant, World};
pub use net::NetConfig;
pub use node::{Action, Ctx, Node};
pub use scenario::{ClientOp, Fault, FaultKind, SWARM_COUNTS, Scenario, Swarm, TimedFault};
pub use shrink::{Failure, shrink};
pub use sim::{HistoryEntry, Outcome, Simulation};
pub use time::{Duration, Time};
pub use trace::{DropReason, Entry, Event, Trace};
