//! The coordinator: grants one lease at a time, each with a fresh fencing token.

use crate::{LEASE_HOLD, LEASE_TTL, LockNode, Msg, Timer};
use evocation_core::{Ctx, NodeId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Disk key for the coordinator's durable state.
const STATE: &str = "state";

/// What must survive a crash.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct State {
    /// The last token handed out. Tokens only ever grow, even across crashes.
    token: u64,
    /// Who holds the lease for `token`, if it is still held.
    holder: Option<NodeId>,
}

pub struct Coordinator {
    state: State,
    /// Always `true` in the real app. Tests turn it off to prove they would
    /// notice a coordinator that forgets to fsync.
    fsync: bool,
}

impl Coordinator {
    pub fn new(fsync: bool) -> Self {
        Coordinator {
            state: State::default(),
            fsync,
        }
    }

    /// Reload the state. If a lease was out when we crashed, we cannot know how
    /// much of it is left, so we wait a full lease (TTL plus grace) before handing the lock out.
    pub fn on_restart(&mut self, ctx: &mut Ctx<LockNode>) {
        self.state = ctx.disk().read_json(STATE).unwrap_or_default();
        if self.state.holder.is_some() {
            ctx.set_timer(
                LEASE_HOLD,
                Timer::Expire {
                    token: self.state.token,
                },
            );
        }
    }

    pub fn on_message(&mut self, ctx: &mut Ctx<LockNode>, from: NodeId, msg: Msg) {
        match msg {
            Msg::Acquire { req } => {
                if self.state.holder.is_some() {
                    ctx.send(from, Msg::Denied { req });
                    return;
                }
                // The new token must be durable *before* anyone hears of it.
                // Otherwise a crash could make us hand the same token out again.
                self.state.token += 1;
                self.state.holder = Some(from);
                self.save(ctx);
                let token = self.state.token;
                ctx.send(
                    from,
                    Msg::Granted {
                        req,
                        token,
                        ttl: LEASE_TTL,
                    },
                );
                ctx.set_timer(LEASE_HOLD, Timer::Expire { token });
            }
            // Only the current holder may release, and only the current token.
            Msg::Release { token }
                if self.state.holder == Some(from) && self.state.token == token =>
            {
                self.free(ctx);
            }
            _ => {}
        }
    }

    pub fn on_timer(&mut self, ctx: &mut Ctx<LockNode>, timer: Timer) {
        // An expiry for an older token is a leftover: the lease is long gone.
        if let Timer::Expire { token } = timer
            && self.state.token == token
            && self.state.holder.is_some()
        {
            self.free(ctx);
        }
    }

    /// The last token issued and who holds it (`null`: the lock is free).
    pub fn describe(&self) -> Value {
        json!({
            "role": "coordinator",
            "token": self.state.token,
            "holder": self.state.holder,
        })
    }

    fn free(&mut self, ctx: &mut Ctx<LockNode>) {
        self.state.holder = None;
        self.save(ctx);
    }

    fn save(&self, ctx: &mut Ctx<LockNode>) {
        ctx.disk().write_json(STATE, &self.state);
        if self.fsync {
            ctx.disk().fsync();
        }
    }
}
