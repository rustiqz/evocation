//! Linearizability checking: did a concurrent client history behave like
//! *some* sequence of single, instant operations?
//!
//! Each client operation is invoked at one time and answered at a later one.
//! The system is **linearizable** if every operation can be given one instant
//! inside its own window (its "linearization point") such that running the
//! operations one by one, in the order of those instants, against a simple
//! sequential model gives exactly the answers the clients saw. Two rules
//! follow:
//! - if A was answered before B was invoked, A comes first (real-time order);
//! - operations whose windows overlap may come in either order.
//!
//! The search is Wing & Gong's, with Lowe's memoization (as in Porcupine):
//! walk the history's call and return events in time order; at each step pick
//! an operation that has been called but not yet placed, place it if the model
//! accepts its answer, and backtrack when a return is reached whose operation
//! could not be placed in time. The pair (set of placed operations, model
//! state) fully determines what can still happen, so a pair seen once is never
//! explored again.
//!
//! **Pending operations** (invoked, never answered) may have taken effect at any
//! point after their invocation, or never. They have no return event, so they
//! never force a backtrack, and the search succeeds once every *answered*
//! operation is placed.
//!
//! The search is exponential in the worst case, so it runs on a **budget**. If
//! the budget runs out the verdict is [`Verdict::Unknown`], never a pass.

use crate::time::Time;
use std::collections::BTreeSet;

/// The sequential specification an implementation must match.
pub trait Model {
    /// Must be `Ord` so (placed set, state) pairs can be memoized in a
    /// `BTreeSet`.
    type State: Clone + Ord;
    type Request;
    type Response;
    fn init(&self) -> Self::State;
    /// The next state, if `resp` is a legal answer to `req` in state `s`.
    /// `resp` is `None` for a pending operation: any answer is acceptable, so
    /// return the state as if it took effect.
    fn apply(
        &self,
        s: &Self::State,
        req: &Self::Request,
        resp: Option<&Self::Response>,
    ) -> Option<Self::State>;
}

/// One client operation as the client saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Operation<Req, Resp> {
    pub invoked: Time,
    pub request: Req,
    /// When the answer arrived and what it was; `None` while pending.
    pub returned: Option<(Time, Resp)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Linearizable,
    /// No valid order exists. `longest` is the longest valid order the search
    /// found for a prefix (indexes into the history): a starting point for
    /// working out what went wrong.
    NotLinearizable {
        longest: Vec<usize>,
    },
    /// The budget ran out before the search finished. Not a pass.
    Unknown,
}

/// Check `history` against `model`.
///
/// `budget` is the work allowed, and is decremented by the work done, so one
/// budget can be shared by several calls. Each search step costs one unit per
/// 64 operations (the size of a memo entry), which bounds both time and
/// memory. Operations that ended at the same time as another began are treated
/// as concurrent: that can only accept more histories, never reject a valid one.
pub fn check<M: Model>(
    model: &M,
    history: &[Operation<M::Request, M::Response>],
    budget: &mut u64,
) -> Verdict {
    let mut list = EventList::new(history);
    let n = history.len();
    let cost = n.div_ceil(64).max(1) as u64;

    // The current partial order: placed operations, each with the state
    // before it, so a backtrack can restore it.
    let mut stack: Vec<(usize, M::State)> = Vec::new();
    let mut state = model.init();
    let mut placed = vec![0u64; n.div_ceil(64)];
    let mut seen: BTreeSet<(Vec<u64>, M::State)> = BTreeSet::new();
    let mut unplaced_answered = history.iter().filter(|o| o.returned.is_some()).count();
    let mut longest: Vec<usize> = Vec::new();

    let mut cur = list.first();
    while unplaced_answered > 0 {
        if *budget < cost {
            return Verdict::Unknown;
        }
        *budget -= cost;

        match list.event(cur) {
            // An operation that has been called: try to place it next.
            Some(Event::Call(op)) => {
                let answer = history[op].returned.as_ref().map(|(_, r)| r);
                if let Some(next) = model.apply(&state, &history[op].request, answer) {
                    flip(&mut placed, op);
                    if seen.insert((placed.clone(), next.clone())) {
                        stack.push((op, std::mem::replace(&mut state, next)));
                        list.lift(op);
                        if history[op].returned.is_some() {
                            unplaced_answered -= 1;
                        }
                        if stack.len() > longest.len() {
                            longest = stack.iter().map(|(op, _)| *op).collect();
                        }
                        cur = list.first(); // start again from the earliest event
                        continue;
                    }
                    flip(&mut placed, op); // explored before: undo
                }
                cur = list.next(cur);
            }
            // An unplaced operation returned here, so nothing later may be
            // placed before it: undo the last choice and try the one after it.
            Some(Event::Return) | None => {
                let Some((op, before)) = stack.pop() else {
                    return Verdict::NotLinearizable { longest };
                };
                state = before;
                flip(&mut placed, op);
                list.unlift(op);
                if history[op].returned.is_some() {
                    unplaced_answered += 1;
                }
                cur = list.next(list.call[op]);
            }
        }
    }
    Verdict::Linearizable
}

