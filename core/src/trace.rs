//! The record of a run. Replay, shrinking and the viewers all read this.

use crate::id::{Endpoint, NodeId, RequestId, TimerId};
use crate::time::{Duration, Time};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DropReason {
    /// Lost by the network's drop probability.
    Random,
    /// The link was partitioned.
    Partition,
    /// The destination node was down.
    DestDown,
}

/// One thing that happened. Payloads are stored as JSON so that any app's trace
/// has the same shape.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Event {
    Start {
        node: NodeId,
    },
    Sent {
        from: Endpoint,
        to: Endpoint,
        payload: Value,
    },
    Delivered {
        from: Endpoint,
        to: Endpoint,
        payload: Value,
    },
    Dropped {
        from: Endpoint,
        to: Endpoint,
        reason: DropReason,
    },
    Duplicated {
        from: Endpoint,
        to: Endpoint,
    },
    Invoke {
        id: RequestId,
        node: NodeId,
        request: Value,
    },
    Return {
        id: RequestId,
        response: Value,
    },
    TimerSet {
        node: NodeId,
        id: TimerId,
        after: Duration,
        timer: Value,
    },
    TimerCancelled {
        node: NodeId,
        id: TimerId,
    },
    TimerFired {
        node: NodeId,
        id: TimerId,
    },
    Crash {
        node: NodeId,
    },
    CrashLost {
        node: NodeId,
        kept: usize,
        lost: usize,
    },
    /// An `Amnesia` fault erased the node's whole disk. Logged after its crash.
    DiskWiped {
        node: NodeId,
    },
    Restart {
        node: NodeId,
    },
    Pause {
        node: NodeId,
    },
    Resume {
        node: NodeId,
    },
    Partition {
        links: Vec<(Endpoint, Endpoint)>,
    },
    Heal {
        links: Vec<(Endpoint, Endpoint)>,
    },
    ClockSkew {
        node: NodeId,
        jump_us: i64,
        rate_ppm: u32,
    },
    NetChanged {
        config: crate::net::NetConfig,
    },
    DiskChange {
        node: NodeId,
        op: String, // "write", "append" or "delete"
        key: String,
        len: usize,
        digest: u64,
    },
    Fsync {
        node: NodeId,
    },
    /// An `fsync` on a lying disk: it returned, but `unsaved` ops stay pending.
    FsyncLied {
        node: NodeId,
        unsaved: usize,
    },
    /// A `DiskSnapshot` copied the node's durable disk state.
    DiskSnapshot {
        node: NodeId,
    },
    /// A `Rollback` restored the node's last snapshot. Logged after its crash.
    DiskRolledBack {
        node: NodeId,
    },
    /// A `SlowNode` window opened on the node, with its own `factor`.
    SlowStart {
        node: NodeId,
        factor: u32,
    },
    /// A `SlowNode` window ended. `factor` is what still applies to the node:
    /// the largest factor of its windows still open, or 1 (normal speed).
    SlowEnd {
        node: NodeId,
        factor: u32,
    },
    /// A `LyingDisk` window opened: from now on `fsync` saves nothing.
    LyingDiskStart {
        node: NodeId,
    },
    /// The window closed: `fsync` is honest again.
    LyingDiskEnd {
        node: NodeId,
    },
    Note {
        node: NodeId,
        text: String,
    },
    /// A node's `describe()` after a handler, logged only when it changed (and
    /// again after a restart). Viewers rebuild node state from these alone.
    State {
        node: NodeId,
        state: Value,
    },
    /// An invariant failed. Always the last entry of a trace.
    Violation {
        invariant: String,
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub time: Time,
    pub event: Event,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Trace {
    pub entries: Vec<Entry>,
}

impl Trace {
    /// One JSON object per line.
    pub fn to_json_lines(&self) -> String {
        let mut out = String::new();
        for entry in &self.entries {
            out.push_str(&serde_json::to_string(entry).expect("trace entries serialize"));
            out.push('\n');
        }
        out
    }

    /// Read back what `to_json_lines` wrote (blank lines are skipped).
    /// The error names the first bad line, counting from 1.
    pub fn from_json_lines(text: &str) -> Result<Trace, String> {
        let mut entries = Vec::new();
        for (i, line) in text
            .lines()
            .enumerate()
            .filter(|(_, l)| !l.trim().is_empty())
        {
            let entry = serde_json::from_str(line).map_err(|e| format!("line {}: {e}", i + 1))?;
            entries.push(entry);
        }
        Ok(Trace { entries })
    }

    /// A short fingerprint: equal traces give equal hashes.
    ///
    /// Defined as the FNV-1a hash of `to_json_lines()`. The JSON is streamed
    /// into the hasher entry by entry instead of being built as one big string,
    /// which is much cheaper for long traces and gives the same value.
    pub fn hash(&self) -> u64 {
        let mut hasher = Fnv1a(FNV_OFFSET);
        for entry in &self.entries {
            serde_json::to_writer(&mut hasher, entry).expect("trace entries serialize");
            hasher.0 = fnv1a_extend(hasher.0, b"\n");
        }
        hasher.0
    }
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

/// FNV-1a: tiny, stable across platforms and Rust versions (unlike `DefaultHasher`).
pub(crate) fn fnv1a(bytes: &[u8]) -> u64 {
    fnv1a_extend(FNV_OFFSET, bytes)
}

/// Continue an FNV-1a hash with more bytes. Hashing `a` then `b` equals
/// hashing `a` and `b` joined, which is what lets `Trace::hash` stream.
fn fnv1a_extend(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |h, &b| {
        (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// A writer that hashes whatever is written to it, so serde_json can
/// serialize straight into the hash.
struct Fnv1a(u64);

impl std::io::Write for Fnv1a {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = fnv1a_extend(self.0, bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
