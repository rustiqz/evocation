//! One Raft server.
//!
//! **Persistence rule.** `term`, `voted_for` and the log are the state Raft
//! needs after a crash. Every handler that changes them marks the node dirty,
//! and [`RaftNode::finish`] writes them **and fsyncs** before the handler
//! returns. The simulator only transmits a handler's messages and replies after
//! it returns, so nothing that depends on the new state can leave the node
//! before that state is durable. (A crash can only happen between handlers.)

use crate::{Bugs, Command, Entry, Msg, Request, Response, Timer};
use evocation_core::{Ctx, Duration, Node, NodeId, RequestId, Time, TimerId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Disk key of the durable state.
const STATE: &str = "raft";

/// Note logged when a leader with `accept_stale_appended` raises a match
/// index because of a reply from an older term.
pub(crate) const STALE_NOTE: &str = "raised match index on a stale Appended";

/// Election timeout, drawn anew each time: 150-300 ms. The spread makes split
/// votes rare, so an election usually settles in one round.
const ELECTION_MIN_MS: u64 = 150;
const ELECTION_MAX_MS: u64 = 300;
/// How often a leader sends heartbeats (well below the election timeout).
const HEARTBEAT: Duration = Duration::millis(50);
/// `lease_reads`: the largest relative clock drift assumed, in parts per
/// million (1%): no clock runs more than 1% faster than another.
pub(crate) const MAX_DRIFT_PPM: u64 = 10_000;
/// `lease_reads`: how long a lease lasts on the leader's clock, from the start
/// of a heartbeat round a majority acknowledged: the minimum election timeout
/// divided by `1 + MAX_DRIFT` (148,514 us).
pub(crate) const LEASE: Duration =
    Duration(ELECTION_MIN_MS * 1000 * 1_000_000 / (1_000_000 + MAX_DRIFT_PPM));
/// `lease_reads`: a follower refuses votes for this long after hearing from
/// its leader (and after a restart), on its own clock.
const NO_VOTES_AFTER_LEADER: Duration = Duration::millis(ELECTION_MIN_MS);
/// Note logged when a leader answers a `Get` from its lease.
pub(crate) const LEASE_NOTE: &str = "lease read";

/// Most entries in one AppendEntries. Small, so a follower that is behind
/// catches up over several rounds and that path is exercised too.
const MAX_BATCH: usize = 4;

/// What is written to disk (borrowed for writing, owned for reading).
#[derive(Serialize)]
struct DurableRef<'a> {
    term: u64,
    voted_for: Option<NodeId>,
    log: &'a [Entry],
}

#[derive(Default, Deserialize)]
struct Durable {
    term: u64,
    voted_for: Option<NodeId>,
    log: Vec<Entry>,
}

/// What a server is doing in the current term.
pub(crate) enum Role {
    Follower,
    /// Asking for votes; `votes` includes its own.
    Candidate {
        votes: BTreeSet<NodeId>,
    },
    Leader {
        /// Next log index to send to each follower.
        next: BTreeMap<NodeId, u64>,
        /// Highest index known to be stored on each follower.
        matched: BTreeMap<NodeId, u64>,
        /// Client commands this leader appended and still has to answer,
        /// by log index. Dropped if it steps down: their outcome is unknown.
        waiting: BTreeMap<u64, RequestId>,
        /// `lease_reads`: heartbeat rounds not yet acknowledged by a
        /// majority: round -> (start on our clock, followers that answered).
        rounds: BTreeMap<u64, (Time, BTreeSet<NodeId>)>,
        next_round: u64,
        /// `lease_reads`: reads may be served from our map until this time
        /// on our clock (and once an entry of our term is committed).
        lease_until: Option<Time>,
    },
}

pub struct RaftNode {
    id: NodeId,
    peers: Vec<NodeId>,
    bugs: Bugs,
    // Durable (see the persistence rule above).
    term: u64,
    voted_for: Option<NodeId>,
    log: Vec<Entry>,
    // Volatile: lost in a crash and rebuilt.
    role: Role,
    /// Highest index known to be committed.
    commit: u64,
    /// Highest index applied to `kv`.
    applied: u64,
    kv: BTreeMap<String, String>,
    /// The leader this server last heard from in its current term.
    leader: Option<NodeId>,
    election_timer: Option<TimerId>,
    heartbeat_timer: Option<TimerId>,
    /// Durable state changed in this handler and must be saved.
    dirty: bool,
    /// When we last heard from the current leader (or restarted), on our own
    /// clock. Only `lease_reads` uses it.
    last_heard: Option<Time>,
}

