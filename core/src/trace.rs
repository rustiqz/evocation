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
    Note {
        node: NodeId,
        text: String,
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
    pub fn hash(&self) -> u64 {
        fnv1a(self.to_json_lines().as_bytes())
    }
}

/// FNV-1a: tiny, stable across platforms and Rust versions (unlike `DefaultHasher`).
pub(crate) fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3)
    })
}
