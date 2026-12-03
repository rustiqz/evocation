//! One node of a real cluster, in its own OS process (`evocation real-node`).
//!
//! Threads:
//! - the main thread runs the event loop: it owns the node, its disk and its
//!   timers, and calls every handler through `core::host`;
//! - one acceptor thread per port (one per peer, one for clients, see
//!   [`Ports`]), and one reader thread per connection, turn frames into
//!   messages and client requests for the event loop;
//! - one sender thread per peer keeps a connection to it and writes frames,
//!   and one writer thread per client connection writes the answers;
//! - a watcher thread exits the process when stdin closes: the driver is gone.
//!
//! Everything the node does is reported to the driver as core trace events,
//! one JSON line each on stdout: `{"node": 2, "event": {...}}`.

use crate::disk;
use crate::frame;
use crate::ports::Ports;
use evocation_core::host::Host;
use evocation_core::{Action, ClientId, Endpoint, Event, Node, NodeId, RequestId, Time, TimerId};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{self, BufWriter, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Instant;

/// What the driver tells a node process on its command line.
#[derive(Clone, Debug)]
pub struct NodeArgs {
    pub app: String,
    pub variant: String,
    pub id: u32,
    /// Every link's port on 127.0.0.1, row by row (see [`Ports`]).
    pub ports: Vec<u16>,
    /// This node's disk file.
    pub disk: PathBuf,
    /// Keys the node's randomness, with `id` and `incarnation`.
    pub seed: u64,
    /// 0 for the first process, then one more per restart.
    pub incarnation: u64,
}

/// One message on the wire.
#[derive(Serialize, Deserialize)]
struct Wire<M> {
    from: u32,
    msg: M,
}

/// A client's request on a client port.
#[derive(Serialize, Deserialize)]
pub struct ClientRequest<R> {
    pub client: u32,
    pub op: u64,
    pub request: R,
}

/// The answer, on the same connection.
#[derive(Serialize, Deserialize)]
pub struct ClientResponse<R> {
    pub op: u64,
    pub response: R,
}

/// What reaches the event loop from the other threads.
enum Input<M, R> {
    Message(NodeId, M),
    /// A client request, with the way back to that client's connection.
    Request(RequestId, R, Sender<Vec<u8>>),
}

/// Run node `args.id` until the process is killed or the driver goes away.
pub fn run<N>(args: &NodeArgs, make: impl Fn(NodeId, &[NodeId]) -> N) -> Result<(), String>
where
    N: Node,
    N::Msg: DeserializeOwned + Send + 'static,
    N::Request: DeserializeOwned + Send + 'static,
    N::Response: Serialize,
{
    let started = Instant::now();
    let id = NodeId(args.id);
    let ports = Ports::new(args.ports.clone())?;
    let count = ports.nodes();
    if args.id >= count {
        return Err(format!(
            "node {} does not exist in a {count}-node cluster",
            args.id
        ));
    }
    let peers: Vec<NodeId> = (0..count).map(NodeId).filter(|&p| p != id).collect();

    // The driver closing our stdin means it is gone: so are we.
    thread::spawn(|| {
        let _ = io::copy(&mut io::stdin(), &mut io::sink());
        std::process::exit(0);
    });

    let (tx, rx) = mpsc::channel();
    for from in 0..count {
        let listener = bind(ports.link(id, NodeId(from)))?;
        let accept_tx = tx.clone();
        if from == args.id {
            thread::spawn(move || accept(listener, accept_tx, client_loop));
        } else {
            let peer = NodeId(from);
            thread::spawn(move || accept(listener, accept_tx, move |s, tx| peer_loop(s, peer, tx)));
        }
    }
    let senders: BTreeMap<NodeId, Sender<Vec<u8>>> = peers
        .iter()
        .map(|&peer| {
            let (frames, queue) = mpsc::channel();
            let port = ports.link(peer, id);
            thread::spawn(move || send_loop(port, queue));
            (peer, frames)
        })
        .collect();

    let restart = args.incarnation > 0;
    let mut disk = if restart {
        disk::load(&args.disk).map_err(|e| format!("cannot read {}: {e}", args.disk.display()))?
    } else {
        evocation_core::Disk::default()
    };
    let mut node = make(id, &peers);
    let mut runner = Runner {
        id,
        host: Host::new(id, peers.clone(), args.seed, args.incarnation),
        started,
        timers: Timers::default(),
        senders,
        clients: BTreeMap::new(),
        own: tx,
        report: Report::new(id),
        disk_path: args.disk.clone(),
        last_state: None,
    };
    runner.report.event(if restart {
        Event::Restart { node: id }
    } else {
        Event::Start { node: id }
    });
    runner.call(&mut disk, &mut node, |n, ctx| {
        if restart {
            n.on_restart(ctx)
        } else {
            n.on_start(ctx)
        }
    })?;
    runner.event_loop(&mut disk, &mut node, rx)
}

/// The event loop's state, apart from the node and its disk.
struct Runner<N: Node> {
    id: NodeId,
    host: Host,
    started: Instant,
    timers: Timers<N::Timer>,
    senders: BTreeMap<NodeId, Sender<Vec<u8>>>,
    /// The connection each client last sent a request on: answers go there.
    clients: BTreeMap<ClientId, Sender<Vec<u8>>>,
    /// For messages a node sends to itself.
    own: Sender<Input<N::Msg, N::Request>>,
    report: Report,
    disk_path: PathBuf,
    /// The last `describe()` reported, so `State` is sent only on change.
    last_state: Option<serde_json::Value>,
}

impl<N: Node> Runner<N>
where
    N::Response: Serialize,
{
    /// Local time: the monotonic clock since this process started.
    fn now(&self) -> Time {
        Time(self.started.elapsed().as_micros() as u64)
    }

    fn event_loop(
        &mut self,
        disk: &mut evocation_core::Disk,
        node: &mut N,
        rx: Receiver<Input<N::Msg, N::Request>>,
    ) -> Result<(), String> {
        loop {
            // Fire every timer that is due, oldest first.
            while let Some((timer_id, timer)) = self.timers.pop_due(self.now()) {
                self.report.event(Event::TimerFired {
                    node: self.id,
                    id: timer_id,
                });
                self.call(disk, node, |n, ctx| n.on_timer(ctx, timer))?;
            }
            let wait = match self.timers.next_deadline() {
                Some(at) => std::time::Duration::from_micros(at.0.saturating_sub(self.now().0)),
                None => std::time::Duration::from_secs(1),
            };
            match rx.recv_timeout(wait) {
                Ok(Input::Message(from, msg)) => {
                    self.report.event(Event::Delivered {
                        from: Endpoint::Node(from),
                        to: Endpoint::Node(self.id),
                        payload: to_value(&msg),
                    });
                    self.call(disk, node, |n, ctx| n.on_message(ctx, from, msg))?;
                }
                Ok(Input::Request(id, request, reply)) => {
                    self.report.event(Event::Delivered {
                        from: Endpoint::Client(id.client),
                        to: Endpoint::Node(self.id),
                        payload: serde_json::json!({ "op": id.op, "request": to_value(&request) }),
                    });
                    self.clients.insert(id.client, reply);
                    self.call(disk, node, |n, ctx| n.on_request(ctx, id, request))?;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("the message channel closed".into());
                }
            }
        }
    }

    /// Run one handler, make its disk writes durable if it fsynced, then
    /// apply its actions: an accepted write is on disk before the reply.
    fn call(
        &mut self,
        disk: &mut evocation_core::Disk,
        node: &mut N,
        handler: impl FnOnce(&mut N, &mut evocation_core::Ctx<N>),
    ) -> Result<(), String> {
        let now = self.now();
        let out = self.host.call(now, disk, node, handler);
        if out.fsynced {
            disk::save(&self.disk_path, disk)
                .map_err(|e| format!("cannot write {}: {e}", self.disk_path.display()))?;
            self.report.event(Event::Fsync { node: self.id });
        }
        for action in out.actions {
            self.apply(now, action);
        }
        let state = node.describe();
        if self.last_state.as_ref() != Some(&state) {
            self.report.event(Event::State {
                node: self.id,
                state: state.clone(),
            });
            self.last_state = Some(state);
        }
        Ok(())
    }

    fn apply(&mut self, now: Time, action: Action<N>) {
        match action {
            Action::Send(to, msg) => {
                self.report.event(Event::Sent {
                    from: Endpoint::Node(self.id),
                    to: Endpoint::Node(to),
                    payload: to_value(&msg),
                });
                if to == self.id {
                    let _ = self.own.send(Input::Message(to, msg));
                } else if let Some(sender) = self.senders.get(&to) {
                    let wire = Wire {
                        from: self.id.0,
                        msg,
                    };
                    if let Ok(body) = serde_json::to_vec(&wire) {
                        let _ = sender.send(body);
                    }
                }
                // A node that does not exist: dropped, as the simulator does.
            }
            Action::Respond(id, response) => {
                let answer = ClientResponse {
                    op: id.op,
                    response,
                };
                self.report.event(Event::Sent {
                    from: Endpoint::Node(self.id),
                    to: Endpoint::Client(id.client),
                    payload: to_value(&answer),
                });
                // A client that hung up gets nothing, as after a crash.
                if let (Some(reply), Ok(body)) =
                    (self.clients.get(&id.client), serde_json::to_vec(&answer))
                {
                    let _ = reply.send(body);
                }
            }
            Action::SetTimer(id, after, timer) => {
                self.report.event(Event::TimerSet {
                    node: self.id,
                    id,
                    after,
                    timer: to_value(&timer),
                });
                self.timers.set(id, now + after, timer);
            }
            Action::CancelTimer(id) => {
                if self.timers.cancel(id) {
                    self.report
                        .event(Event::TimerCancelled { node: self.id, id });
                }
            }
            Action::Note(text) => self.report.event(Event::Note {
                node: self.id,
                text,
            }),
        }
    }
}

fn to_value(value: &impl Serialize) -> serde_json::Value {
    serde_json::to_value(value).unwrap_or(serde_json::Value::Null)
}

// ----- timers -----

/// Pending timers, by deadline then id (ids grow, so ties fire in set order).
struct Timers<T> {
    by_deadline: BTreeMap<(Time, TimerId), T>,
    deadline_of: BTreeMap<TimerId, Time>,
}

impl<T> Default for Timers<T> {
    fn default() -> Self {
        Timers {
            by_deadline: BTreeMap::new(),
            deadline_of: BTreeMap::new(),
        }
    }
}

impl<T> Timers<T> {
    fn set(&mut self, id: TimerId, at: Time, timer: T) {
        self.by_deadline.insert((at, id), timer);
        self.deadline_of.insert(id, at);
    }

    /// True if the timer was still pending.
    fn cancel(&mut self, id: TimerId) -> bool {
        match self.deadline_of.remove(&id) {
            Some(at) => self.by_deadline.remove(&(at, id)).is_some(),
            None => false,
        }
    }

    fn next_deadline(&self) -> Option<Time> {
        self.by_deadline.keys().next().map(|&(at, _)| at)
    }

    fn pop_due(&mut self, now: Time) -> Option<(TimerId, T)> {
        let (&(at, id), _) = self.by_deadline.iter().next()?;
        if at > now {
            return None;
        }
        self.deadline_of.remove(&id);
        self.by_deadline.remove(&(at, id)).map(|timer| (id, timer))
    }
}

// ----- network -----

/// Bind our port. A restarted process may find it briefly still in use.
fn bind(port: u16) -> Result<TcpListener, String> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut last = None;
    for _ in 0..50 {
        match TcpListener::bind(addr) {
            Ok(listener) => return Ok(listener),
            Err(e) => last = Some(e),
        }
        thread::sleep(std::time::Duration::from_millis(50));
    }
    Err(format!(
        "cannot listen on {addr}: {}",
        last.map_or_else(String::new, |e| e.to_string())
    ))
}

