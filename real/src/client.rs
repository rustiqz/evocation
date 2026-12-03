//! The client process of a real raft-kv cluster (`evocation real-client`,
//! R9.3).
//!
//! Four clients, one thread each, send `Get`, `Put` and `Cas` requests to
//! the nodes' client ports, one operation at a time with 20 to 100 ms in
//! between, as the simulator's clients do. A client sends to the leader it
//! last heard of (from a `NotLeader` hint, or the node that last answered),
//! else to a random node. It waits 1 s for an answer, then gives up: the
//! operation stays pending, since it may still take effect.
//!
//! Before each send it prints an `invoke` line, and when an answer arrives a
//! `return` line, both timed by this process's monotonic clock: that is the
//! history the linearizability check judges. The driver reads them; this
//! process runs until the driver closes its stdin or kills it.

use crate::frame;
use crate::node::{ClientRequest, ClientResponse};
use crate::ports::Ports;
use crate::rand::SplitMix;
use evocation_core::NodeId;
use raft_kv::{Request, Response};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Clients, each with one operation in flight at most.
const CLIENTS: u32 = 4;
/// A few keys, so operations collide.
const KEYS: [&str; 3] = ["a", "b", "c"];
/// A `Cas` expects one of this many most recent values written to its key.
const CAS_LOOKBACK: u64 = 3;
/// Time between one answer (or give-up) and the next request, in ms.
const THINK_MS: (u64, u64) = (20, 100);
/// How long a client waits for an answer.
const TIMEOUT: Duration = Duration::from_secs(1);

/// What the driver tells the client process on its command line.
#[derive(Clone, Debug)]
pub struct ClientArgs {
    pub app: String,
    /// The nodes' ports, as for a node (see [`Ports`]).
    pub ports: Vec<u16>,
    /// Keys the workload.
    pub seed: u64,
}

/// One line of the client's output.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ClientLine {
    /// About to send `request` to `node`.
    Invoke {
        op: u64,
        client: u32,
        node: u32,
        at_us: u64,
        request: Value,
    },
    /// The answer to `op` arrived.
    Return {
        op: u64,
        at_us: u64,
        response: Value,
    },
}

/// What the clients share: operation numbers and the values written so far
/// (a `Cas` expects one of them), and the output.
struct Shared {
    next_op: u64,
    written: BTreeMap<String, Vec<String>>,
}

/// Run the clients until stdin closes.
pub fn run(args: &ClientArgs) -> Result<(), String> {
    let ports = Ports::new(args.ports.clone())?;
    let started = Instant::now();
    let shared = Arc::new(Mutex::new(Shared {
        next_op: 0,
        written: BTreeMap::new(),
    }));
    for client in 0..CLIENTS {
        let ports = ports.clone();
        let shared = Arc::clone(&shared);
        let mut rng = SplitMix::new(args.seed, u64::from(client) + 1);
        thread::spawn(move || {
            Client {
                id: client,
                ports,
                started,
                connections: BTreeMap::new(),
                leader: None,
            }
            .run(&mut rng, &shared)
        });
    }
    // The driver closing our stdin means it is gone: so are we.
    let _ = io::copy(&mut io::stdin(), &mut io::sink());
    Ok(())
}

struct Client {
    id: u32,
    ports: Ports,
    started: Instant,
    connections: BTreeMap<u32, TcpStream>,
    leader: Option<u32>,
}

impl Client {
    fn at_us(&self) -> u64 {
        self.started.elapsed().as_micros() as u64
    }

    fn run(&mut self, rng: &mut SplitMix, shared: &Mutex<Shared>) {
        loop {
            let node = match self.leader {
                Some(leader) => leader,
                None => rng.below(u64::from(self.ports.nodes())) as u32,
            };
            let (op, request) = self.invoke(rng, shared, node);
            match self.ask(node, op, &request) {
                Some(response) => {
                    print(&ClientLine::Return {
                        op,
                        at_us: self.at_us(),
                        response: serde_json::to_value(&response).unwrap_or(Value::Null),
                    });
                    self.leader = match response {
                        Response::NotLeader { hint } => hint.map(|n| n.0),
                        _ => Some(node),
                    };
                }
                // No answer: pending. Try someone else next time.
                None => self.leader = None,
            }
            thread::sleep(Duration::from_millis(rng.between(THINK_MS.0, THINK_MS.1)));
        }
    }

