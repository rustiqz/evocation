//! The resource: the thing the lock protects.

use crate::{LockNode, Msg};
use evocation_core::{Ctx, Disk, NodeId};
use serde_json::{Value, json};

/// Disk key holding every accepted token, 8 bytes each, in acceptance order.
pub(crate) const ACCEPTED: &str = "accepted";

/// Note texts, so tests can count accepted and rejected writes in a trace.
pub(crate) const NOTE_ACCEPTED: &str = "accepted write, token";
pub(crate) const NOTE_REJECTED: &str = "rejected stale write, token";

/// Every token the resource has accepted, oldest first.
pub(crate) fn accepted_tokens(disk: &Disk) -> Vec<u64> {
    let bytes = disk.read(ACCEPTED).unwrap_or_default();
    let (chunks, _) = bytes.as_chunks::<8>();
    chunks.iter().map(|c| u64::from_le_bytes(*c)).collect()
}

pub struct Resource {
    /// `true`: refuse writes older than the newest accepted one.
    fenced: bool,
    /// Largest token accepted so far (rebuilt from disk after a crash).
    highest: u64,
    /// The most recently accepted token, only for `describe`: a stale write
    /// shows up as `last < highest`.
    last: Option<u64>,
}

impl Resource {
    pub fn new(fenced: bool) -> Self {
        Resource {
            fenced,
            highest: 0,
            last: None,
        }
    }

    pub fn on_restart(&mut self, ctx: &mut Ctx<LockNode>) {
        let accepted = accepted_tokens(ctx.disk());
        self.highest = accepted.iter().copied().max().unwrap_or(0);
        self.last = accepted.last().copied();
    }

    /// The tokens a viewer cares about. The variant is left out on purpose,
    /// so both variants log the same states until a write is rejected.
    pub fn describe(&self) -> Value {
        json!({
            "role": "resource",
            "highest": self.highest,
            "last": self.last,
        })
    }

    pub fn on_message(&mut self, ctx: &mut Ctx<LockNode>, from: NodeId, msg: Msg) {
        let Msg::Write { token } = msg else { return };

        // The only difference between the variants is this check.
        if self.fenced && token < self.highest {
            ctx.note(format!(
                "{NOTE_REJECTED} {token} (highest {})",
                self.highest
            ));
            ctx.send(
                from,
                Msg::WriteReply {
                    token,
                    accepted: false,
                },
            );
            return;
        }

        // Record durably *before* replying, so an accepted write is never lost.
        ctx.disk().append(ACCEPTED, token.to_le_bytes().to_vec());
        ctx.disk().fsync();
        self.highest = self.highest.max(token);
        self.last = Some(token);
        ctx.note(format!("{NOTE_ACCEPTED} {token}"));
        ctx.send(
            from,
            Msg::WriteReply {
                token,
                accepted: true,
            },
        );
    }
}
