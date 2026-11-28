//! A locker: takes the lease, thinks for a while, writes to the resource.

use crate::{COORDINATOR, LockNode, Msg, RESOURCE, Timer};
use evocation_core::{Ctx, Duration, Time};

/// Disk key for the next request number.
const NEXT_REQ: &str = "next_req";

/// How long to wait for the coordinator's answer before trying again.
const ACQUIRE_TIMEOUT: Duration = Duration::millis(150);

enum State {
    Idle,
    /// Asked for the lock; waiting for the answer to request `req`.
    Waiting {
        req: u64,
        sent_at: Time,
    },
    /// Holds a lease that this locker believes lasts until `valid_until`
    /// (on its own clock).
    Holding {
        token: u64,
        valid_until: Time,
    },
}

pub struct Locker {
    state: State,
    /// Numbers each Acquire. Kept on disk so a restarted locker never reuses a
    /// number and mistakes an old reply for a new one.
    next_req: u64,
}

impl Locker {
    pub fn new() -> Self {
        Locker {
            state: State::Idle,
            next_req: 0,
        }
    }

    pub fn on_start(&mut self, ctx: &mut Ctx<LockNode>) {
        self.schedule_try(ctx);
    }

    pub fn on_restart(&mut self, ctx: &mut Ctx<LockNode>) {
        self.next_req = ctx.disk().read_json(NEXT_REQ).unwrap_or(0);
        self.schedule_try(ctx);
    }

    pub fn on_message(&mut self, ctx: &mut Ctx<LockNode>, msg: Msg) {
        match (&self.state, msg) {
            // Only the answer to the *current* request counts. Anything else is
            // a leftover from an earlier attempt, and timing a lease from the
            // wrong send would make the lease look longer than it is.
            (
                State::Waiting {
                    req: current,
                    sent_at,
                },
                Msg::Granted { req, token, ttl },
            ) if *current == req => {
                let valid_until = *sent_at + ttl;
                if ctx.now() >= valid_until {
                    // Reply so slow that the lease is already over.
                    self.state = State::Idle;
                    self.schedule_try(ctx);
                    return;
                }
                self.state = State::Holding { token, valid_until };
                let think = ctx.rand_range(1..250);
                ctx.set_timer(Duration::millis(think), Timer::DoWrite { token });
            }
            (State::Waiting { req: current, .. }, Msg::Denied { req }) if *current == req => {
                self.state = State::Idle;
                self.schedule_try(ctx);
            }
            _ => {}
        }
    }

    pub fn on_timer(&mut self, ctx: &mut Ctx<LockNode>, timer: Timer) {
        match (&self.state, timer) {
            (State::Idle, Timer::Try) => self.acquire(ctx),
            (State::Waiting { req: current, .. }, Timer::GiveUp { req }) if *current == req => {
                self.state = State::Idle;
                self.schedule_try(ctx);
            }
            (
                State::Holding {
                    token: held,
                    valid_until,
                },
                Timer::DoWrite { token },
            ) if *held == token => {
                // THE PLANTED BUG: the lease is checked now, when the write is
                // *sent*. Nothing guards the moment it *arrives*. A delayed
                // message or a stalled resource lets it land after a newer
                // holder has written.
                if ctx.now() < *valid_until {
                    ctx.send(RESOURCE, Msg::Write { token });
                }
                ctx.send(COORDINATOR, Msg::Release { token });
                self.state = State::Idle;
                self.schedule_try(ctx);
            }
            _ => {}
        }
    }

    fn acquire(&mut self, ctx: &mut Ctx<LockNode>) {
        let req = self.next_req;
        self.next_req += 1;
        ctx.disk().write_json(NEXT_REQ, &self.next_req);
        ctx.disk().fsync();
        // The lease is timed from now, before the request travels: the
        // coordinator can only start its clock later than this.
        self.state = State::Waiting {
            req,
            sent_at: ctx.now(),
        };
        ctx.send(COORDINATOR, Msg::Acquire { req });
        ctx.set_timer(ACQUIRE_TIMEOUT, Timer::GiveUp { req });
    }

    fn schedule_try(&self, ctx: &mut Ctx<LockNode>) {
        let wait = ctx.rand_range(5..50);
        ctx.set_timer(Duration::millis(wait), Timer::Try);
    }
}