impl RaftNode {
    pub(crate) fn new(id: NodeId, peers: &[NodeId], bugs: Bugs) -> Self {
        RaftNode {
            id,
            peers: peers.to_vec(),
            bugs,
            term: 0,
            voted_for: None,
            log: Vec::new(),
            role: Role::Follower,
            commit: 0,
            applied: 0,
            kv: BTreeMap::new(),
            leader: None,
            election_timer: None,
            heartbeat_timer: None,
            dirty: false,
            last_heard: None,
        }
    }

    // ----- read-only views, for invariants and tests -----

    pub(crate) fn term(&self) -> u64 {
        self.term
    }
    #[cfg(test)]
    pub(crate) fn voted_for(&self) -> Option<NodeId> {
        self.voted_for
    }
    pub(crate) fn is_leader(&self) -> bool {
        matches!(self.role, Role::Leader { .. })
    }
    pub(crate) fn log(&self) -> &[Entry] {
        &self.log
    }
    pub(crate) fn commit(&self) -> u64 {
        self.commit
    }
    pub(crate) fn applied(&self) -> u64 {
        self.applied
    }
    #[cfg(test)]
    pub(crate) fn kv(&self) -> &BTreeMap<String, String> {
        &self.kv
    }

    // ----- helpers -----

    /// Votes (or matching servers, counting the leader) needed to win.
    fn majority(&self) -> usize {
        let cluster = self.peers.len() + 1; // 5 servers need 3, 4 need 3, 1 needs 1
        cluster / 2 + 1
    }

    fn last_index(&self) -> u64 {
        self.log.len() as u64
    }

    /// Term of the entry at `index`; 0 for index 0 (before the log).
    fn term_at(&self, index: u64) -> u64 {
        match index {
            0 => 0,
            i => self.log[i as usize - 1].term,
        }
    }