/// Take connections on one port, each read by its own thread with `serve`.
fn accept<M: Send + 'static, R: Send + 'static>(
    listener: TcpListener,
    tx: Sender<Input<M, R>>,
    serve: impl Fn(TcpStream, Sender<Input<M, R>>) + Clone + Send + 'static,
) {
    for stream in listener.incoming().flatten() {
        let tx = tx.clone();
        let serve = serve.clone();
        thread::spawn(move || serve(stream, tx));
    }
}

/// Frames from peer `peer` until it hangs up. A frame that does not parse,
/// or claims to come from another node, ends the connection: whoever is
/// there is not that peer speaking our protocol.
fn peer_loop<M: DeserializeOwned, R>(mut stream: TcpStream, peer: NodeId, tx: Sender<Input<M, R>>) {
    while let Ok(Some(body)) = frame::read(&mut stream) {
        let Ok(wire) = serde_json::from_slice::<Wire<M>>(&body) else {
            return;
        };
        if wire.from != peer.0 || tx.send(Input::Message(peer, wire.msg)).is_err() {
            return;
        }
    }
}

/// Requests from one client connection until it hangs up; a writer thread
/// sends the answers back on the same connection.
fn client_loop<M, R: DeserializeOwned>(mut stream: TcpStream, tx: Sender<Input<M, R>>) {
    let Ok(mut out) = stream.try_clone() else {
        return;
    };
    let _ = out.set_nodelay(true);
    let (reply, answers) = mpsc::channel::<Vec<u8>>();
    thread::spawn(move || {
        for body in answers {
            if frame::write(&mut out, &body).is_err() {
                return;
            }
        }
    });
    while let Ok(Some(body)) = frame::read(&mut stream) {
        let Ok(req) = serde_json::from_slice::<ClientRequest<R>>(&body) else {
            return;
        };
        let id = RequestId {
            client: ClientId(req.client),
            op: req.op,
        };
        if tx
            .send(Input::Request(id, req.request, reply.clone()))
            .is_err()
        {
            return;
        }
    }
}

