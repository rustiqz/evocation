//! The driver (`evocation real`): start one process per node (and the client
//! process, for raft-kv), run the nemesis for the set time, stop everything,
//! judge the run, write the record.
//!
//! Cleanup (design 23): nodes and the client start under
//! `setpriv --pdeathsig KILL` where that works, so the kernel kills them,
//! paused or not, if the driver dies. On every exit the driver handles (the
//! end of the run, an error, a panic, SIGINT, SIGTERM or SIGHUP) it kills its
//! processes, removes its network rules and deletes the run directory.

use crate::apps::{self, Verdict};
use crate::client::ClientLine;
use crate::net::{self, Net};
use crate::node::ReportLine;
use crate::ports::Ports;
use crate::rand::SplitMix;
use crate::signals;
use evocation_core::{Event, NodeId};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Which faults the nemesis injects (design 23).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Nemesis {
    /// Pause the lock holder right after its lease check, past its lease.
    pub holder: bool,
    /// Pause a random node (SIGSTOP, then SIGCONT).
    pub pause: bool,
    /// Crash a random node (SIGKILL), then restart it on the same disk.
    pub crash: bool,
    /// Isolate 1 or 2 nodes from the others (iptables; needs sudo).
    pub partition: bool,
    /// Delay and lose traffic into one node (tc netem; needs sudo).
    pub netem: bool,
}

/// The fault kinds, in the order `name` lists them.
const KINDS: [&str; 5] = ["holder", "pause", "crash", "partition", "netem"];

impl Nemesis {
    /// `none`, a comma list of kinds, or a shorthand: `random` is
    /// `pause,crash`, `both` is `holder,pause,crash` and `all` is every
    /// random kind (`pause,crash,partition,netem`).
    pub fn parse(text: &str) -> Result<Nemesis, String> {
        let mut nemesis = Nemesis::default();
        if text == "none" {
            return Ok(nemesis);
        }
        for word in text.split(',') {
            let kinds: &[&str] = match word {
                "random" => &["pause", "crash"],
                "both" => &["holder", "pause", "crash"],
                "all" => &["pause", "crash", "partition", "netem"],
                kind => &[kind][..],
            };
            for kind in kinds {
                *nemesis.flag(kind).ok_or_else(|| {
                    format!(
                        "unknown nemesis '{word}' (expected none, random, both, all, or a \
                         comma list of: {})",
                        KINDS.join(", ")
                    )
                })? = true;
            }
        }
        Ok(nemesis)
    }

    fn flag(&mut self, kind: &str) -> Option<&mut bool> {
        match kind {
            "holder" => Some(&mut self.holder),
            "pause" => Some(&mut self.pause),
            "crash" => Some(&mut self.crash),
            "partition" => Some(&mut self.partition),
            "netem" => Some(&mut self.netem),
            _ => None,
        }
    }

    /// The kinds that are on, as a comma list, or `none`.
    pub fn name(self) -> String {
        let mut copy = self;
        let on: Vec<&str> = KINDS
            .into_iter()
            .filter(|kind| copy.flag(kind).is_some_and(|f| *f))
            .collect();
        if on.is_empty() {
            "none".into()
        } else {
            on.join(",")
        }
    }

    /// Whether some fault needs root (through `sudo -n`).
    pub fn needs_root(self) -> bool {
        self.partition || self.netem
    }
}

/// How long the `holder` nemesis pauses a locker: well past the
/// coordinator's 400 ms hold, so another locker can take the lock and write.
const HOLDER_PAUSE: Duration = Duration::from_millis(1000);
/// Time between the starts of two `holder` pauses.
const HOLDER_GAP: Duration = Duration::from_millis(1500);

pub struct Options {
    pub app: String,
    pub variant: String,
    pub duration: Duration,
    pub nemesis: Nemesis,
    /// Keys the nodes' randomness, the random nemesis and the workload.
    pub seed: u64,
    /// First of the `n * n` ports on 127.0.0.1 (see [`Ports`]), or `None`
    /// to pick free ones.
    pub port: Option<u16>,
    /// The `evocation` binary, which runs `real-node` and `real-client`.
    pub program: PathBuf,
    /// Where the node events go, one JSON line each, or `None` for a file in
    /// the run directory (deleted with it).
    pub events: Option<PathBuf>,
}

