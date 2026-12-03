//! The driver (`evocation real`): start one process per node, run the
//! nemesis for the set time, stop everything, judge the run, write the record.

use crate::apps::{self, Verdict};
use crate::node::ReportLine;
use evocation_core::{Event, NodeId};
use serde::Serialize;
use std::io::{BufRead, BufReader};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

/// Which faults the nemesis injects (design 23).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nemesis {
    /// No faults.
    None,
    /// Pause the lock holder right after its lease check, past its lease.
    Holder,
    /// Pause or crash a random node every 0.5 to 2 s.
    Random,
    /// `Holder` and `Random` together.
    Both,
}

impl Nemesis {
    pub fn parse(text: &str) -> Result<Nemesis, String> {
        match text {
            "none" => Ok(Nemesis::None),
            "holder" => Ok(Nemesis::Holder),
            "random" => Ok(Nemesis::Random),
            "both" => Ok(Nemesis::Both),
            other => Err(format!(
                "unknown nemesis '{other}' (expected: none, holder, random, both)"
            )),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Nemesis::None => "none",
            Nemesis::Holder => "holder",
            Nemesis::Random => "random",
            Nemesis::Both => "both",
        }
    }

    fn holder(self) -> bool {
        matches!(self, Nemesis::Holder | Nemesis::Both)
    }

    fn random(self) -> bool {
        matches!(self, Nemesis::Random | Nemesis::Both)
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
    /// Keys the nodes' randomness and the random nemesis.
    pub seed: u64,
    /// First of the nodes' ports on 127.0.0.1 (node i gets port + i), or
    /// `None` to pick free ones.
    pub port: Option<u16>,
    /// The `evocation` binary, which runs `real-node`.
    pub program: PathBuf,
}

/// The run record (R9.5).
#[derive(Serialize)]
pub struct Record {
    pub app: String,
    pub variant: String,
    pub seed: u64,
    pub nodes: u32,
    pub ports: Vec<u16>,
    pub duration_ms: u64,
    pub nemesis: &'static str,
    /// Every fault applied, in order.
    pub faults: Vec<Fault>,
    /// Every event the nodes reported, in the order the driver got them.
    pub history: Vec<Entry>,
    pub verdict: Verdict,
}

#[derive(Serialize)]
pub struct Fault {
    /// Microseconds since the run started, on the driver's clock.
    pub at_us: u64,
    /// "pause", "resume", "crash" or "restart".
    pub kind: &'static str,
    pub node: u32,
}

#[derive(Serialize)]
pub struct Entry {
    pub at_us: u64,
    pub node: u32,
    pub event: Event,
}

/// Run the cluster and return its record.
pub fn run(options: &Options) -> Result<Record, String> {
    let nodes = apps::cluster_size(&options.app, &options.variant)?;
    let ports = match options.port {
        Some(first) => (0..nodes as u16)
            .map(|i| {
                first
                    .checked_add(i)
                    .ok_or("--port is too high for the cluster")
            })
            .collect::<Result<_, _>>()?,
        None => free_ports(nodes)?,
    };
    let dir = run_dir()?;
    let result = Cluster::start(options, nodes, &ports, &dir).and_then(|mut cluster| {
        let (faults, history) = cluster.drive()?;
        cluster.stop();
        let verdict = apps::verdict(&options.app, &dir)?;
        Ok(Record {
            app: options.app.clone(),
            variant: options.variant.clone(),
            seed: options.seed,
            nodes,
            ports: ports.clone(),
            duration_ms: options.duration.as_millis() as u64,
            nemesis: options.nemesis.name(),
            faults,
            history,
            verdict,
        })
    });
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// `count` ports the system says are free right now.
fn free_ports(count: u32) -> Result<Vec<u16>, String> {
    let listeners: Vec<TcpListener> = (0..count)
        .map(|_| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)))
        .collect::<Result<_, _>>()
        .map_err(|e| format!("cannot find a free port: {e}"))?;
    listeners
        .iter()
        .map(|l| l.local_addr().map(|a| a.port()).map_err(|e| e.to_string()))
        .collect()
}

/// A fresh directory for the nodes' disk files.
fn run_dir() -> Result<PathBuf, String> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("evocation-real-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    Ok(dir)
}

/// A node as the driver sees it.
enum Status {
    Up,
    Paused { until: Instant },
    Down { until: Instant },
}

struct Process {
    child: Child,
    /// Held open: a node exits when its stdin closes (the driver is gone).
    _stdin: ChildStdin,
}

struct Cluster<'a> {
    options: &'a Options,
    ports: Vec<u16>,
    dir: PathBuf,
    processes: Vec<Option<Process>>,
    status: Vec<Status>,
    incarnations: Vec<u64>,
    lines: Sender<(u32, String)>,
    inbox: Receiver<(u32, String)>,
    started: Instant,
    rng: SplitMix,
    faults: Vec<Fault>,
}

