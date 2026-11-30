//! The event loop that ties everything together.
//!
//! One step: pop the earliest event, jump the clock to it, let one node react,
//! then apply what the node asked for (which pushes new events).

use crate::disk::{Disk, DiskLog};
use crate::id::{Endpoint, NodeId, RequestId, TimerId};
use crate::invariant::{Invariant, World};
use crate::net::{NetConfig, Network};
use crate::node::{Action, Ctx, Node};
use crate::queue::Queue;
use crate::rng::{self, Domain};
use crate::scenario::{Fault, Scenario};
use crate::time::{Clock, Time};
use crate::trace::{DropReason, Entry, Event, Trace, fnv1a};
use rand_chacha::ChaCha8Rng;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;

/// Why a run ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum Outcome {
    /// Reached the deadline, or nothing was left to do.
    Completed,
    /// Hit `max_events`: probably a livelock. Not a pass.
    EventLimit,
    /// An invariant failed; the run stopped at once. A violation is a *finding*.
    Violation {
        invariant: String,
        /// Position of the `Event::Violation` entry in the trace.
        event_index: usize,
        time: Time,
        message: String,
    },
}

/// One client operation as the *client* saw it.
#[derive(Clone, Debug)]
pub struct HistoryEntry<N: Node> {
    pub id: RequestId,
    pub node: NodeId,
    pub invoked: Time,
    pub request: N::Request,
    /// `None` means pending: it may or may not have taken effect.
    pub returned: Option<(Time, N::Response)>,
}

/// What travels over the network.
enum Payload<N: Node> {
    Msg(N::Msg),
    Request(RequestId, N::Request),
    Response(RequestId, N::Response),
}

impl<N: Node> Clone for Payload<N> {
    fn clone(&self) -> Self {
        match self {
            Payload::Msg(m) => Payload::Msg(m.clone()),
            Payload::Request(id, r) => Payload::Request(*id, r.clone()),
            Payload::Response(id, r) => Payload::Response(*id, r.clone()),
        }
    }
}

/// Something scheduled to happen.
enum Pending<N: Node> {
    Start(NodeId),
    /// `arrived` marks a message that already reached a paused node.
    Deliver {
        from: Endpoint,
        to: Endpoint,
        payload: Payload<N>,
        arrived: bool,
    },
    Timer {
        node: NodeId,
        id: TimerId,
        timer: N::Timer,
    },
    /// Index into the scenario's operations.
    ClientOp(usize),
    /// Index into the scenario's faults.
    Fault(usize),
    // The ends of faults:
    Restart(NodeId),
    Resume {
        node: NodeId,
        incarnation: u64,
    },
    Heal(Vec<(Endpoint, Endpoint)>),
    RestoreNet {
        generation: u64,
    },
    /// The end of one `LyingDisk` window.
    HonestDisk(NodeId),
    /// The end of one `SlowNode` window with this factor.
    SlowEnd {
        node: NodeId,
        factor: u32,
    },
}

/// The simulator's bookkeeping for one node.
struct Slot<N: Node> {
    /// `None` while crashed.
    node: Option<N>,
    disk: Disk,
    rng: ChaCha8Rng,
    /// Counts crashes, so each life gets fresh randomness.
    incarnation: u64,
    clock: Clock,
    /// Timers that may still fire.
    armed: std::collections::BTreeSet<TimerId>,
    next_timer: u64,
    paused: bool,
    /// Events that arrived during a pause.
    held: Vec<Pending<N>>,
    peers: Vec<NodeId>,
    /// Trace index of this node's last `Event::State`, or `None` if it has
    /// logged none since its last crash. Only for viewers: it never affects
    /// behaviour. (An index, not a copy, so no state is ever cloned.)
    described: Option<usize>,
    /// Factors of the open `SlowNode` windows. The largest one applies. They
    /// belong to the hardware, so a crash does not close them.
    slow: Vec<u32>,
}

type Factory<N> = Box<dyn Fn(NodeId, &[NodeId]) -> N>;

