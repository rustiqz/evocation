//! A locker: takes the lease, thinks, checks the lease, works, writes.

use crate::{COORDINATOR, LEASE_MARGIN, LockNode, Msg, RESOURCE, Timer};
use evocation_core::{Ctx, Duration, Time};
use serde_json::{Value, json};

/// Disk key for the next request number.
const NEXT_REQ: &str = "next_req";

/// How long to wait for the coordinator's answer before trying again.
const ACQUIRE_TIMEOUT: Duration = Duration::millis(150);

/// How long to wait for the resource's reply to a write.
const REPLY_TIMEOUT: Duration = Duration::millis(300);

enum State {
    Idle,
    /// Asked for the lock; waiting for the answer to request `req`.
    Waiting {
        req: u64,
        sent_at: Time,
    },
    /// Holds a lease that this locker believes lasts until `valid_until`
    /// (on its own clock). Thinking before the lease check.
    Holding {
        token: u64,
        valid_until: Time,
    },
    /// Passed the lease check; busy until the work timer fires.
    Working {
        token: u64,
    },
    /// Sent the write; waiting for the resource's reply.
    Writing {
        token: u64,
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
                self.state = State::Holding {
                    token,
                    valid_until: *sent_at + ttl,
                };
                let think = ctx.rand_range(1..250);
                ctx.set_timer(Duration::millis(think), Timer::Think { token });
            }
            (State::Waiting { req: current, .. }, Msg::Denied { req }) if *current == req => {
                self.state = State::Idle;
                self.schedule_try(ctx);
            }
            // The write was answered, accepted or not. Now it is safe to let go.
            (State::Writing { token: current }, Msg::WriteReply { token, .. })
                if *current == token =>
            {
                ctx.send(COORDINATOR, Msg::Release { token });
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
                Timer::Think { token },
            ) if *held == token => {
                // The lease check, with a safety margin for the work to come.
                if ctx.now() + LEASE_MARGIN < *valid_until {
                    self.state = State::Working { token };
                    let work = ctx.rand_range(1..100);
                    ctx.set_timer(Duration::millis(work), Timer::Work { token });
                } else {
                    ctx.note(format!("lease for token {token} too short, giving it up"));
                    ctx.send(COORDINATOR, Msg::Release { token });
                    self.state = State::Idle;
                    self.schedule_try(ctx);
                }
            }
            (State::Working { token: working }, Timer::Work { token }) if *working == token => {
                // THE PLANTED BUG: the lease was checked before the work, and is
                // not checked again. If a pause, a clock jump or a slow network
                // stretched the work, the lease may be over by now, and this
                // write can land after a newer holder's.
                ctx.send(RESOURCE, Msg::Write { token });
                self.state = State::Writing { token };
                ctx.set_timer(REPLY_TIMEOUT, Timer::ReplyTimeout { token });
            }
            // No reply: leave without releasing. The lease will expire by itself.
            (State::Writing { token: writing }, Timer::ReplyTimeout { token })
                if *writing == token =>
            {
                self.state = State::Idle;
                self.schedule_try(ctx);
            }
            _ => {}
        }
    }

    /// The locker's phase and what it is waiting on. Times are on its own
    /// clock, in microseconds.
    pub fn describe(&self) -> Value {
        let mut state = json!({ "role": "locker", "next_req": self.next_req });
        let phase = match self.state {
            State::Idle => "idle",
            State::Waiting { req, sent_at } => {
                state["req"] = json!(req);
                state["sent_at"] = json!(sent_at);
                "waiting"
            }
            State::Holding { token, valid_until } => {
                state["token"] = json!(token);
                state["valid_until"] = json!(valid_until);
                "holding"
            }
            State::Working { token } => {
                state["token"] = json!(token);
                "working"
            }
            State::Writing { token } => {
                state["token"] = json!(token);
                "writing"
            }
        };
        state["phase"] = json!(phase);
        state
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