/// The run record (R9.5).
#[derive(Serialize)]
pub struct Record {
    pub app: String,
    pub variant: String,
    pub seed: u64,
    pub nodes: u32,
    /// Every link's port, row by row: node `x` accepts from `y` on
    /// `ports[x * nodes + y]`, and from clients on `ports[x * nodes + x]`.
    pub ports: Vec<u16>,
    pub duration_ms: u64,
    pub nemesis: String,
    /// Every fault applied, in order.
    pub faults: Vec<Fault>,
    /// How many events the nodes reported, by type, and where they all are.
    pub events: EventSummary,
    /// The events that are not messages, timers, `State` or `Fsync` (see
    /// [`BULK`]), the first [`MAX_NOTABLE`] of them.
    pub notable: Vec<Entry>,
    /// Notable events past that cap.
    pub notable_omitted: u64,
    /// The last [`TAIL`] events of every type, in the order they came.
    pub tail: Vec<Entry>,
    /// The client process's operations, in invocation order (raft-kv;
    /// empty for lock-service). Times are on the client's clock.
    pub client_ops: Vec<ClientOp>,
    pub verdict: Verdict,
}

#[derive(Serialize)]
pub struct Fault {
    /// Microseconds since the run started, on the driver's clock.
    pub at_us: u64,
    /// "pause", "resume", "crash", "restart", "partition", "heal", "netem"
    /// or "netem-end".
    pub kind: &'static str,
    /// The nodes it hits: one, or the isolated side of a partition.
    pub nodes: Vec<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// One node event as the driver got it.
#[derive(Clone, Serialize)]
pub struct Entry {
    /// Its position among all the run's events: its line in the events file.
    pub n: u64,
    pub at_us: u64,
    pub node: u32,
    pub event: Event,
}

#[derive(Serialize)]
pub struct EventSummary {
    pub total: u64,
    pub by_type: BTreeMap<String, u64>,
    /// The events file, if it outlives the run (`--out`).
    pub file: Option<PathBuf>,
}

/// The event types that make up nearly all of a run (over 99 % of a raft-kv
/// run: messages, timers, state and fsync reports). They go only to the
/// events file and the tail; everything else is notable.
pub const BULK: [&str; 9] = [
    "Sent",
    "Delivered",
    "Dropped",
    "Duplicated",
    "TimerSet",
    "TimerCancelled",
    "TimerFired",
    "State",
    "Fsync",
];
/// At most this many notable events in the record.
pub const MAX_NOTABLE: usize = 5_000;
/// The last this many events of every type are in the record.
pub const TAIL: usize = 100;

/// Where node events go while a run goes on: each one straight to the
/// events file, and only counts, notable events and a short tail in memory.
/// A 60 s raft-kv run reports about 300,000 events: kept in memory they took
/// over a gigabyte.
struct EventLog {
    out: std::io::BufWriter<std::fs::File>,
    path: PathBuf,
    total: u64,
    by_type: BTreeMap<String, u64>,
    notable: Vec<Entry>,
    notable_omitted: u64,
    tail: BTreeMap<String, std::collections::VecDeque<Entry>>,
}

impl EventLog {
    fn create(path: &Path) -> Result<EventLog, String> {
        let file = std::fs::File::create(path)
            .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
        Ok(EventLog {
            out: std::io::BufWriter::new(file),
            path: path.to_path_buf(),
            total: 0,
            by_type: BTreeMap::new(),
            notable: Vec::new(),
            notable_omitted: 0,
            tail: BTreeMap::new(),
        })
    }