pub struct Simulation<N: Node> {
    scenario: Scenario<N::Request>,
    factory: Factory<N>,
    now: Time,
    queue: Queue<Pending<N>>,
    slots: Vec<Slot<N>>,
    net: Network,
    /// Bumped by each `SetNet`, so only the latest one restores the base config.
    net_generation: u64,
    history: BTreeMap<u64, HistoryEntry<N>>,
    trace: Trace,
    steps: u64,
    invariants: Vec<Box<dyn Invariant<N>>>,
    /// Set once an invariant fails; the run is over from then on.
    violation: Option<Outcome>,
}

fn json<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).expect("node types must serialize to JSON")
}

impl<N: Node> Simulation<N> {
    /// Set up a cluster. `factory` is called at boot and after every crash.
    pub fn new(
        scenario: Scenario<N::Request>,
        factory: impl Fn(NodeId, &[NodeId]) -> N + 'static,
    ) -> Self {
        let ids: Vec<NodeId> = (0..scenario.nodes).map(NodeId).collect();
        let slots = ids
            .iter()
            .map(|&id| {
                let peers: Vec<NodeId> = ids.iter().copied().filter(|&p| p != id).collect();
                Slot {
                    node: Some(factory(id, &peers)),
                    disk: Disk::default(),
                    rng: rng::stream(scenario.seed, Domain::Node, id.0 as u64, 0),
                    incarnation: 0,
                    clock: Clock::default(),
                    armed: Default::default(),
                    next_timer: 0,
                    paused: false,
                    held: Vec::new(),
                    peers,
                    described: None,
                    slow: Vec::new(),
                }
            })
            .collect();

        // Initial events. Their push order breaks ties at equal times.
        let mut queue = Queue::default();
        for &id in &ids {
            queue.push(Time(0), Pending::Start(id));
        }
        for (i, f) in scenario.faults.iter().enumerate() {
            queue.push(f.at, Pending::Fault(i));
        }
        for (i, op) in scenario.ops.iter().enumerate() {
            queue.push(op.at, Pending::ClientOp(i));
        }

        Simulation {
            net: Network::new(scenario.seed, scenario.net),
            scenario,
            factory: Box::new(factory),
            now: Time(0),
            queue,
            slots,
            net_generation: 0,
            history: BTreeMap::new(),
            trace: Trace::default(),
            steps: 0,
            invariants: Vec::new(),
            violation: None,
        }
    }

    // ----- read-only views (for invariants, tests and viewers) -----

    /// True time. Nodes never see this.
    pub fn now(&self) -> Time {
        self.now
    }
    pub fn node_count(&self) -> u32 {
        self.scenario.nodes
    }
    /// The node, or `None` if it is crashed or does not exist.
    pub fn node(&self, id: NodeId) -> Option<&N> {
        self.slots.get(id.0 as usize)?.node.as_ref()
    }
    pub fn disk(&self, id: NodeId) -> Option<&Disk> {
        self.slots.get(id.0 as usize).map(|s| &s.disk)
    }
    /// Client operations in operation order.
    pub fn history(&self) -> impl Iterator<Item = &HistoryEntry<N>> {
        self.history.values()
    }
    pub fn trace(&self) -> &Trace {
        &self.trace
    }
    /// End the simulation and keep its trace, without copying it.
    pub fn into_trace(self) -> Trace {
        self.trace
    }

    /// Register a property that must hold. It is checked after every event, in
    /// the order invariants were added.
    pub fn add_invariant(&mut self, invariant: impl Invariant<N> + 'static) {
        self.invariants.push(Box::new(invariant));
    }

    // ----- running -----

    /// Run to the end.
    pub fn run(&mut self) -> Outcome {
        loop {
            if let Some(outcome) = self.step() {
                return outcome;
            }
        }
    }

    /// Process one event. `Some` means the run is over.
    pub fn step(&mut self) -> Option<Outcome> {
        if self.violation.is_some() {
            return self.violation.clone(); // the run stays stopped
        }
        if self.steps >= self.scenario.max_events {
            return Some(Outcome::EventLimit);
        }
        let (time, event) = match self.queue.pop() {
            Some((t, e)) if t <= self.scenario.deadline => (t, e),
            _ => return Some(Outcome::Completed),
        };
        self.now = time; // the "time jump": nothing ever sleeps
        self.steps += 1;
        self.handle(event);
        self.violation = self.check_invariants();
        self.violation.clone()
    }

