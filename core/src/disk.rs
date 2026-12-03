//! A simulated disk: writes are volatile until `fsync`.

use serde::Serialize;
use serde::de::DeserializeOwned;
use std::collections::BTreeMap;

/// One not-yet-durable change.
#[derive(Clone, Debug)]
enum Op {
    Write(String, Vec<u8>),
    Append(String, Vec<u8>),
    Delete(String),
}

impl Op {
    fn key(&self) -> &str {
        match self {
            Op::Write(k, _) | Op::Append(k, _) | Op::Delete(k) => k,
        }
    }
}

/// What a node did to its disk, collected for the trace.
#[derive(Clone, Debug)]
pub(crate) enum DiskLog {
    Change {
        op: &'static str,
        key: String,
        bytes: Vec<u8>,
    },
    Fsync,
    /// An `fsync` that returned but saved nothing; `unsaved` ops stay pending.
    FsyncLied {
        unsaved: usize,
    },
}

#[derive(Default, Debug)]
pub struct Disk {
    durable: BTreeMap<String, Vec<u8>>, // survives crashes
    pending: Vec<Op>,                   // lost on crash unless fsynced
    pub(crate) log: Vec<DiskLog>,
    /// Open `LyingDisk` windows. While above zero, `fsync` saves nothing.
    pub(crate) lying: u32,
    /// The last `DiskSnapshot`: a copy of `durable`, kept outside the disk
    /// (like a backup), so a wipe does not touch it.
    snapshot: Option<BTreeMap<String, Vec<u8>>>,
}

fn apply(slot: &mut Option<Vec<u8>>, op: &Op) {
    match op {
        Op::Write(_, v) => *slot = Some(v.clone()),
        Op::Append(_, v) => slot.get_or_insert_default().extend_from_slice(v),
        Op::Delete(_) => *slot = None,
    }
}

impl Disk {
    /// Read as the running process sees it: durable data plus pending changes.
    pub fn read(&self, key: &str) -> Option<Vec<u8>> {
        let mut value = self.durable.get(key).cloned();
        for op in self.pending.iter().filter(|op| op.key() == key) {
            apply(&mut value, op);
        }
        value
    }

    /// Read only what would survive a crash right now (for invariants).
    pub fn read_durable(&self, key: &str) -> Option<&[u8]> {
        self.durable.get(key).map(Vec::as_slice)
    }

    pub fn write(&mut self, key: &str, value: Vec<u8>) {
        self.record("write", key, &value);
        self.pending.push(Op::Write(key.into(), value));
    }

    pub fn append(&mut self, key: &str, value: Vec<u8>) {
        self.record("append", key, &value);
        self.pending.push(Op::Append(key.into(), value));
    }

    pub fn delete(&mut self, key: &str) {
        self.record("delete", key, &[]);
        self.pending.push(Op::Delete(key.into()));
    }

    /// Make every pending change durable, unless the disk is lying: then it
    /// returns all the same, and the changes stay pending.
    pub fn fsync(&mut self) {
        if self.lying > 0 {
            let unsaved = self.pending.len();
            self.log.push(DiskLog::FsyncLied { unsaved });
            return;
        }
        self.log.push(DiskLog::Fsync);
        let n = self.pending.len();
        self.commit(n);
    }

    /// Convenience: store a value as JSON. Do not use types containing HashMap.
    pub fn write_json<T: Serialize>(&mut self, key: &str, value: &T) {
        let bytes = serde_json::to_vec(value).expect("value must serialize to JSON");
        self.write(key, bytes);
    }