    fn push(&mut self, at_us: u64, node: u32, event: Event) -> Result<(), String> {
        let entry = Entry {
            n: self.total,
            at_us,
            node,
            event,
        };
        let line = serde_json::to_value(&entry).map_err(|e| e.to_string())?;
        let kind = line["event"]["type"].as_str().unwrap_or("?").to_string();
        serde_json::to_writer(&mut self.out, &line)
            .map_err(|e| e.to_string())
            .and_then(|()| self.out.write_all(b"\n").map_err(|e| e.to_string()))
            .map_err(|e| format!("cannot write {}: {e}", self.path.display()))?;
        self.total += 1;
        *self.by_type.entry(kind.clone()).or_default() += 1;
        if !BULK.contains(&kind.as_str()) {
            if self.notable.len() < MAX_NOTABLE {
                self.notable.push(entry.clone());
            } else {
                self.notable_omitted += 1;
            }
        }
        let tail = self.tail.entry(kind).or_default();
        if tail.len() == TAIL {
            tail.pop_front();
        }
        tail.push_back(entry);
        Ok(())
    }

    /// Flush the file and give what goes into the record.
    fn finish(mut self, keep: bool) -> Result<(EventSummary, Vec<Entry>, u64, Vec<Entry>), String> {
        self.out
            .flush()
            .map_err(|e| format!("cannot write {}: {e}", self.path.display()))?;
        let mut tail: Vec<Entry> = self.tail.into_values().flatten().collect();
        tail.sort_by_key(|e| e.n);
        let summary = EventSummary {
            total: self.total,
            by_type: self.by_type,
            file: keep.then_some(self.path),
        };
        Ok((summary, self.notable, self.notable_omitted, tail))
    }
}

/// One client operation as the client process saw it.
#[derive(Clone, Debug, Serialize)]
pub struct ClientOp {
    pub op: u64,
    pub client: u32,
    pub node: u32,
    pub invoked_us: u64,
    pub request: Value,
    /// `None`: pending (no answer before the client gave up or the run ended).
    pub returned: Option<Returned>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Returned {
    pub at_us: u64,
    pub response: Value,
}

/// Run the cluster and return its record.
pub fn run(options: &Options) -> Result<Record, String> {
    if net::running_as_root() {
        return Err(
            "evocation real must not run as root: run it as a normal user; \
             the partition and netem faults use `sudo -n` for their iptables and tc \
             commands only (see ops/real-sudoers)"
                .into(),
        );
    }
    let nodes = apps::cluster_size(&options.app, &options.variant)?;
    let count = (nodes * nodes) as u16;
    // Held for the whole run (see `PortBlock`); `--port` is the user's call.
    let mut _block = None;
    let first = match options.port {
        Some(first) => first,
        None => {
            let block = PortBlock::claim(count)?;
            let first = block.first;
            log(format_args!(
                "ports {first}.. (lock file {})",
                block.lock.display()
            ));
            _block = Some(block);
            first
        }
    };
    let ports = Ports::new(
        (0..count)
            .map(|i| {
                first
                    .checked_add(i)
                    .ok_or("--port is too high for the cluster")
            })
            .collect::<Result<_, _>>()?,
    )?;
    signals::install();
    // Declared first, so dropped last: after every process is gone.
    let dir = RunDir::create()?;
    log(format_args!("run directory {}", dir.0.display()));
    let result = run_in(options, &ports, &dir.0);
    match signals::caught() {
        Some(signal) => Err(format!(
            "stopped by {signal}: every process killed, network rules and the run directory removed"
        )),
        None => result,
    }
}

fn run_in(options: &Options, ports: &Ports, dir: &Path) -> Result<Record, String> {
    let events_path = options
        .events
        .clone()
        .unwrap_or_else(|| dir.join("events.jsonl"));
    let mut cluster = Cluster::start(options, ports, dir, EventLog::create(&events_path)?)?;
    cluster.drive()?;
    cluster.stop();
    let faults = std::mem::take(&mut cluster.faults);
    let (events, notable, notable_omitted, tail) = cluster
        .events
        .take()
        .ok_or("no event log")?
        .finish(options.events.is_some())?;
    let client_ops = std::mem::take(&mut cluster.client_ops);
    let verdict = apps::verdict(&options.app, dir, &client_ops)?;
    Ok(Record {
        app: options.app.clone(),
        variant: options.variant.clone(),
        seed: options.seed,
        nodes: ports.nodes(),
        ports: ports.list().to_vec(),
        duration_ms: options.duration.as_millis() as u64,
        nemesis: options.nemesis.name(),
        faults,
        events,
        notable,
        notable_omitted,
        tail,
        client_ops,
        verdict,
    })
}

/// A block of consecutive ports this run has to itself among `evocation
/// real` runs on the machine, claimed with a lock file in the temp directory
/// and released when dropped.
///
/// A port that is free now is not enough: a node binds it a moment later,
/// and a crashed node leaves its ports free until it restarts, so another
/// run could take them. The block is drawn at random outside the kernel's
/// ephemeral range, where the nodes' outgoing connections take their source
/// ports. A lock file whose run is gone (its pid no longer exists, after a
/// SIGKILL) is taken over.
struct PortBlock {
    first: u16,
    lock: PathBuf,
}

impl PortBlock {
    /// Blocks start at multiples of this, so two blocks never overlap.
    const STRIDE: u16 = 64;

