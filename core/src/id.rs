//! Small typed identifiers, so a node id can never be confused with a client id.

use serde::{Deserialize, Serialize};

/// A server in the simulated cluster. Ids are `0..cluster_size`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NodeId(pub u32);

/// A client issuing requests from outside the cluster. Clients never crash.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ClientId(pub u32);

/// Either end of a network link.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Endpoint {
    Node(NodeId),
    Client(ClientId),
}

impl Endpoint {
    /// A unique number per endpoint, used to key random streams.
    /// The low bit separates nodes from clients (ids must stay below 2^31).
    pub(crate) fn code(self) -> u32 {
        match self {
            Endpoint::Node(n) => n.0 << 1,
            Endpoint::Client(c) => (c.0 << 1) | 1,
        }
    }
}

/// Names one client operation, so a node can answer it later.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RequestId {
    pub client: ClientId,
    /// Position of the operation in the scenario; unique within a run.
    pub op: u64,
}

/// Handle for cancelling a timer. Unique per node for the whole run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TimerId(pub u64);