    /// Ask each invariant, in order. The first failure is logged and returned.
    fn check_invariants(&mut self) -> Option<Outcome> {
        // Take the list out so invariants may borrow the whole simulation.
        let mut invariants = std::mem::take(&mut self.invariants);
        let failure = invariants.iter_mut().find_map(|inv| {
            let result = inv.check(&World::new(self));
            result
                .err()
                .map(|message| (inv.name().to_string(), message))
        });
        self.invariants = invariants;

        let (invariant, message) = failure?;
        let event_index = self.trace.entries.len();
        self.log(Event::Violation {
            invariant: invariant.clone(),
            message: message.clone(),
        });
        Some(Outcome::Violation {
            invariant,
            event_index,
            time: self.now,
            message,
        })
    }

    fn log(&mut self, event: Event) {
        self.trace.entries.push(Entry {
            time: self.now,
            event,
        });
    }

    fn handle(&mut self, event: Pending<N>) {
        match event {
            Pending::Start(node) => {
                // A node can be crashed or paused at time 0 only by later events,
                // because starts are queued first.
                self.log(Event::Start { node });
                self.call(node, |n, ctx| n.on_start(ctx));
            }
            Pending::Deliver {
                from,
                to,
                payload,
                arrived,
            } => self.deliver(from, to, payload, arrived),
            Pending::Timer { node, id, timer } => {
                let slot = &mut self.slots[node.0 as usize];
                if !slot.armed.contains(&id) {
                    return; // cancelled, or lost in a crash
                }
                if slot.paused {
                    slot.held.push(Pending::Timer { node, id, timer });
                    return;
                }
                slot.armed.remove(&id);
                self.log(Event::TimerFired { node, id });
                self.call(node, |n, ctx| n.on_timer(ctx, timer));
            }
            Pending::ClientOp(i) => {
                let op = self.scenario.ops[i].clone();
                let id = RequestId {
                    client: op.client,
                    op: i as u64,
                };
                // The client's clock starts now, even if the request gets lost.
                self.history.insert(
                    id.op,
                    HistoryEntry {
                        id,
                        node: op.node,
                        invoked: self.now,
                        request: op.request.clone(),
                        returned: None,
                    },
                );
                self.log(Event::Invoke {
                    id,
                    node: op.node,
                    request: json(&op.request),
                });
                if (op.node.0 as usize) < self.slots.len() {
                    self.transmit(
                        Endpoint::Client(op.client),
                        Endpoint::Node(op.node),
                        Payload::Request(id, op.request),
                    );
                }
            }
            Pending::Fault(i) => {
                let fault = self.scenario.faults[i].fault.clone();
                self.inject(fault);
            }
            Pending::Restart(node) => self.restart(node),
            Pending::Resume { node, incarnation } => {
                let slot = &mut self.slots[node.0 as usize];
                if slot.incarnation != incarnation || !slot.paused {
                    return; // the node crashed during the pause
                }
                slot.paused = false;
                let held = std::mem::take(&mut slot.held);
                self.log(Event::Resume { node });
                for e in held {
                    self.queue.push(self.now, e); // same order as they arrived
                }
            }
            Pending::Heal(links) => {
                self.net.unblock(&links);
                self.log(Event::Heal { links });
            }
            Pending::RestoreNet { generation } => {
                if generation == self.net_generation {
                    self.set_net(self.scenario.net);
                }
            }
            Pending::SlowEnd { node, factor } => {
                let slow = &mut self.slots[node.0 as usize].slow;
                if let Some(at) = slow.iter().position(|&f| f == factor) {
                    slow.remove(at);
                }
                let factor = self.slow_factor(Endpoint::Node(node));
                self.log(Event::SlowEnd { node, factor });
            }
            Pending::HonestDisk(node) => {
                // Windows may overlap: the disk is honest once all have ended.
                let disk = &mut self.slots[node.0 as usize].disk;
                disk.lying -= 1;
                if disk.lying == 0 {
                    self.log(Event::LyingDiskEnd { node });
                }
            }
        }
    }