    fn claim(count: u16) -> Result<PortBlock, String> {
        assert!(
            count <= Self::STRIDE,
            "a block holds at most {} ports",
            Self::STRIDE
        );
        let (low, high) = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range")
            .ok()
            .and_then(|text| {
                let mut ends = text.split_whitespace().map(|n| n.parse::<u16>().ok());
                Some((ends.next()??, ends.next()??))
            })
            .unwrap_or((32768, 60999));
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        let mut rng = SplitMix::new(nanos, u64::from(std::process::id()));
        // Blocks from port 10240 up to the top of the port space.
        let blocks = (u16::MAX - 10_240) / Self::STRIDE;
        for _ in 0..1000 {
            let first = 10_240 + Self::STRIDE * rng.below(u64::from(blocks)) as u16;
            let last = first + Self::STRIDE - 1;
            if first <= high && low <= last {
                continue; // overlaps the ephemeral range
            }
            let lock = std::env::temp_dir().join(format!("evocation-real-ports-{first}.lock"));
            if !Self::lock(&lock) {
                continue;
            }
            let block = PortBlock { first, lock };
            // Something else may use these ports; then try another block.
            let free = (first..first + count)
                .all(|port| TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok());
            if free {
                return Ok(block);
            }
        }
        Err(format!("cannot find {count} free ports"))
    }

    /// Create the lock file with our pid, or take it over if its run is gone.
    fn lock(path: &Path) -> bool {
        let pid = std::process::id().to_string();
        let create = || {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
                .and_then(|mut file| file.write_all(pid.as_bytes()))
        };
        if create().is_ok() {
            return true;
        }
        let owner = std::fs::read_to_string(path).unwrap_or_default();
        let gone = !owner.is_empty() && !Path::new(&format!("/proc/{}", owner.trim())).exists();
        gone && std::fs::remove_file(path).is_ok() && create().is_ok()
    }
}

impl Drop for PortBlock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.lock);
    }
}

/// A line on stderr for whoever watches the run. Never fails: a closed
/// stderr must not stop the run.
fn log(text: std::fmt::Arguments) {
    let _ = writeln!(std::io::stderr(), "real: {text}");
}

/// A fresh directory for the nodes' disk files, deleted when dropped.
struct RunDir(PathBuf);

impl RunDir {
    fn create() -> Result<RunDir, String> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("evocation-real-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        Ok(RunDir(dir))
    }
}