    /// Save the durable state if it changed: write it, then fsync.
    fn finish(&mut self, ctx: &mut Ctx<Self>) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        let state = DurableRef {
            term: self.term,
            voted_for: self.voted_for,
            log: &self.log,
        };
        let bytes = serde_json::to_vec(&state).expect("raft state serializes");
        ctx.disk().write(STATE, bytes);
        if !self.bugs.skip_fsync {
            ctx.disk().fsync();
        }
    }

    fn reset_election_timer(&mut self, ctx: &mut Ctx<Self>) {
        if let Some(id) = self.election_timer.take() {
            ctx.cancel_timer(id);
        }
        let wait = ctx.rand_range(ELECTION_MIN_MS..ELECTION_MAX_MS + 1);
        self.election_timer = Some(ctx.set_timer(Duration::millis(wait), Timer::Election));
    }

    /// A newer term exists: adopt it and follow. A leader that steps down
    /// forgets the commands it was waiting on (they stay pending) and needs an
    /// election timer again.
    fn step_down(&mut self, ctx: &mut Ctx<Self>, term: u64) {
        if term > self.term {
            self.term = term;
            if !self.bugs.keep_vote_on_new_term {
                self.voted_for = None;
            }
            self.leader = None;
            self.dirty = true;
        }
        if let Role::Leader { .. } = self.role {
            if let Some(id) = self.heartbeat_timer.take() {
                ctx.cancel_timer(id);
            }
            self.reset_election_timer(ctx);
        }
        self.role = Role::Follower;
    }

    // ----- elections -----

    fn start_election(&mut self, ctx: &mut Ctx<Self>) {
        self.term += 1;
        self.voted_for = Some(self.id);
        self.leader = None;
        self.dirty = true;
        self.role = Role::Candidate {
            votes: BTreeSet::from([self.id]),
        };
        self.reset_election_timer(ctx);
        if self.majority() == 1 {
            return self.become_leader(ctx);
        }
        let (last_index, last_term) = (self.last_index(), self.term_at(self.last_index()));
        for &peer in &self.peers {
            ctx.send(
                peer,
                Msg::RequestVote {
                    term: self.term,
                    last_index,
                    last_term,
                },
            );
        }
    }

    /// Is a candidate's log at least as up to date as ours? (Raft 5.4.1.)
    /// This is what keeps committed entries in every future leader's log.
    fn up_to_date(&self, last_index: u64, last_term: u64) -> bool {
        let my_term = self.term_at(self.last_index());
        last_term > my_term || (last_term == my_term && last_index >= self.last_index())
    }

    fn on_request_vote(
        &mut self,
        ctx: &mut Ctx<Self>,
        from: NodeId,
        term: u64,
        last_index: u64,
        last_term: u64,
    ) {
        let free = self.voted_for.is_none() || self.voted_for == Some(from) || self.bugs.vote_twice;
        let log_ok = self.bugs.skip_vote_log_check || self.up_to_date(last_index, last_term);
        let granted = term == self.term && free && log_ok;
        if granted {
            self.voted_for = Some(from);
            self.dirty = true; // the vote is durable before the reply leaves
            self.reset_election_timer(ctx);
        }
        ctx.send(
            from,
            Msg::Vote {
                term: self.term,
                granted,
            },
        );
    }

    fn on_vote(&mut self, ctx: &mut Ctx<Self>, from: NodeId, term: u64, granted: bool) {
        let majority = self.majority();
        if let Role::Candidate { votes } = &mut self.role
            && term == self.term
            && granted
        {
            votes.insert(from);
            if votes.len() >= majority {
                self.become_leader(ctx);
            }
        }
    }

    fn become_leader(&mut self, ctx: &mut Ctx<Self>) {
        if let Some(id) = self.election_timer.take() {
            ctx.cancel_timer(id);
        }
        let next_index = self.last_index() + 1;
        self.role = Role::Leader {
            next: self.peers.iter().map(|&p| (p, next_index)).collect(),
            matched: self.peers.iter().map(|&p| (p, 0)).collect(),
            waiting: BTreeMap::new(),
            rounds: BTreeMap::new(),
            next_round: 0,
            lease_until: None,
        };
        self.leader = Some(self.id);
        ctx.note(format!("leader for term {}", self.term));
        // A no-op of our own term lets us commit everything before it (5.4.2).
        self.append(Command::Noop);
        self.broadcast(ctx);
        self.heartbeat_timer = Some(ctx.set_timer(HEARTBEAT, Timer::Heartbeat));
        self.advance_commit(ctx); // a one-server cluster commits at once
    }

    // ----- replication -----

    /// Leader: add an entry of the current term to the log. Returns its index.
    fn append(&mut self, command: Command) -> u64 {
        self.log.push(Entry {
            term: self.term,
            command,
        });
        self.dirty = true;
        self.last_index()
    }

    fn broadcast(&mut self, ctx: &mut Ctx<Self>) {
        let round = self.start_round(ctx);
        for peer in self.peers.clone() {
            self.send_append(ctx, peer, round);
        }
    }

    /// `lease_reads`: a broadcast is a heartbeat round. Note its start on our
    /// clock; once a majority answers, the lease runs from there. Rounds too
    /// old to extend the lease are dropped.
    fn start_round(&mut self, ctx: &mut Ctx<Self>) -> Option<u64> {
        if !self.bugs.lease_reads {
            return None;
        }
        let now = ctx.now();
        let alone = self.majority() == 1;
        let Role::Leader {
            rounds,
            next_round,
            lease_until,
            ..
        } = &mut self.role
        else {
            return None;
        };
        rounds.retain(|_, (start, _)| *start + LEASE > now);
        let round = *next_round;
        *next_round += 1;
        if alone {
            *lease_until = Some(now + LEASE); // we are the whole majority
        } else {
            rounds.insert(round, (now, BTreeSet::new()));
        }
        Some(round)
    }

    /// `lease_reads`: `from` answered heartbeat `round` in our term. If that
    /// makes a majority, hold the lease until the round's start + `LEASE`.
    fn count_ack(&mut self, from: NodeId, round: u64) {
        let majority = self.majority();
        let Role::Leader {
            rounds,
            lease_until,
            ..
        } = &mut self.role
        else {
            return;
        };
        let Some((start, acks)) = rounds.get_mut(&round) else {
            return;
        };
        acks.insert(from);
        if acks.len() + 1 >= majority {
            let until = *start + LEASE;
            *lease_until = Some(lease_until.map_or(until, |u| u.max(until)));
            // Older rounds started earlier: they cannot extend it further.
            rounds.retain(|&r, _| r > round);
        }
    }

    /// `lease_reads`: may we answer a read from our own map now? Only within
    /// the lease, and only once an entry of our own term is committed (until
    /// then our map may lack entries an earlier leader committed).
    fn lease_holds(&self, now: Time) -> bool {
        let Role::Leader { lease_until, .. } = &self.role else {
            return false;
        };
        lease_until.is_some_and(|until| now < until) && self.term_at(self.commit) == self.term
    }

    /// `lease_reads`: ignore RequestVote while we lead, or for a minimum
    /// election timeout after hearing from our leader or restarting (Raft
    /// dissertation, section 4.2.3). This is what stops a rival from winning
    /// while a leader's lease holds.
    fn refuses_votes(&self, now: Time) -> bool {
        self.is_leader()
            || self
                .last_heard
                .is_some_and(|t| now < t + NO_VOTES_AFTER_LEADER)
    }

    /// Leader: send `to` the entries it is missing (or a heartbeat).
    fn send_append(&self, ctx: &mut Ctx<Self>, to: NodeId, round: Option<u64>) {
        let Role::Leader { next, .. } = &self.role else {
            return;
        };
        let next = next[&to];
        let prev_index = next - 1;
        let entries = self.log[prev_index as usize..]
            .iter()
            .take(MAX_BATCH)
            .cloned()
            .collect();
        ctx.send(
            to,
            Msg::AppendEntries {
                term: self.term,
                prev_index,
                prev_term: self.term_at(prev_index),
                entries,
                commit: self.commit,
                round,
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn on_append_entries(
        &mut self,
        ctx: &mut Ctx<Self>,
        from: NodeId,
        term: u64,
        prev_index: u64,
        prev_term: u64,
        entries: Vec<Entry>,
        commit: u64,
        round: Option<u64>,
    ) {
        let reply = |ctx: &mut Ctx<Self>, term, success, matched| {
            ctx.send(
                from,
                Msg::Appended {
                    term,
                    success,
                    matched,
                    round,
                },
            );
        };
        if term < self.term {
            return reply(ctx, self.term, false, 0); // an old leader: tell it the term
        }
        // `term == self.term` here: `from` is this term's leader.
        if !matches!(self.role, Role::Follower) {
            self.step_down(ctx, term);
        }
        self.leader = Some(from);
        self.last_heard = Some(ctx.now());
        self.reset_election_timer(ctx);

        // The consistency check: our log must hold the leader's entry at
        // `prev_index`. If not, refuse, and say how long our log is so the
        // leader can back up quickly.
        let has_prev = prev_index <= self.last_index();
        let consistent =
            has_prev && (self.bugs.skip_prev_check || self.term_at(prev_index) == prev_term);
        if !consistent {
            return reply(ctx, self.term, false, self.last_index());
        }

        // The leader vouches for its log up to here; entries we hold beyond it
        // may still be wrong, so this is all we can claim to match.
        let vouched = prev_index + entries.len() as u64;
        // Merge: skip entries we already have; at the first conflict, drop our
        // entry and everything after it, then take the leader's.
        for (offset, entry) in entries.into_iter().enumerate() {
            let index = prev_index + 1 + offset as u64;
            if index <= self.last_index() {
                if self.term_at(index) == entry.term {
                    continue;
                }
                self.log.truncate(index as usize - 1);
            }
            self.log.push(entry);
            self.dirty = true;
        }
        // Commit what the leader has committed, as far as we match it.
        let known = if self.bugs.commit_unvouched {
            self.last_index()
        } else {
            vouched
        };
        self.commit = self.commit.max(commit.min(known));
        self.apply(ctx);
        reply(ctx, self.term, true, vouched);
    }

    fn on_appended(
        &mut self,
        ctx: &mut Ctx<Self>,
        from: NodeId,
        term: u64,
        success: bool,
        matched: u64,
        round: Option<u64>,
    ) {
        if term != self.term && !self.bugs.accept_stale_appended {
            return; // a reply from an older term
        }
        // Any answer in our term means `from` accepted us as leader when it
        // got that round, success or not.
        if let Some(round) = round
            && term == self.term
            && self.bugs.lease_reads
        {
            self.count_ack(from, round);
        }
        let Role::Leader {
            next, matched: m, ..
        } = &mut self.role
        else {
            return;
        };
        let more = if success {
            if term != self.term && matched > m.get(&from).copied().unwrap_or(0) {
                // Only reachable with `accept_stale_appended`: say so in the trace.
                ctx.note(format!("{STALE_NOTE} from term {term}"));
            }
            let have = m.entry(from).or_default();
            *have = (*have).max(matched);
            next.insert(from, *have + 1);
            *have < self.log.len() as u64
        } else {
            // Back up one step, or straight to just after the follower's log end.
            let n = next.entry(from).or_insert(1);
            *n = (*n - 1).min(matched + 1).max(1);
            true
        };
        if success {
            self.advance_commit(ctx);
        }
        if more {
            self.send_append(ctx, from, None); // keep going until it has everything
        }
    }

    /// Leader: commit the highest index stored on a majority, but only if that
    /// entry is from the current term (5.4.2: counting replicas is not enough
    /// for entries of older terms; the paper's Figure 8 shows why).
    /// `commit_old_terms_by_count` drops that check.
    fn advance_commit(&mut self, ctx: &mut Ctx<Self>) {
        let Role::Leader { matched, .. } = &self.role else {
            return;
        };
        let majority = self.majority();
        for n in (self.commit + 1..=self.last_index()).rev() {
            if self.term_at(n) != self.term && !self.bugs.commit_old_terms_by_count {
                break; // older entries cannot be committed by counting
            }
            let stored = 1 + matched.values().filter(|&&m| m >= n).count();
            if stored >= majority {
                self.commit = n;
                break;
            }
        }
        self.apply(ctx);
    }

    /// Apply committed entries to the KV map, in order. The leader answers the
    /// clients whose commands it appended.
    fn apply(&mut self, ctx: &mut Ctx<Self>) {
        let upto = if self.bugs.apply_uncommitted {
            self.last_index().max(self.commit)
        } else {
            self.commit
        };
        while self.applied < upto {
            self.applied += 1;
            let Command::Client { id, request } = &self.log[self.applied as usize - 1].command
            else {
                continue;
            };
            let (id, response) = (*id, execute(&mut self.kv, request));
            if let Role::Leader { waiting, .. } = &mut self.role
                && waiting.get(&self.applied) == Some(&id)
            {
                waiting.remove(&self.applied);
                ctx.respond(id, response);
            }
        }
    }
}

/// Run one command against the map.
pub(crate) fn execute(kv: &mut BTreeMap<String, String>, request: &Request) -> Response {
    match request {
        Request::Get { key } => Response::Value(kv.get(key).cloned()),
        Request::Put { key, value } => {
            kv.insert(key.clone(), value.clone());
            Response::Ok
        }
        Request::Cas { key, expected, new } => {
            let current = kv.get(key).cloned();
            if current == *expected {
                kv.insert(key.clone(), new.clone());
                Response::Ok
            } else {
                Response::CasFailed { current }
            }
        }
    }
}

impl Node for RaftNode {
    type Msg = Msg;
    type Timer = Timer;
    type Request = Request;
    type Response = Response;

    fn on_start(&mut self, ctx: &mut Ctx<Self>) {
        self.reset_election_timer(ctx);
    }

    /// Reload term, vote and log; everything else starts over. The KV map is
    /// rebuilt by re-applying entries once the commit index is learned again.
    fn on_restart(&mut self, ctx: &mut Ctx<Self>) {
        let durable: Durable = ctx.disk().read_json(STATE).unwrap_or_default();
        self.term = durable.term;
        self.voted_for = if self.bugs.forget_vote_on_restart {
            None
        } else {
            durable.voted_for
        };
        self.log = durable.log;
        // We may have acknowledged a leader's heartbeat just before the
        // crash, so refuse votes for a while as if we had just heard from it.
        if self.bugs.lease_reads {
            self.last_heard = Some(ctx.now());
        }
        self.reset_election_timer(ctx);
    }

    fn on_message(&mut self, ctx: &mut Ctx<Self>, from: NodeId, msg: Msg) {
        if self.bugs.lease_reads
            && matches!(msg, Msg::RequestVote { .. })
            && self.refuses_votes(ctx.now())
        {
            return; // not even its term: ignoring a message is always safe
        }
        if msg.term() > self.term {
            self.step_down(ctx, msg.term());
        }
        match msg {
            Msg::RequestVote {
                term,
                last_index,
                last_term,
            } => self.on_request_vote(ctx, from, term, last_index, last_term),
            Msg::Vote { term, granted } => self.on_vote(ctx, from, term, granted),
            Msg::AppendEntries {
                term,
                prev_index,
                prev_term,
                entries,
                commit,
                round,
            } => self.on_append_entries(
                ctx, from, term, prev_index, prev_term, entries, commit, round,
            ),
            Msg::Appended {
                term,
                success,
                matched,
                round,
            } => self.on_appended(ctx, from, term, success, matched, round),
        }
        self.finish(ctx);
    }

    /// A leader appends the command and answers once it is applied (with
    /// `stale_reads`, a `Get` is answered at once instead). Anyone
    /// else answers `NotLeader` at once, and only then: the command was not
    /// appended, so the client may safely try elsewhere.
    fn on_request(&mut self, ctx: &mut Ctx<Self>, id: RequestId, request: Request) {
        if !self.is_leader() {
            ctx.respond(id, Response::NotLeader { hint: self.leader });
            return;
        }
        if self.bugs.stale_reads
            && let Request::Get { key } = &request
        {
            // The shortcut: answer from our own map without asking anyone. A
            // leader that was deposed without hearing of it, or a new leader
            // that has not yet applied its predecessor's last writes, answers
            // with an old value.
            ctx.respond(id, Response::Value(self.kv.get(key).cloned()));
            return;
        }
        if self.bugs.lease_reads
            && let Request::Get { key } = &request
            && self.lease_holds(ctx.now())
        {
            // While the lease holds no other server can be leader, so our
            // map has every committed write (if the clocks are good).
            ctx.note(format!("{LEASE_NOTE}: client {} op {}", id.client.0, id.op));
            ctx.respond(id, Response::Value(self.kv.get(key).cloned()));
            return;
        }
        let index = self.append(Command::Client { id, request });
        if let Role::Leader { waiting, .. } = &mut self.role {
            waiting.insert(index, id);
        }
        self.broadcast(ctx);
        self.advance_commit(ctx); // a one-server cluster commits at once
        self.finish(ctx);
    }

    fn on_timer(&mut self, ctx: &mut Ctx<Self>, timer: Timer) {
        match timer {
            Timer::Election => {
                self.election_timer = None; // it just fired
                if !self.is_leader() {
                    self.start_election(ctx);
                }
            }
            Timer::Heartbeat => {
                self.heartbeat_timer = None;
                if self.is_leader() {
                    self.broadcast(ctx);
                    self.heartbeat_timer = Some(ctx.set_timer(HEARTBEAT, Timer::Heartbeat));
                }
            }
        }
        self.finish(ctx);
    }

    fn describe(&self) -> Value {
        let role = match self.role {
            Role::Follower => "follower",
            Role::Candidate { .. } => "candidate",
            Role::Leader { .. } => "leader",
        };
        json!({
            "role": role,
            "term": self.term,
            "voted_for": self.voted_for,
            "leader": self.leader,
            "log": self.log.len(),
            "last_term": self.term_at(self.last_index()),
            "commit": self.commit,
            "applied": self.applied,
            "kv": self.kv,
        })
    }
}