    fn deliver(&mut self, from: Endpoint, to: Endpoint, payload: Payload<N>, arrived: bool) {
        // Partitions act on arrival; a held message has already arrived.
        if !arrived && self.net.is_blocked(from, to) {
            let reason = DropReason::Partition;
            return self.log(Event::Dropped { from, to, reason });
        }
        let shown = match &payload {
            Payload::Msg(m) => json(m),
            Payload::Request(_, r) => json(r),
            Payload::Response(_, r) => json(r),
        };
        match to {
            // Clients never crash. Only the first answer to an operation counts.
            Endpoint::Client(_) => {
                self.log(Event::Delivered {
                    from,
                    to,
                    payload: shown.clone(),
                });
                let Payload::Response(id, response) = payload else {
                    return;
                };
                if let Some(entry) = self.history.get_mut(&id.op)
                    && entry.returned.is_none()
                {
                    entry.returned = Some((self.now, response));
                    self.log(Event::Return {
                        id,
                        response: shown,
                    });
                }
            }
            Endpoint::Node(node) => {
                let slot = &mut self.slots[node.0 as usize];
                if slot.node.is_none() {
                    let reason = DropReason::DestDown;
                    return self.log(Event::Dropped { from, to, reason });
                }
                if slot.paused {
                    slot.held.push(Pending::Deliver {
                        from,
                        to,
                        payload,
                        arrived: true,
                    });
                    return;
                }
                self.log(Event::Delivered {
                    from,
                    to,
                    payload: shown,
                });
                match (from, payload) {
                    (Endpoint::Node(sender), Payload::Msg(m)) => {
                        self.call(node, |n, ctx| n.on_message(ctx, sender, m));
                    }
                    (_, Payload::Request(id, r)) => {
                        self.call(node, |n, ctx| n.on_request(ctx, id, r));
                    }
                    _ => unreachable!("only messages and requests are sent to nodes"),
                }
            }
        }
    }

    /// How much slower a node's traffic is: the largest factor of its open
    /// `SlowNode` windows, or 1. Clients are never slow.
    fn slow_factor(&self, end: Endpoint) -> u32 {
        match end {
            Endpoint::Node(n) => self.slots[n.0 as usize]
                .slow
                .iter()
                .copied()
                .max()
                .unwrap_or(1),
            Endpoint::Client(_) => 1,
        }
    }

    /// Hand a payload to the network, which schedules zero, one or two arrivals.
    fn transmit(&mut self, from: Endpoint, to: Endpoint, payload: Payload<N>) {
        let mut delays = self.net.route(from, to);
        // A slow endpoint stretches the delays already drawn (no new random
        // draws, so no stream shifts). The slower end sets the pace; loopback
        // stays as it is, like every other network fault.
        let factor = self.slow_factor(from).max(self.slow_factor(to));
        if factor > 1 && from != to {
            for d in &mut delays {
                *d = crate::Duration(d.0.saturating_mul(u64::from(factor)));
            }
        }
        if delays.is_empty() {
            let reason = DropReason::Random;
            return self.log(Event::Dropped { from, to, reason });
        }
        if delays.len() > 1 {
            self.log(Event::Duplicated { from, to });
        }
        for delay in delays {
            self.queue.push(
                self.now + delay,
                Pending::Deliver {
                    from,
                    to,
                    payload: payload.clone(),
                    arrived: false,
                },
            );
        }
    }

