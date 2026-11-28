//! The property the lock service must keep.

use crate::RESOURCE;
use crate::resource::accepted_tokens;
use evocation_core::{Invariant, World};

/// `no-stale-write`: the tokens the resource has accepted never decrease.
///
/// A lower token arriving after a higher one means a holder whose lease had been
/// replaced still got its write through. Equal tokens are fine (a duplicated
/// message). The resource keeps every accepted token on its disk, so this sees
/// every single decrease, even across resource crashes.
pub struct NoStaleWrite;

impl Invariant<crate::LockNode> for NoStaleWrite {
    fn name(&self) -> &str {
        "no-stale-write"
    }

    fn check(&mut self, world: &World<crate::LockNode>) -> Result<(), String> {
        let Some(disk) = world.disk(RESOURCE) else {
            return Ok(());
        };
        let tokens = accepted_tokens(disk);
        match tokens.windows(2).find(|w| w[1] < w[0]) {
            Some(w) => Err(format!(
                "resource accepted token {} after token {}",
                w[1], w[0]
            )),
            None => Ok(()),
        }
    }
}