fn flip(bits: &mut [u64], i: usize) {
    bits[i / 64] ^= 1 << (i % 64);
}

#[derive(Clone, Copy)]
enum Event {
    Call(usize),
    Return,
}

/// The history's call and return events in time order, as a doubly linked
/// list, so placing an operation (removing its two events) and undoing that
/// are both O(1). Slot 0 is the head, slot `len + 1` the tail; events are in
/// between.
struct EventList {
    events: Vec<Event>,
    next: Vec<usize>,
    prev: Vec<usize>,
    /// Slot of each operation's call and (if answered) return.
    call: Vec<usize>,
    ret: Vec<Option<usize>>,
}

impl EventList {
    fn new<Req, Resp>(history: &[Operation<Req, Resp>]) -> Self {
        // Sort by time; at equal times calls come first (so the operations
        // count as concurrent), then by operation index for a fixed order.
        let mut order: Vec<(Time, bool, usize)> = Vec::new();
        for (i, op) in history.iter().enumerate() {
            order.push((op.invoked, false, i));
            if let Some((at, _)) = op.returned {
                order.push((at.max(op.invoked), true, i));
            }
        }
        order.sort();

        let len = order.len();
        let mut list = EventList {
            events: Vec::with_capacity(len),
            next: (1..=len + 1).chain([len + 1]).collect(),
            prev: [0].into_iter().chain(0..=len).collect(),
            call: vec![0; history.len()],
            ret: vec![None; history.len()],
        };
        for (slot, (_, is_return, op)) in (1..).zip(order) {
            if is_return {
                list.events.push(Event::Return);
                list.ret[op] = Some(slot);
            } else {
                list.events.push(Event::Call(op));
                list.call[op] = slot;
            }
        }
        list
    }

    fn first(&self) -> usize {
        self.next[0]
    }
    fn next(&self, slot: usize) -> usize {
        self.next[slot]
    }
    /// The event in `slot`, or `None` at the tail.
    fn event(&self, slot: usize) -> Option<Event> {
        self.events.get(slot.wrapping_sub(1)).copied()
    }

    fn unlink(&mut self, slot: usize) {
        let (p, n) = (self.prev[slot], self.next[slot]);
        self.next[p] = n;
        self.prev[n] = p;
    }
    /// Put back an unlinked slot. Its own links still point at its old
    /// neighbours, which holds if slots are restored in reverse order.
    fn relink(&mut self, slot: usize) {
        let (p, n) = (self.prev[slot], self.next[slot]);
        self.next[p] = slot;
        self.prev[n] = slot;
    }