    /// Run one handler on a live node, then apply its effects in order.
    fn call(&mut self, id: NodeId, handler: impl FnOnce(&mut N, &mut Ctx<N>)) {
        let slot = &mut self.slots[id.0 as usize];
        let Some(node) = slot.node.as_mut() else {
            return;
        };
        let mut ctx = Ctx {
            id,
            peers: &slot.peers,
            now: slot.clock.local(self.now),
            rng: &mut slot.rng,
            disk: &mut slot.disk,
            next_timer: &mut slot.next_timer,
            actions: Vec::new(),
        };
        handler(node, &mut ctx);
        let actions = ctx.actions;
        let state = node.describe();

        // Disk operations already happened; record them first.
        for entry in std::mem::take(&mut slot.disk.log) {
            self.log(match entry {
                DiskLog::Fsync => Event::Fsync { node: id },
                DiskLog::FsyncLied { unsaved } => Event::FsyncLied { node: id, unsaved },
                DiskLog::Change { op, key, bytes } => Event::DiskChange {
                    node: id,
                    op: op.to_string(),
                    key,
                    len: bytes.len(),
                    digest: fnv1a(&bytes), // so differing contents change the trace
                },
            });
        }

        // The node's new state, if it has one to show and it changed.
        let last = self.slots[id.0 as usize]
            .described
            .map(|i| &self.trace.entries[i].event);
        let changed = !matches!(last, Some(Event::State { state: old, .. }) if *old == state);
        if !state.is_null() && changed {
            self.slots[id.0 as usize].described = Some(self.trace.entries.len());
            self.log(Event::State { node: id, state });
        }

        for action in actions {
            match action {
                Action::Send(to, msg) => {
                    assert!(
                        (to.0 as usize) < self.slots.len(),
                        "send to unknown node {to:?}"
                    );
                    let (from, to) = (Endpoint::Node(id), Endpoint::Node(to));
                    self.log(Event::Sent {
                        from,
                        to,
                        payload: json(&msg),
                    });
                    self.transmit(from, to, Payload::Msg(msg));
                }
                Action::Respond(req, response) => {
                    let (from, to) = (Endpoint::Node(id), Endpoint::Client(req.client));
                    self.log(Event::Sent {
                        from,
                        to,
                        payload: json(&response),
                    });
                    self.transmit(from, to, Payload::Response(req, response));
                }
                Action::SetTimer(timer_id, after, timer) => {
                    let slot = &mut self.slots[id.0 as usize];
                    slot.armed.insert(timer_id);
                    // At least 1 us, so a zero timer cannot freeze virtual time.
                    let wait = slot.clock.to_true(after).max(crate::Duration(1));
                    self.log(Event::TimerSet {
                        node: id,
                        id: timer_id,
                        after,
                        timer: json(&timer),
                    });
                    self.queue.push(
                        self.now + wait,
                        Pending::Timer {
                            node: id,
                            id: timer_id,
                            timer,
                        },
                    );
                }
                Action::CancelTimer(timer_id) => {
                    if self.slots[id.0 as usize].armed.remove(&timer_id) {
                        self.log(Event::TimerCancelled {
                            node: id,
                            id: timer_id,
                        });
                    }
                }
                Action::Note(text) => self.log(Event::Note { node: id, text }),
            }
        }
    }

    // ----- faults -----

