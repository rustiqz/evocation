//! A node's disk on the real file system. Only the durable part of a core
//! `Disk` is kept: pending writes live in the process and die with it, which
//! is what a crash does to unsynced data.
//!
//! The file is a JSON object. A value that is UTF-8 (raft-kv's state is JSON)
//! is stored as a string, anything else as an array of bytes: a byte array
//! takes about four times the space, and raft-kv rewrites its whole log on
//! every fsync.

use evocation_core::Disk;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

/// One stored value, as it appears in the file.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
enum Stored {
    Text(String),
    Bytes(Vec<u8>),
}

/// Save the durable data: write a temp file, fsync it, rename it over the
/// old file, then fsync the directory so the rename itself is durable.
pub fn save(path: &Path, disk: &Disk) -> io::Result<()> {
    let stored: BTreeMap<&String, Stored> = disk
        .durable()
        .iter()
        .map(|(key, bytes)| {
            let value = match std::str::from_utf8(bytes) {
                Ok(text) => Stored::Text(text.to_string()),
                Err(_) => Stored::Bytes(bytes.clone()),
            };
            (key, value)
        })
        .collect();
    let body = serde_json::to_vec(&stored).map_err(io::Error::other)?;
    let tmp = path.with_extension("tmp");
    let mut file = File::create(&tmp)?;
    file.write_all(&body)?;
    file.sync_all()?;
    fs::rename(&tmp, path)?;
    if let Some(dir) = path.parent() {
        File::open(dir)?.sync_all()?;
    }
    Ok(())
}

/// Load a disk as a restarted node finds it: the last saved durable data,
/// or an empty disk if nothing was ever saved.
pub fn load(path: &Path) -> io::Result<Disk> {
    match fs::read(path) {
        Ok(bytes) => {
            let stored: BTreeMap<String, Stored> =
                serde_json::from_slice(&bytes).map_err(io::Error::other)?;
            let durable = stored
                .into_iter()
                .map(|(key, value)| match value {
                    Stored::Text(text) => (key, text.into_bytes()),
                    Stored::Bytes(bytes) => (key, bytes),
                })
                .collect();
            Ok(Disk::from_durable(durable))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Disk::default()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_data_loads_back_and_pending_writes_are_not_saved() {
        let dir = std::env::temp_dir().join(format!("evocation-real-disk-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("node-1.json");
        assert_eq!(load(&path).unwrap().durable().len(), 0);

        let mut disk = Disk::default();
        disk.append("accepted", vec![1, 0, 0, 0, 0, 0, 0, 0]);
        disk.fsync();
        disk.append("accepted", vec![2, 0, 0, 0, 0, 0, 0, 0]); // never fsynced
        save(&path, &disk).unwrap();
        let back = load(&path).unwrap();
        assert_eq!(back.read("accepted"), Some(vec![1, 0, 0, 0, 0, 0, 0, 0]));
        assert!(!path.with_extension("tmp").exists());

        // Text is kept as a string, other bytes as an array; both load back.
        let mut disk = Disk::default();
        disk.write("raft", br#"{"term":3}"#.to_vec());
        disk.write("raw", vec![0xff, 0]);
        disk.fsync();
        save(&path, &disk).unwrap();
        let file = fs::read_to_string(&path).unwrap();
        assert_eq!(file, r#"{"raft":"{\"term\":3}","raw":[255,0]}"#);
        assert_eq!(load(&path).unwrap().durable(), disk.durable());
        fs::remove_dir_all(&dir).unwrap();
    }
}