    /// Remove an operation's events (it has been placed).
    fn lift(&mut self, op: usize) {
        self.unlink(self.call[op]);
        if let Some(r) = self.ret[op] {
            self.unlink(r);
        }
    }
    /// Undo `lift`, in reverse order.
    fn unlift(&mut self, op: usize) {
        if let Some(r) = self.ret[op] {
            self.relink(r);
        }
        self.relink(self.call[op]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A register holding one number: `Write(v)` answers nothing, `Read`
    /// answers the value.
    struct Register;
    #[derive(Debug)]
    enum Req {
        Write(u32),
        Read,
    }

    impl Model for Register {
        type State = u32;
        type Request = Req;
        type Response = Option<u32>;
        fn init(&self) -> u32 {
            0
        }
        fn apply(&self, s: &u32, req: &Req, resp: Option<&Option<u32>>) -> Option<u32> {
            match (req, resp) {
                (Req::Write(v), None | Some(None)) => Some(*v),
                (Req::Read, None) => Some(*s),
                (Req::Read, Some(Some(v))) if v == s => Some(*s),
                _ => None,
            }
        }
    }

    fn op(
        from: u64,
        to: Option<u64>,
        request: Req,
        answer: Option<u32>,
    ) -> Operation<Req, Option<u32>> {
        Operation {
            invoked: Time(from),
            request,
            returned: to.map(|t| (Time(t), answer)),
        }
    }
    fn write(from: u64, to: u64, v: u32) -> Operation<Req, Option<u32>> {
        op(from, Some(to), Req::Write(v), None)
    }
    fn read(from: u64, to: u64, v: u32) -> Operation<Req, Option<u32>> {
        op(from, Some(to), Req::Read, Some(v))
    }

    fn verdict(history: &[Operation<Req, Option<u32>>]) -> Verdict {
        check(&Register, history, &mut 1_000_000)
    }

    #[test]
    fn empty_and_sequential_histories_pass() {
        assert_eq!(verdict(&[]), Verdict::Linearizable);
        let h = [
            read(0, 1, 0),
            write(2, 3, 5),
            read(4, 5, 5),
            write(6, 7, 1),
            read(8, 9, 1),
        ];
        assert_eq!(verdict(&h), Verdict::Linearizable);
    }

    #[test]
    fn overlapping_operations_may_go_in_either_order() {
        // The read overlaps the write: old or new value are both fine.
        for seen in [0, 5] {
            assert_eq!(
                verdict(&[write(0, 10, 5), read(5, 15, seen)]),
                Verdict::Linearizable
            );
        }
        // But not a value nobody wrote.
        assert!(matches!(
            verdict(&[write(0, 10, 5), read(5, 15, 7)]),
            Verdict::NotLinearizable { .. }
        ));
    }

    #[test]
    fn real_time_order_is_enforced() {
        // The write finished before the read began: the read must see it.
        let h = [write(0, 10, 5), read(11, 20, 0)];
        assert!(matches!(verdict(&h), Verdict::NotLinearizable { .. }));
        // Touching windows count as concurrent.
        assert_eq!(
            verdict(&[write(0, 10, 5), read(10, 20, 0)]),
            Verdict::Linearizable
        );
    }

    #[test]
    fn needs_backtracking_to_find_the_order() {
        // Two overlapping writes; the read after both pins the order (1, then
        // 2). The search tries write 2 first (it was called first), finds the
        // read cannot follow, and has to back up.
        let h = [write(0, 10, 2), write(1, 10, 1), read(11, 12, 2)];
        assert_eq!(verdict(&h), Verdict::Linearizable);
        // A read in between that saw 1 while a later one saw 2 is fine too.
        let h = [
            write(0, 10, 2),
            write(1, 10, 1),
            read(2, 9, 1),
            read(11, 12, 2),
        ];
        assert_eq!(verdict(&h), Verdict::Linearizable);
        // Seeing 2 then 1 after both writes ended is not.
        let h = [
            write(0, 10, 2),
            write(1, 10, 1),
            read(11, 12, 2),
            read(13, 14, 1),
        ];
        assert!(matches!(verdict(&h), Verdict::NotLinearizable { .. }));
    }

    #[test]
    fn a_pending_operation_may_take_effect_or_not() {
        let pending = || op(0, None, Req::Write(5), None);
        // Seen by a later read: it took effect.
        assert_eq!(
            verdict(&[pending(), read(100, 101, 5)]),
            Verdict::Linearizable
        );
        // Not seen: it never took effect (or not yet).
        assert_eq!(
            verdict(&[pending(), read(100, 101, 0)]),
            Verdict::Linearizable
        );
        // Seen, then unseen: it cannot be undone.
        let h = [pending(), read(100, 101, 5), read(102, 103, 0)];
        assert!(matches!(verdict(&h), Verdict::NotLinearizable { .. }));
        // It cannot take effect before it was invoked.
        let h = [read(0, 1, 5), op(2, None, Req::Write(5), None)];
        assert!(matches!(verdict(&h), Verdict::NotLinearizable { .. }));
    }

    #[test]
    fn longest_is_a_valid_prefix() {
        let h = [write(0, 1, 5), read(2, 3, 5), read(4, 5, 9)];
        assert_eq!(
            verdict(&h),
            Verdict::NotLinearizable {
                longest: vec![0, 1]
            }
        );
    }

    #[test]
    fn a_small_budget_gives_unknown_never_a_pass() {
        let h: Vec<_> = (0..10)
            .map(|i| write(0, 100, i))
            .chain([read(101, 102, 7)])
            .collect();
        assert_eq!(check(&Register, &h, &mut 5), Verdict::Unknown);
        let mut budget = 1_000_000;
        assert_eq!(check(&Register, &h, &mut budget), Verdict::Linearizable);
        assert!(budget < 1_000_000, "work is charged to the budget");
    }

    #[test]
    fn memoization_keeps_concurrent_writes_affordable() {
        // 12 overlapping writes, then a read of a value none of them wrote.
        // Proving that takes every order of the writes: 12! = 479,001,600 of
        // them. Memoized, it is at most one visit per (set of writes placed,
        // last value): 12 * 2^11 = 24,576 pairs.
        let mut h: Vec<_> = (1..=12).map(|i| write(0, 100, i)).collect();
        h.push(read(101, 102, 99));
        let mut budget = 1_000_000;
        assert!(matches!(
            check(&Register, &h, &mut budget),
            Verdict::NotLinearizable { .. }
        ));
        let used = 1_000_000 - budget;
        assert!(used < 200_000, "{used} steps");
    }
}