    /// `None` if the key is missing or does not parse (for example, torn data).
    pub fn read_json<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        serde_json::from_slice(&self.read(key)?).ok()
    }

    /// The durable data only: what a crash keeps. A real runtime saves this
    /// to a file after each `fsync` (see [`crate::host`]).
    pub fn durable(&self) -> &BTreeMap<String, Vec<u8>> {
        &self.durable
    }

    /// A disk holding `durable` and nothing pending, as after a restart.
    pub fn from_durable(durable: BTreeMap<String, Vec<u8>>) -> Disk {
        Disk {
            durable,
            ..Disk::default()
        }
    }

    pub(crate) fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Power loss: the first `keep` pending ops had reached the platter, the
    /// rest are gone. Returns how many were lost.
    pub(crate) fn crash(&mut self, keep: usize) -> usize {
        let keep = keep.min(self.pending.len());
        let lost = self.pending.len() - keep;
        self.commit(keep);
        self.pending.clear();
        lost
    }

    /// The disk is replaced or its data directory erased: durable data and
    /// pending writes are all gone.
    pub(crate) fn wipe(&mut self) {
        self.durable.clear();
        self.pending.clear();
    }

    /// Copy the durable data, as a backup or VM snapshot would. Pending
    /// writes are not durable, so they are not in it (nor are writes a lying
    /// `fsync` left pending). A later snapshot replaces the earlier one.
    pub(crate) fn take_snapshot(&mut self) {
        self.snapshot = Some(self.durable.clone());
    }

    pub(crate) fn has_snapshot(&self) -> bool {
        self.snapshot.is_some()
    }

    /// Restore the last snapshot: the durable data becomes exactly the copy
    /// and nothing is pending. The snapshot is kept, so it can be restored
    /// again. Returns false (and changes nothing) if there is none.
    pub(crate) fn roll_back(&mut self) -> bool {
        let Some(copy) = &self.snapshot else {
            return false;
        };
        self.durable = copy.clone();
        self.pending.clear();
        true
    }

    /// Apply the oldest `n` pending ops to durable storage.
    fn commit(&mut self, n: usize) {
        for op in self.pending.drain(..n) {
            let key = op.key().to_string();
            let mut value = self.durable.remove(&key);
            apply(&mut value, &op);
            if let Some(v) = value {
                self.durable.insert(key, v);
            }
        }
    }

    fn record(&mut self, op: &'static str, key: &str, bytes: &[u8]) {
        self.log.push(DiskLog::Change {
            op,
            key: key.into(),
            bytes: bytes.to_vec(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        /// After a crash that keeps nothing, the disk equals its state at the last fsync.
        #[test]
        fn crash_returns_to_last_fsync(
            synced in prop::collection::vec((0u8..3, 0u8..4, any::<u8>()), 0..20),
            unsynced in prop::collection::vec((0u8..3, 0u8..4, any::<u8>()), 0..20),
        ) {
            let run = |d: &mut Disk, ops: &[(u8, u8, u8)]| for &(kind, k, v) in ops {
                let key = k.to_string();
                match kind {
                    0 => d.write(&key, vec![v]),
                    1 => d.append(&key, vec![v]),
                    _ => d.delete(&key),
                }
            };
            let mut disk = Disk::default();
            run(&mut disk, &synced);
            disk.fsync();
            let expected = disk.durable.clone();
            run(&mut disk, &unsynced);
            prop_assert_eq!(disk.crash(0), unsynced.len());
            prop_assert_eq!(disk.durable, expected);
        }
    }

    #[test]
    fn wipe_erases_durable_and_pending_data() {
        let mut d = Disk::default();
        d.write("a", vec![1]);
        d.fsync();
        d.write("b", vec![2]);
        d.wipe();
        assert_eq!(d.read("a"), None);
        assert_eq!(d.read("b"), None);
        assert_eq!(d.read_durable("a"), None);
        assert_eq!(d.pending_len(), 0);
    }

    #[test]
    fn a_snapshot_holds_only_durable_data_and_rolls_back_exactly() {
        let mut d = Disk::default();
        assert!(!d.roll_back()); // nothing to restore
        d.write("a", vec![1]);
        d.fsync();
        d.write("b", vec![2]); // pending: not in the snapshot
        d.take_snapshot();
        d.fsync();
        d.write("a", vec![9]);
        d.fsync();
        d.wipe(); // the backup is kept elsewhere
        assert!(d.roll_back());
        assert_eq!(d.read_durable("a"), Some(&[1][..]));
        assert_eq!(d.read("b"), None);
        assert_eq!(d.pending_len(), 0);
    }

    #[test]
    fn a_lying_fsync_saves_nothing_until_an_honest_one() {
        let mut d = Disk {
            lying: 1,
            ..Disk::default()
        };
        d.write("a", vec![1]);
        d.fsync();
        assert_eq!(d.read("a"), Some(vec![1])); // the process still sees it
        assert_eq!(d.read_durable("a"), None);
        d.lying = 0;
        d.fsync();
        assert_eq!(d.read_durable("a"), Some(&[1][..]));
    }

    #[test]
    fn torn_crash_keeps_a_prefix_in_order() {
        let mut d = Disk::default();
        d.append("log", vec![1]);
        d.append("log", vec![2]);
        d.append("log", vec![3]);
        assert_eq!(d.read("log"), Some(vec![1, 2, 3])); // read-your-writes
        assert_eq!(d.crash(2), 1);
        assert_eq!(d.read("log"), Some(vec![1, 2]));
    }
}
