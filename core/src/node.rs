//! The user-facing API: a node is a state machine that receives events and acts
//! only through [`Ctx`]. It never touches a real clock, network or disk.

use crate::disk::Disk;
use crate::id::{NodeId, RequestId, TimerId};
use crate::rng;
use crate::time::{Duration, Time};
use rand_chacha::ChaCha8Rng;
use serde::Serialize;

/// A server in your distributed algorithm.
///
/// A crash drops the value. A restart builds a new one with your factory and
/// calls [`Node::on_restart`], which must recover from `ctx.disk()`.
pub trait Node: Sized {
    /// Node-to-node messages.
    type Msg: Clone + Serialize;
    /// Data carried by a timer.
    type Timer: Clone + Serialize;
    /// Client-to-node requests.
    type Request: Clone + Serialize;
    /// Node-to-client answers.
    type Response: Clone + Serialize;

    fn on_start(&mut self, ctx: &mut Ctx<Self>);
    fn on_restart(&mut self, ctx: &mut Ctx<Self>);
    fn on_message(&mut self, ctx: &mut Ctx<Self>, from: NodeId, msg: Self::Msg);
    fn on_request(&mut self, ctx: &mut Ctx<Self>, id: RequestId, req: Self::Request);
    fn on_timer(&mut self, ctx: &mut Ctx<Self>, timer: Self::Timer);

    /// State to show in the trace viewer. Never used for logic.
    fn describe(&self) -> serde_json::Value {
        serde_json::Value::Null
    }
}

/// An effect requested by a handler, applied afterwards: by the simulator,
/// or by a real runtime through [`crate::host`].
pub enum Action<N: Node> {
    Send(NodeId, N::Msg),
    Respond(RequestId, N::Response),
    SetTimer(TimerId, Duration, N::Timer),
    CancelTimer(TimerId),
    Note(String),
}

/// A node's only window on the world, valid for one handler call.
pub struct Ctx<'a, N: Node> {
    pub(crate) id: NodeId,
    pub(crate) peers: &'a [NodeId],
    pub(crate) now: Time,
    pub(crate) rng: &'a mut ChaCha8Rng,
    pub(crate) disk: &'a mut Disk,
    pub(crate) next_timer: &'a mut u64,
    pub(crate) actions: Vec<Action<N>>,
}

impl<N: Node> Ctx<'_, N> {
    /// This node's id.
    pub fn id(&self) -> NodeId {
        self.id
    }

    /// Every other node in the cluster.
    pub fn peers(&self) -> &[NodeId] {
        self.peers
    }

    /// This node's own clock, which may be wrong. True time is hidden on purpose.
    pub fn now(&self) -> Time {
        self.now
    }

    /// A seeded random value in `range` (end excluded). Panics on an empty range.
    pub fn rand_range(&mut self, range: std::ops::Range<u64>) -> u64 {
        assert!(
            range.start < range.end,
            "rand_range needs a non-empty range"
        );
        rng::between(self.rng, range.start, range.end - 1)
    }

    /// Send a message. It may be delayed, reordered, duplicated or lost.
    pub fn send(&mut self, to: NodeId, msg: N::Msg) {
        self.actions.push(Action::Send(to, msg));
    }

    /// Answer a client request. The answer travels over the network too.
    pub fn respond(&mut self, id: RequestId, response: N::Response) {
        self.actions.push(Action::Respond(id, response));
    }

    /// Fire `timer` after `after` has passed on this node's clock.
    pub fn set_timer(&mut self, after: Duration, timer: N::Timer) -> TimerId {
        let id = TimerId(*self.next_timer);
        *self.next_timer += 1;
        self.actions.push(Action::SetTimer(id, after, timer));
        id
    }

    /// Cancel a timer. Cancelling one that already fired does nothing.
    pub fn cancel_timer(&mut self, id: TimerId) {
        self.actions.push(Action::CancelTimer(id));
    }

    /// This node's disk. Remember to `fsync`.
    pub fn disk(&mut self) -> &mut Disk {
        self.disk
    }

    /// Add a human-readable line to the trace.
    pub fn note(&mut self, text: impl Into<String>) {
        self.actions.push(Action::Note(text.into()));
    }
}