    /// Draw the next operation and print its invoke line, both under the
    /// shared lock, so the lines come in operation order. The line goes out
    /// before the request: the operation cannot take effect before its
    /// recorded invocation.
    fn invoke(&self, rng: &mut SplitMix, shared: &Mutex<Shared>, node: u32) -> (u64, Request) {
        let mut shared = shared.lock().unwrap_or_else(|e| e.into_inner());
        let (op, request) = next_request(rng, &mut shared);
        print(&ClientLine::Invoke {
            op,
            client: self.id,
            node,
            at_us: self.at_us(),
            request: serde_json::to_value(&request).unwrap_or(Value::Null),
        });
        (op, request)
    }

    /// Send one request to `node` and wait for its answer, up to [`TIMEOUT`].
    /// Answers to older operations (given up on) are skipped. Any error
    /// drops the connection; the next request opens a new one.
    fn ask(&mut self, node: u32, op: u64, request: &Request) -> Option<Response> {
        let deadline = Instant::now() + TIMEOUT;
        let result = self.exchange(node, op, request, deadline);
        if result.is_none() {
            self.connections.remove(&node);
        }
        result
    }

    fn exchange(
        &mut self,
        node: u32,
        op: u64,
        request: &Request,
        deadline: Instant,
    ) -> Option<Response> {
        if !self.connections.contains_key(&node) {
            let port = self.ports.client(NodeId(node));
            let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
            let stream = TcpStream::connect_timeout(&addr, Duration::from_millis(200)).ok()?;
            let _ = stream.set_nodelay(true);
            self.connections.insert(node, stream);
        }
        let stream = self.connections.get_mut(&node)?;
        let body = serde_json::to_vec(&ClientRequest {
            client: self.id,
            op,
            request,
        })
        .ok()?;
        frame::write(stream, &body).ok()?;
        loop {
            let left = deadline.checked_duration_since(Instant::now())?;
            stream
                .set_read_timeout(Some(left.max(Duration::from_millis(1))))
                .ok()?;
            let body = frame::read(stream).ok()??;
            let answer: ClientResponse<Response> = serde_json::from_slice(&body).ok()?;
            if answer.op == op {
                return Some(answer.response);
            }
        }
    }
}

/// The next operation: its number and request, drawn as the simulator
/// draws its scenario's operations (values `v<op>`, a `Cas` expecting one
/// of the last few values written to its key, or absence).
fn next_request(rng: &mut SplitMix, shared: &mut Shared) -> (u64, Request) {
    let op = shared.next_op;
    shared.next_op += 1;
    let key = KEYS[rng.below(KEYS.len() as u64) as usize].to_string();
    let value = format!("v{op}");
    let history = shared.written.entry(key.clone()).or_default();
    let request = match rng.below(3) {
        0 => Request::Get { key },
        1 => {
            history.push(value.clone());
            Request::Put { key, value }
        }
        _ => {
            let back = rng.between(1, CAS_LOOKBACK.min(history.len() as u64).max(1));
            let expected = history
                .len()
                .checked_sub(back as usize)
                .map(|j| history[j].clone());
            history.push(value.clone());
            Request::Cas {
                key,
                expected,
                new: value,
            }
        }
    };
    (op, request)
}

/// One line on stdout. If the driver stopped reading, exit.
fn print(line: &ClientLine) {
    let Ok(text) = serde_json::to_string(line) else {
        return;
    };
    let mut out = io::stdout().lock();
    if writeln!(out, "{text}").and_then(|()| out.flush()).is_err() {
        std::process::exit(0);
    }
}