    /// Apply one fault. Faults naming unknown nodes are ignored, so a shrinker
    /// may reduce the cluster size safely.
    fn inject(&mut self, fault: Fault) {
        let count = self.slots.len();
        let exists = |n: NodeId| (n.0 as usize) < count;
        match fault {
            Fault::Crash { node, down_for } if exists(node) => {
                if self.slots[node.0 as usize].node.is_some() {
                    self.crash(node);
                    self.queue.push(self.now + down_for, Pending::Restart(node));
                }
            }
            Fault::Amnesia { node, down_for } if exists(node) => {
                if self.slots[node.0 as usize].node.is_some() {
                    // A normal crash first, then the disk goes too.
                    self.crash(node);
                    self.slots[node.0 as usize].disk.wipe();
                    self.log(Event::DiskWiped { node });
                    self.queue.push(self.now + down_for, Pending::Restart(node));
                }
            }
            Fault::DiskSnapshot { node } if exists(node) => {
                self.slots[node.0 as usize].disk.take_snapshot();
                self.log(Event::DiskSnapshot { node });
            }
            Fault::Rollback { node, down_for } if exists(node) => {
                let slot = &self.slots[node.0 as usize];
                if slot.node.is_some() && slot.disk.has_snapshot() {
                    // A normal crash first, then the old state goes back in.
                    self.crash(node);
                    self.slots[node.0 as usize].disk.roll_back();
                    self.log(Event::DiskRolledBack { node });
                    self.queue.push(self.now + down_for, Pending::Restart(node));
                }
            }
            Fault::LyingDisk { node, duration } if exists(node) => {
                // The window belongs to the disk, so it outlasts a crash
                // that happens inside it.
                let slot = &mut self.slots[node.0 as usize];
                if slot.node.is_some() {
                    slot.disk.lying += 1;
                    if slot.disk.lying == 1 {
                        self.log(Event::LyingDiskStart { node });
                    }
                    self.queue
                        .push(self.now + duration, Pending::HonestDisk(node));
                }
            }
            Fault::SlowNode {
                node,
                duration,
                factor,
            } if exists(node) && factor > 0 => {
                self.slots[node.0 as usize].slow.push(factor);
                self.log(Event::SlowStart { node, factor });
                self.queue
                    .push(self.now + duration, Pending::SlowEnd { node, factor });
            }
            Fault::Pause { node, duration } if exists(node) => {
                let slot = &mut self.slots[node.0 as usize];
                if slot.node.is_some() && !slot.paused {
                    slot.paused = true;
                    let incarnation = slot.incarnation;
                    self.log(Event::Pause { node });
                    self.queue
                        .push(self.now + duration, Pending::Resume { node, incarnation });
                }
            }
            Fault::Partition { group, duration } => {
                let mut links = Vec::new();
                for a in (0..count as u32).map(NodeId) {
                    for b in (0..count as u32).map(NodeId) {
                        if group.contains(&a) != group.contains(&b) {
                            links.push((Endpoint::Node(a), Endpoint::Node(b)));
                        }
                    }
                }
                self.cut(links, duration);
            }
            Fault::CutLink { from, to, duration } if exists(from) && exists(to) && from != to => {
                self.cut(vec![(Endpoint::Node(from), Endpoint::Node(to))], duration);
            }
            Fault::ClockSkew {
                node,
                jump_us,
                rate_ppm,
            } if exists(node) => {
                self.slots[node.0 as usize]
                    .clock
                    .skew(self.now, jump_us, rate_ppm);
                self.log(Event::ClockSkew {
                    node,
                    jump_us,
                    rate_ppm,
                });
            }
            Fault::SetNet { config, duration } => {
                self.net_generation += 1;
                self.set_net(config);
                let generation = self.net_generation;
                self.queue
                    .push(self.now + duration, Pending::RestoreNet { generation });
            }
            _ => {} // refers to a node that does not exist
        }
    }

    fn cut(&mut self, links: Vec<(Endpoint, Endpoint)>, duration: crate::Duration) {
        if links.is_empty() {
            return;
        }
        self.net.block(&links);
        self.log(Event::Partition {
            links: links.clone(),
        });
        self.queue.push(self.now + duration, Pending::Heal(links));
    }

    fn set_net(&mut self, config: NetConfig) {
        self.net.config = config;
        self.log(Event::NetChanged { config });
    }

    /// Lose everything volatile: the node, its timers, held events, unsynced writes.
    fn crash(&mut self, id: NodeId) {
        let torn = self.scenario.torn_writes;
        let seed = self.scenario.seed;
        let slot = &mut self.slots[id.0 as usize];
        slot.node = None;
        slot.paused = false;
        slot.armed.clear();
        // Forget the last state, so the restarted node's first one is logged.
        slot.described = None;
        let held = std::mem::take(&mut slot.held);

        let keep = if torn {
            let mut r = rng::stream(seed, Domain::Crash, id.0 as u64, slot.incarnation);
            rng::between(&mut r, 0, slot.disk.pending_len() as u64) as usize
        } else {
            0
        };
        let before = slot.disk.pending_len();
        let lost = slot.disk.crash(keep);
        slot.incarnation += 1;

        self.log(Event::Crash { node: id });
        if before > 0 {
            self.log(Event::CrashLost {
                node: id,
                kept: before - lost,
                lost,
            });
        }
        // Messages waiting in a paused node's buffers die with it.
        for e in held {
            if let Pending::Deliver { from, to, .. } = e {
                let reason = DropReason::DestDown;
                self.log(Event::Dropped { from, to, reason });
            }
        }
    }

    fn restart(&mut self, id: NodeId) {
        let seed = self.scenario.seed;
        let slot = &mut self.slots[id.0 as usize];
        slot.rng = rng::stream(seed, Domain::Node, id.0 as u64, slot.incarnation);
        slot.node = Some((self.factory)(id, &slot.peers));
        self.log(Event::Restart { node: id });
        self.call(id, |n, ctx| n.on_restart(ctx));
    }
}