impl Drop for RunDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// True if `setpriv --pdeathsig` works here (Linux with util-linux 2.33+).
fn have_setpriv() -> bool {
    Command::new("setpriv")
        .args(["--pdeathsig", "KILL", "true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// A node as the driver sees it.
enum Status {
    Up,
    Paused { until: Instant },
    Down { until: Instant },
}

/// What a reader thread passes on: a line from node `id`, or from the client.
enum Line {
    Node(u32, String),
    Client(String),
}

struct Process {
    child: Child,
    /// Held open: a node exits when its stdin closes (the driver is gone).
    _stdin: ChildStdin,
}

/// A network fault in progress: when it ends and whom it hits.
struct NetFault {
    until: Instant,
    nodes: Vec<u32>,
}

struct Cluster<'a> {
    options: &'a Options,
    ports: Ports,
    dir: PathBuf,
    setpriv: bool,
    processes: Vec<Option<Process>>,
    status: Vec<Status>,
    incarnations: Vec<u64>,
    client: Option<(Process, JoinHandle<()>)>,
    net: Option<Net>,
    partition: Option<NetFault>,
    slow: Option<NetFault>,
    lines: Sender<Line>,
    inbox: Receiver<Line>,
    started: Instant,
    rng: SplitMix,
    faults: Vec<Fault>,
    /// `None` once the run is over and the log finished.
    events: Option<EventLog>,
    client_ops: Vec<ClientOp>,
    /// Where each op is in `client_ops`.
    op_index: BTreeMap<u64, usize>,
}

impl<'a> Cluster<'a> {
    fn start(
        options: &'a Options,
        ports: &Ports,
        dir: &Path,
        events: EventLog,
    ) -> Result<Cluster<'a>, String> {
        let nodes = ports.nodes();
        let (lines, inbox) = mpsc::channel();
        let setpriv = have_setpriv();
        if !setpriv {
            log(format_args!(
                "setpriv --pdeathsig is not available: if the driver is killed, \
                 its node processes may outlive it"
            ));
        }
        let net = if options.nemesis.needs_root() {
            Some(Net::setup(
                options.nemesis.partition,
                options.nemesis.netem,
            )?)
        } else {
            None
        };
        let mut cluster = Cluster {
            options,
            ports: ports.clone(),
            dir: dir.to_path_buf(),
            setpriv,
            processes: (0..nodes).map(|_| None).collect(),
            status: (0..nodes).map(|_| Status::Up).collect(),
            incarnations: vec![0; nodes as usize],
            client: None,
            net,
            partition: None,
            slow: None,
            lines,
            inbox,
            started: Instant::now(),
            rng: SplitMix::new(options.seed, 0),
            faults: Vec::new(),
            events: Some(events),
            client_ops: Vec::new(),
            op_index: BTreeMap::new(),
        };
        for id in 0..nodes {
            cluster.spawn(id)?;
        }
        if apps::has_clients(&options.app) {
            cluster.spawn_client()?;
        }
        cluster.started = Instant::now();
        Ok(cluster)
    }

    fn at_us(&self) -> u64 {
        self.started.elapsed().as_micros() as u64
    }

    /// A command for `evocation <sub>`, under setpriv if we can.
    fn command(&self, sub: &str) -> Command {
        let mut command = if self.setpriv {
            let mut c = Command::new("setpriv");
            c.args(["--pdeathsig", "KILL", "--"])
                .arg(&self.options.program);
            c
        } else {
            Command::new(&self.options.program)
        };
        command
            .arg(sub)
            .args(["--app", &self.options.app])
            .args(["--ports", &self.port_list()])
            .args(["--seed", &self.options.seed.to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        command
    }

    fn port_list(&self) -> String {
        let ports: Vec<String> = self.ports.list().iter().map(u16::to_string).collect();
        ports.join(",")
    }

    /// Start a process and a thread that passes its stdout lines on.
    fn launch(
        &self,
        mut command: Command,
        tag: impl Fn(String) -> Line + Send + 'static,
    ) -> Result<(Process, JoinHandle<()>), String> {
        let mut child = command
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", self.options.program.display()))?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let lines = self.lines.clone();
        let reader = thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if lines.send(tag(line)).is_err() {
                    return;
                }
            }
        });
        Ok((
            Process {
                child,
                _stdin: stdin,
            },
            reader,
        ))
    }

    /// Start node `id`'s process at its current incarnation.
    fn spawn(&mut self, id: u32) -> Result<(), String> {
        let mut command = self.command("real-node");
        command
            .args(["--variant", &self.options.variant])
            .args(["--id", &id.to_string()])
            .arg("--disk")
            .arg(apps::disk_path(&self.dir, NodeId(id)))
            .args(["--incarnation", &self.incarnations[id as usize].to_string()]);
        let (process, _) = self.launch(command, move |line| Line::Node(id, line))?;
        log(format_args!(
            "{:8.3} s node {id} started (pid {})",
            self.started.elapsed().as_secs_f64(),
            process.child.id()
        ));
        self.processes[id as usize] = Some(process);
        Ok(())
    }

    fn spawn_client(&mut self) -> Result<(), String> {
        let command = self.command("real-client");
        let (process, reader) = self.launch(command, Line::Client)?;
        log(format_args!("client started (pid {})", process.child.id()));
        self.client = Some((process, reader));
        Ok(())
    }

    fn fault(&mut self, kind: &'static str, nodes: Vec<u32>, detail: Option<String>) {
        let at_us = self.at_us();
        let more = detail.as_ref().map_or(String::new(), |d| format!(" ({d})"));
        log(format_args!(
            "{:8.3} s {kind} {nodes:?}{more}",
            at_us as f64 / 1e6
        ));
        self.faults.push(Fault {
            at_us,
            kind,
            nodes,
            detail,
        });
    }

    fn signal(&self, id: u32, signal: &str) -> Result<(), String> {
        let process = self.processes[id as usize].as_ref().ok_or("no process")?;
        let status = Command::new("kill")
            .arg(format!("-{signal}"))
            .arg(process.child.id().to_string())
            .status()
            .map_err(|e| format!("cannot run kill: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("kill -{signal} failed for node {id}"))
        }
    }

    fn pause(&mut self, id: u32, length: Duration) -> Result<(), String> {
        self.signal(id, "STOP")?;
        self.status[id as usize] = Status::Paused {
            until: Instant::now() + length,
        };
        self.fault("pause", vec![id], None);
        Ok(())
    }

    fn crash(&mut self, id: u32, down: Duration) -> Result<(), String> {
        if let Some(mut process) = self.processes[id as usize].take() {
            let _ = process.child.kill();
            let _ = process.child.wait();
        }
        self.status[id as usize] = Status::Down {
            until: Instant::now() + down,
        };
        self.fault("crash", vec![id], None);
        Ok(())
    }

    /// Cut every link between `isolated` and the other nodes.
    fn partition(&mut self, isolated: Vec<u32>, length: Duration) -> Result<(), String> {
        let others: Vec<u32> = (0..self.ports.nodes())
            .filter(|n| !isolated.contains(n))
            .collect();
        let mut ports = Vec::new();
        for &a in &isolated {
            for &b in &others {
                ports.push(self.ports.link(NodeId(a), NodeId(b)));
                ports.push(self.ports.link(NodeId(b), NodeId(a)));
            }
        }
        self.net.as_mut().ok_or("no network setup")?.cut(&ports)?;
        self.partition = Some(NetFault {
            until: Instant::now() + length,
            nodes: isolated.clone(),
        });
        self.fault(
            "partition",
            isolated,
            Some(format!("cut off from {others:?}")),
        );
        Ok(())
    }

    /// Slow down and lose traffic into `node`, from peers and clients.
    fn slow(&mut self, node: u32, length: Duration) -> Result<(), String> {
        let delay = self.rng.between(20, 100);
        let jitter = delay / 2;
        let loss = self.rng.between(0, 20);
        let ports = self.ports.inbound(NodeId(node));
        self.net
            .as_mut()
            .ok_or("no network setup")?
            .slow(&ports, delay, jitter, loss)?;
        self.slow = Some(NetFault {
            until: Instant::now() + length,
            nodes: vec![node],
        });
        let detail = format!("delay {delay}ms {jitter}ms loss {loss}%");
        self.fault("netem", vec![node], Some(detail));
        Ok(())
    }

    /// Run until the duration is over (or a signal): collect reports, apply
    /// faults. Then stop the client and collect its last lines.
    fn drive(&mut self) -> Result<(), String> {
        let end = self.started + self.options.duration;
        let mut next_random = self.started + self.random_gap();
        let mut last_holder: Option<Instant> = None;
        while Instant::now() < end {
            if signals::caught().is_some() {
                return Err("stopped by a signal".into());
            }
            // Wait for a line, then take every line already waiting (up to
            // a bound), so the nemesis's checks below do not slow the
            // reading down and leave lines piling up in the channel.
            let mut next = match self.inbox.recv_timeout(Duration::from_millis(5)) {
                Ok(line) => Some(line),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return Err("lost every node".into()),
            };
            let mut taken = 0;
            while let Some(line) = next.take() {
                match line {
                    Line::Node(node, line) => self.node_line(node, &line, &mut last_holder)?,
                    Line::Client(line) => self.client_line(&line)?,
                }
                taken += 1;
                if taken < 1000 {
                    next = self.inbox.try_recv().ok();
                }
            }
            self.end_faults()?;
            if Instant::now() >= next_random {
                self.random_fault()?;
                next_random = Instant::now() + self.random_gap();
            }
            self.check_alive()?;
        }
        // Stop the client first: what it had in flight stays pending. Its
        // reader thread ends at the end of its output, so after the join
        // every line it wrote is in the inbox.
        if let Some((mut process, reader)) = self.client.take() {
            let _ = process.child.kill();
            let _ = process.child.wait();
            let _ = reader.join();
        }
        while let Ok(line) = self.inbox.try_recv() {
            if let Line::Client(line) = line {
                self.client_line(&line)?;
            }
        }
        self.end_all_faults()
    }

    /// Take one node report: the `holder` nemesis may pause the node, and
    /// the event goes to the log.
    fn node_line(
        &mut self,
        node: u32,
        line: &str,
        last_holder: &mut Option<Instant>,
    ) -> Result<(), String> {
        let report: ReportLine = serde_json::from_str(line)
            .map_err(|e| format!("node {node} sent a bad report ({e}): {line}"))?;
        let holder_due = last_holder.is_none_or(|t| t.elapsed() >= HOLDER_GAP);
        if self.options.nemesis.holder
            && holder_due
            && !self
                .status
                .iter()
                .any(|s| matches!(s, Status::Paused { .. }))
            && matches!(self.status[node as usize], Status::Up)
            && apps::starts_work(&self.options.app, NodeId(node), &report.event)
        {
            self.pause(node, HOLDER_PAUSE)?;
            *last_holder = Some(Instant::now());
        }
        let at_us = self.at_us();
        self.events
            .as_mut()
            .ok_or("no event log")?
            .push(at_us, node, report.event)
    }

    /// The run is over: end every fault still on, and log it, so the record
    /// shows each one's end. Paused nodes resume, a partition heals, netem
    /// goes. A node that is down stays down: the processes are killed next.
    fn end_all_faults(&mut self) -> Result<(), String> {
        let end = Some("end of run".to_string());
        for id in 0..self.status.len() as u32 {
            if matches!(self.status[id as usize], Status::Paused { .. }) {
                self.signal(id, "CONT")?;
                self.status[id as usize] = Status::Up;
                self.fault("resume", vec![id], end.clone());
            }
        }
        if let Some(cut) = self.partition.take() {
            self.net.as_mut().ok_or("no network setup")?.heal()?;
            self.fault("heal", cut.nodes, end.clone());
        }
        if let Some(slow) = self.slow.take() {
            self.net.as_mut().ok_or("no network setup")?.unslow()?;
            self.fault("netem-end", slow.nodes, end);
        }
        Ok(())
    }

    /// Record one line of the client's history.
    fn client_line(&mut self, line: &str) -> Result<(), String> {
        let parsed: ClientLine = serde_json::from_str(line)
            .map_err(|e| format!("the client sent a bad line ({e}): {line}"))?;
        match parsed {
            ClientLine::Invoke {
                op,
                client,
                node,
                at_us,
                request,
            } => {
                self.op_index.insert(op, self.client_ops.len());
                self.client_ops.push(ClientOp {
                    op,
                    client,
                    node,
                    invoked_us: at_us,
                    request,
                    returned: None,
                });
            }
            ClientLine::Return {
                op,
                at_us,
                response,
            } => {
                let index = *self
                    .op_index
                    .get(&op)
                    .ok_or_else(|| format!("the client answered op {op} it never invoked"))?;
                self.client_ops[index].returned = Some(Returned { at_us, response });
            }
        }
        Ok(())
    }

    /// End every fault whose time is up: resume, restart, heal.
    fn end_faults(&mut self) -> Result<(), String> {
        let now = Instant::now();
        for id in 0..self.status.len() as u32 {
            match self.status[id as usize] {
                Status::Paused { until } if until <= now => {
                    self.signal(id, "CONT")?;
                    self.status[id as usize] = Status::Up;
                    self.fault("resume", vec![id], None);
                }
                Status::Down { until } if until <= now => {
                    self.incarnations[id as usize] += 1;
                    self.spawn(id)?;
                    self.status[id as usize] = Status::Up;
                    self.fault("restart", vec![id], None);
                }
                _ => {}
            }
        }
        if let Some(cut) = self.partition.take_if(|f| f.until <= now) {
            self.net.as_mut().ok_or("no network setup")?.heal()?;
            self.fault("heal", cut.nodes, None);
        }
        if let Some(slow) = self.slow.take_if(|f| f.until <= now) {
            self.net.as_mut().ok_or("no network setup")?.unslow()?;
            self.fault("netem-end", slow.nodes, None);
        }
        Ok(())
    }

    /// Draw one of the enabled random kinds that can happen now, and apply
    /// it: pause a running node for 0.2 to 1.5 s, crash one for 0.2 to 1 s,
    /// isolate 1 or 2 nodes for 0.5 to 2 s, or slow one node's traffic for
    /// 0.5 to 2 s.
    fn random_fault(&mut self) -> Result<(), String> {
        let nemesis = self.options.nemesis;
        let up: Vec<u32> = (0..self.status.len() as u32)
            .filter(|&id| matches!(self.status[id as usize], Status::Up))
            .collect();
        let mut kinds = Vec::new();
        if nemesis.pause && !up.is_empty() {
            kinds.push("pause");
        }
        if nemesis.crash && !up.is_empty() {
            kinds.push("crash");
        }
        if nemesis.partition && self.partition.is_none() {
            kinds.push("partition");
        }
        if nemesis.netem && self.slow.is_none() {
            kinds.push("netem");
        }
        if kinds.is_empty() {
            return Ok(());
        }
        let nodes = self.ports.nodes();
        match kinds[self.rng.below(kinds.len() as u64) as usize] {
            "pause" => {
                let id = up[self.rng.below(up.len() as u64) as usize];
                let length = Duration::from_millis(self.rng.between(200, 1500));
                self.pause(id, length)
            }
            "crash" => {
                let id = up[self.rng.below(up.len() as u64) as usize];
                let down = Duration::from_millis(self.rng.between(200, 1000));
                self.crash(id, down)
            }
            "partition" => {
                // A minority: 1 node, or 2 of 5.
                let size = self
                    .rng
                    .between(1, u64::from(nodes.saturating_sub(1) / 2).max(1));
                let mut all: Vec<u32> = (0..nodes).collect();
                let mut isolated = Vec::new();
                for _ in 0..size {
                    isolated.push(all.remove(self.rng.below(all.len() as u64) as usize));
                }
                isolated.sort_unstable();
                let length = Duration::from_millis(self.rng.between(500, 2000));
                self.partition(isolated, length)
            }
            _ => {
                let node = self.rng.below(u64::from(nodes)) as u32;
                let length = Duration::from_millis(self.rng.between(500, 2000));
                self.slow(node, length)
            }
        }
    }

    fn random_gap(&mut self) -> Duration {
        Duration::from_millis(self.rng.between(500, 2000))
    }

    /// A node or client process that exits by itself is a bug in the runtime
    /// or the app.
    fn check_alive(&mut self) -> Result<(), String> {
        for (id, process) in self.processes.iter_mut().enumerate() {
            if let Some(process) = process
                && let Ok(Some(status)) = process.child.try_wait()
            {
                return Err(format!("node {id} exited on its own ({status})"));
            }
        }
        if let Some((process, _)) = self.client.as_mut()
            && let Ok(Some(status)) = process.child.try_wait()
        {
            return Err(format!("the client exited on its own ({status})"));
        }
        Ok(())
    }

    /// Kill every process (a paused one too) and wait for it, then remove
    /// the network rules.
    fn stop(&mut self) {
        let client = self.client.take().map(|(process, _)| process);
        for process in self
            .processes
            .iter_mut()
            .filter_map(Option::take)
            .chain(client)
        {
            let mut child = process.child;
            let _ = child.kill();
            let _ = child.wait();
        }
        self.net = None;
    }
}

impl Drop for Cluster<'_> {
    /// Never leave processes or network rules behind, even after an error.
    fn drop(&mut self) {
        self.stop();
    }
}