/// Keep one connection to a peer and write every frame to it. If the peer
/// cannot be reached, the frame is dropped (the network may lose messages),
/// and the next attempt waits a little longer: 10 ms, doubling up to 500 ms.
fn send_loop(port: u16, queue: Receiver<Vec<u8>>) {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream: Option<TcpStream> = None;
    let mut backoff = std::time::Duration::from_millis(10);
    let mut next_try = Instant::now();
    for body in queue {
        if stream.is_none() && Instant::now() >= next_try {
            match TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(200)) {
                Ok(s) => {
                    let _ = s.set_nodelay(true);
                    stream = Some(s);
                    backoff = std::time::Duration::from_millis(10);
                }
                Err(_) => {
                    next_try = Instant::now() + backoff;
                    backoff = (backoff * 2).min(std::time::Duration::from_millis(500));
                }
            }
        }
        if let Some(s) = stream.as_mut()
            && frame::write(s, &body).is_err()
        {
            stream = None; // reconnect for the next frame
        }
    }
}

// ----- reports to the driver -----

/// The node's report line: `{"node": id, "event": ...}`.
#[derive(Serialize, Deserialize)]
pub struct ReportLine {
    pub node: u32,
    pub event: Event,
}

struct Report {
    id: NodeId,
    out: BufWriter<io::Stdout>,
}

impl Report {
    fn new(id: NodeId) -> Self {
        Report {
            id,
            out: BufWriter::new(io::stdout()),
        }
    }

    /// One line per event. If the driver stopped reading, exit: nobody is
    /// watching this node any more.
    fn event(&mut self, event: Event) {
        let line = ReportLine {
            node: self.id.0,
            event,
        };
        let ok = serde_json::to_writer(&mut self.out, &line).is_ok()
            && self.out.write_all(b"\n").is_ok()
            && self.out.flush().is_ok();
        if !ok {
            std::process::exit(0);
        }
    }
}