impl<'a> Cluster<'a> {
    fn start(
        options: &'a Options,
        nodes: u32,
        ports: &[u16],
        dir: &Path,
    ) -> Result<Cluster<'a>, String> {
        let (lines, inbox) = mpsc::channel();
        let mut cluster = Cluster {
            options,
            ports: ports.to_vec(),
            dir: dir.to_path_buf(),
            processes: (0..nodes).map(|_| None).collect(),
            status: (0..nodes).map(|_| Status::Up).collect(),
            incarnations: vec![0; nodes as usize],
            lines,
            inbox,
            started: Instant::now(),
            rng: SplitMix(options.seed ^ 0x9e37_79b9_7f4a_7c15),
            faults: Vec::new(),
        };
        for id in 0..nodes {
            cluster.spawn(id)?;
        }
        cluster.started = Instant::now();
        Ok(cluster)
    }

    fn at_us(&self) -> u64 {
        self.started.elapsed().as_micros() as u64
    }

    /// Start node `id`'s process at its current incarnation.
    fn spawn(&mut self, id: u32) -> Result<(), String> {
        let ports: Vec<String> = self.ports.iter().map(u16::to_string).collect();
        let mut child = Command::new(&self.options.program)
            .arg("real-node")
            .args([
                "--app",
                &self.options.app,
                "--variant",
                &self.options.variant,
            ])
            .args(["--id", &id.to_string(), "--ports", &ports.join(",")])
            .arg("--disk")
            .arg(apps::disk_path(&self.dir, NodeId(id)))
            .args(["--seed", &self.options.seed.to_string()])
            .args(["--incarnation", &self.incarnations[id as usize].to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", self.options.program.display()))?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let lines = self.lines.clone();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if lines.send((id, line)).is_err() {
                    return;
                }
            }
        });
        self.processes[id as usize] = Some(Process {
            child,
            _stdin: stdin,
        });
        Ok(())
    }

    fn fault(&mut self, kind: &'static str, node: u32) {
        let at_us = self.at_us();
        self.faults.push(Fault { at_us, kind, node });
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
        self.fault("pause", id);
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
        self.fault("crash", id);
        Ok(())
    }

    /// Run until the duration is over: collect reports, apply faults.
    fn drive(&mut self) -> Result<(Vec<Fault>, Vec<Entry>), String> {
        let end = self.started + self.options.duration;
        let mut history = Vec::new();
        let mut next_random = self.started + self.random_gap();
        let mut last_holder: Option<Instant> = None;
        while Instant::now() < end {
            match self.inbox.recv_timeout(Duration::from_millis(5)) {
                Ok((node, line)) => {
                    let report: ReportLine = serde_json::from_str(&line)
                        .map_err(|e| format!("node {node} sent a bad report ({e}): {line}"))?;
                    let holder_due = last_holder.is_none_or(|t| t.elapsed() >= HOLDER_GAP);
                    if self.options.nemesis.holder()
                        && holder_due
                        && !self
                            .status
                            .iter()
                            .any(|s| matches!(s, Status::Paused { .. }))
                        && matches!(self.status[node as usize], Status::Up)
                        && apps::starts_work(&self.options.app, NodeId(node), &report.event)
                    {
                        self.pause(node, HOLDER_PAUSE)?;
                        last_holder = Some(Instant::now());
                    }
                    history.push(Entry {
                        at_us: self.at_us(),
                        node,
                        event: report.event,
                    });
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err("lost every node".into()),
            }
            self.end_faults()?;
            if self.options.nemesis.random() && Instant::now() >= next_random {
                self.random_fault()?;
                next_random = Instant::now() + self.random_gap();
            }
            self.check_alive()?;
        }
        Ok((std::mem::take(&mut self.faults), history))
    }

    /// Resume paused nodes and restart crashed ones whose time is up.
    fn end_faults(&mut self) -> Result<(), String> {
        let now = Instant::now();
        for id in 0..self.status.len() as u32 {
            match self.status[id as usize] {
                Status::Paused { until } if until <= now => {
                    self.signal(id, "CONT")?;
                    self.status[id as usize] = Status::Up;
                    self.fault("resume", id);
                }
                Status::Down { until } if until <= now => {
                    self.incarnations[id as usize] += 1;
                    self.spawn(id)?;
                    self.status[id as usize] = Status::Up;
                    self.fault("restart", id);
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Pause a random running node for 0.2 to 1.5 s, or crash it for 0.2 to 1 s.
    fn random_fault(&mut self) -> Result<(), String> {
        let up: Vec<u32> = (0..self.status.len() as u32)
            .filter(|&id| matches!(self.status[id as usize], Status::Up))
            .collect();
        if up.is_empty() {
            return Ok(());
        }
        let id = up[self.rng.below(up.len() as u64) as usize];
        if self.rng.below(2) == 0 {
            let length = Duration::from_millis(200 + self.rng.below(1300));
            self.pause(id, length)
        } else {
            let down = Duration::from_millis(200 + self.rng.below(800));
            self.crash(id, down)
        }
    }

    fn random_gap(&mut self) -> Duration {
        Duration::from_millis(500 + self.rng.below(1500))
    }

    /// A node process that exits by itself is a bug in the runtime or the app.
    fn check_alive(&mut self) -> Result<(), String> {
        for (id, process) in self.processes.iter_mut().enumerate() {
            if let Some(process) = process
                && let Ok(Some(status)) = process.child.try_wait()
            {
                return Err(format!("node {id} exited on its own ({status})"));
            }
        }
        Ok(())
    }

    /// Kill every process (a paused one too) and wait for it.
    fn stop(&mut self) {
        for process in self.processes.iter_mut().filter_map(Option::take) {
            let mut child = process.child;
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Cluster<'_> {
    /// Never leave node processes behind, even after an error.
    fn drop(&mut self) {
        self.stop();
    }
}

/// SplitMix64: a small seeded generator for the random nemesis (no new
/// dependency; this is not a simulation, so it need not match core's RNG).
struct SplitMix(u64);

impl SplitMix {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A value in `0..n` (`n > 0`).
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}
