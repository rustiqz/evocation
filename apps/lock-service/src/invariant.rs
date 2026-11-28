//! The property the lock service must keep.

use crate::RESOURCE;
use crate::resource::ACCEPTED;
use evocation_core::{Invariant, World};

/// `no-stale-write`: the resource's list of accepted tokens only ever grows by
/// appending, and never decreases.
///
/// A lower token arriving after a higher one means a holder whose lease had been
/// replaced still got its write through. Equal tokens are fine (a duplicated
/// message). The invariant also fails if a token it saw earlier has vanished
/// from the list: that is an accepted write the resource lost, for example in a
/// crash because it did not fsync.
///
/// It remembers the bytes it has already checked, so each event only parses
/// and compares the entries added since.
#[derive(Default)]
pub struct NoStaleWrite {
    /// The part of the accepted list that was checked and found fine.
    seen: Vec<u8>,
    /// The last token in `seen`.
    last: Option<u64>,
}

impl Invariant<crate::LockNode> for NoStaleWrite {
    fn name(&self) -> &str {
        "no-stale-write"
    }

    fn check(&mut self, world: &World<crate::LockNode>) -> Result<(), String> {
        let Some(disk) = world.disk(RESOURCE) else {
            return Ok(());
        };
        let bytes = disk.read(ACCEPTED).unwrap_or_default();

        // What we saw before must still be there, unchanged.
        if !bytes.starts_with(&self.seen) {
            return Err(format!(
                "resource lost an accepted write: it had {} accepted tokens, now {}",
                self.seen.len() / 8,
                bytes.len() / 8
            ));
        }

        // Only the new entries need parsing.
        let (new, _) = bytes[self.seen.len()..].as_chunks::<8>();
        let mut previous = self.last;
        for chunk in new {
            let token = u64::from_le_bytes(*chunk);
            if let Some(p) = previous
                && token < p
            {
                return Err(format!("resource accepted token {token} after token {p}"));
            }
            previous = Some(token);
        }
        self.seen.extend(new.iter().flatten());
        self.last = previous;
        Ok(())
    }
}
