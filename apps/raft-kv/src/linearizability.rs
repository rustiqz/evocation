//! The client's view: is the history of answers linearizable?
//!
//! The four Raft invariants look inside the servers. This check looks only at
//! what clients sent and were told, and asks whether a single, non-replicated
//! map could have given the same answers with each operation taking effect at
//! one instant between its invocation and its answer (see
//! [`evocation_core::lin`]).
//!
//! - **Per key.** Linearizability is *local*: a history is linearizable if and
//!   only if the history of each key is. Checking keys one at a time keeps the
//!   search small, and each key's model is just its value.
//! - **`NotLeader`** answers are left out: the server promises it did not
//!   append the command, so the operation did not happen.
//! - **Pending** operations (no answer by the end of the run) may have taken
//!   effect at any point after their invocation, or never. Each one can
//!   double the search, so those that cannot matter are dropped first (see
//!   [`prune`]).
//!
//! It runs once, after a run that completed with the invariants intact.

use crate::{RaftNode, Request, Response};
use evocation_core::lin::{self, Model, Operation, Verdict};
use evocation_core::{HistoryEntry, Time};
use std::collections::{BTreeMap, BTreeSet};

/// Reported when no valid order exists.
pub const LINEARIZABILITY: &str = "linearizability";
/// Reported when the search ran out of budget. Not a pass, and kept apart from
/// a real violation so shrinking never trades one for the other.
pub const LINEARIZABILITY_UNKNOWN: &str = "linearizability-unknown";

/// Work allowed for one run's whole history (see [`lin::check`]). Correct
/// servers on seeds 0..2000 need at most 135 once pending operations are
/// pruned (39,533 before pruning). The limit stops hostile
/// scenarios: used up, it costs about 0.5 s and 25 MB (mostly the memo table).
pub(crate) const BUDGET: u64 = 2_000_000;

/// One key of the store: its value, or `None` while absent.
pub struct KeyModel;

impl Model for KeyModel {
    type State = Option<String>;
    type Request = Request;
    type Response = Response;

    fn init(&self) -> Option<String> {
        None
    }

    fn apply(
        &self,
        value: &Option<String>,
        req: &Request,
        resp: Option<&Response>,
    ) -> Option<Option<String>> {
        match (req, resp) {
            (Request::Get { .. }, None) => Some(value.clone()),
            (Request::Get { .. }, Some(Response::Value(seen))) if seen == value => {
                Some(value.clone())
            }
            (Request::Put { value: new, .. }, None | Some(Response::Ok)) => Some(Some(new.clone())),
            // A pending `Cas` does whatever it would have done.
            (Request::Cas { expected, new, .. }, None) => Some(if expected == value {
                Some(new.clone())
            } else {
                value.clone()
            }),
            (Request::Cas { expected, new, .. }, Some(Response::Ok)) if expected == value => {
                Some(Some(new.clone()))
            }
            (Request::Cas { expected, .. }, Some(Response::CasFailed { current }))
                if expected != value && current == value =>
            {
                Some(value.clone())
            }
            _ => None,
        }
    }
}

fn key(req: &Request) -> &str {
    match req {
        Request::Get { key } | Request::Put { key, .. } | Request::Cas { key, .. } => key,
    }
}

/// One operation, numbered (its `RequestId::op`) so a report can name it.
pub type NumberedOp = (u64, Operation<Request, Response>);

/// The operations to check: everything except `NotLeader` answers.
pub(crate) fn operations<'a>(
    history: impl Iterator<Item = &'a HistoryEntry<RaftNode>>,
) -> Vec<NumberedOp> {
    history
        .filter(|h| !matches!(h.returned, Some((_, Response::NotLeader { .. }))))
        .map(|h| {
            let op = Operation {
                invoked: h.invoked,
                request: h.request.clone(),
                returned: h.returned.clone(),
            };
            (h.id.op, op)
        })
        .collect()
}

/// Drop the pending operations of one key that cannot change the verdict.
///
/// Network storms leave many writes unanswered, and the search may have to try
/// each of them both ways: taken effect, or not. Two kinds are dropped:
/// - every unanswered `Get`;
/// - every unanswered `Put` or `Cas` whose new value appears in no answered
///   `Get` value, no `CasFailed` current value and no `Cas` expected value
///   (answered or not) on this key: a value nobody **observed**.
///
/// Why the verdict stays the same, in both directions:
/// - If the pruned history is linearizable, so is the full one: an unanswered
///   operation may always be treated as never having happened.
/// - If the full history has a valid order, remove the dropped operations from
///   it. An unanswered `Get` changes nothing. An unanswered write of an
///   unobserved value `v` leaves the key holding `v`; until something
///   overwrites `v`, no answered operation can come next (an answered `Get`
///   would return `v`, a `Cas` would expect `v` or report it as current), so
///   only unanswered operations that had no effect can (a pending `Get`, or a
///   `Cas` expecting something else, which failed). Remove those too, as never
///   having happened. The overwrite then leaves the same state as before. So a
///   value nobody saw was overwritten before anyone could see it, and the
///   order without it is valid too.
pub(crate) fn prune(ops: Vec<NumberedOp>) -> Vec<NumberedOp> {
    let mut observed: BTreeSet<&str> = BTreeSet::new();
    for (_, op) in &ops {
        if let Request::Cas {
            expected: Some(v), ..
        } = &op.request
        {
            observed.insert(v);
        }
        if let Some((_, Response::Value(Some(v)) | Response::CasFailed { current: Some(v) })) =
            &op.returned
        {
            observed.insert(v);
        }
    }
    let keep: Vec<bool> = ops
        .iter()
        .map(|(_, op)| {
            op.returned.is_some()
                || match &op.request {
                    Request::Get { .. } => false,
                    Request::Put { value: new, .. } | Request::Cas { new, .. } => {
                        observed.contains(new.as_str())
                    }
                }
        })
        .collect();
    ops.into_iter()
        .zip(keep)
        .filter_map(|(op, keep)| keep.then_some(op))
        .collect()
}

/// Check every key, sharing `budget` fairly. Each key's operations are first
/// [pruned](prune). Keys go in `BTreeMap` order, so the result is
/// deterministic. Before each key is checked it gets the
/// remaining budget divided by the number of keys still to check, and hands
/// back what it does not use, for the keys after it. So:
/// - all keys together never use more than `budget`;
/// - with `k` keys, each key gets at least `budget / k` (rounded down), so a
///   key that needs no more than that is fully checked, whatever the others do;
/// - a violation on any key wins over running out of budget on another.
///
/// The error is `(invariant, message)`.
pub(crate) fn check_operations(
    ops: &[NumberedOp],
    budget: &mut u64,
) -> Result<(), (&'static str, String)> {
    let mut by_key: BTreeMap<&str, Vec<NumberedOp>> = BTreeMap::new();
    for op in ops {
        by_key
            .entry(key(&op.1.request))
            .or_default()
            .push(op.clone());
    }
    let keys = by_key.len() as u64;
    let mut unknown = None;
    for (checked, (key, key_ops)) in (0..).zip(by_key) {
        let (numbers, list): (Vec<u64>, Vec<_>) = prune(key_ops).into_iter().unzip();
        let mut share = *budget / (keys - checked);
        *budget -= share;
        let verdict = lin::check(&KeyModel, &list, &mut share);
        *budget += share; // what this key did not use
        match verdict {
            Verdict::Linearizable => {}
            Verdict::NotLinearizable { longest } => {
                return Err((LINEARIZABILITY, explain(key, &numbers, &list, &longest)));
            }
            Verdict::Unknown => {
                unknown.get_or_insert_with(|| {
                    format!(
                        "key {key:?}: the search ran out of its share of the budget on \
                         its {} operations (after pruning), so linearizability is not shown",
                        list.len()
                    )
                });
            }
        }
    }
    match unknown {
        Some(message) => Err((LINEARIZABILITY_UNKNOWN, message)),
        None => Ok(()),
    }
}

/// The client history of a finished run, checked with the default budget.
pub(crate) fn check_history<'a>(
    history: impl Iterator<Item = &'a HistoryEntry<RaftNode>>,
) -> Result<(), (&'static str, String)> {
    let mut budget = BUDGET;
    check_operations(&operations(history), &mut budget)
}

/// A client history recorded outside the simulator (the real cluster's
/// client process, R9.3): each operation with its number. Same rules as
/// [`check_history`]: `NotLeader` answers are left out, pending operations
/// pruned, the same budget.
pub fn check_real(ops: Vec<NumberedOp>) -> Result<(), (&'static str, String)> {
    let ops: Vec<NumberedOp> = ops
        .into_iter()
        .filter(|(_, op)| !matches!(op.returned, Some((_, Response::NotLeader { .. }))))
        .collect();
    let mut budget = BUDGET;
    check_operations(&ops, &mut budget)
}

/// A violation report: the longest valid order found, then the answered
/// operations it could not fit in.
fn explain(
    key: &str,
    numbers: &[u64],
    list: &[Operation<Request, Response>],
    longest: &[usize],
) -> String {
    let show = |i: usize| describe(numbers[i], &list[i]);
    let placed: Vec<String> = longest.iter().map(|&i| show(i)).collect();
    let stuck: Vec<String> = (0..list.len())
        .filter(|i| list[*i].returned.is_some() && !longest.contains(i))
        .map(show)
        .collect();
    format!(
        "key {key:?}: no order of its {} operations explains the answers. \
         Longest valid order: [{}]. Then none of these fits: [{}]",
        list.len(),
        placed.join("; "),
        stuck.join("; ")
    )
}

fn describe(number: u64, op: &Operation<Request, Response>) -> String {
    let what = match &op.request {
        Request::Get { .. } => "get".to_string(),
        Request::Put { value, .. } => format!("put {value}"),
        Request::Cas { expected, new, .. } => format!("cas {expected:?} -> {new}"),
    };
    let answer = match &op.returned {
        Some((Time(at), resp)) => format!("{resp:?} at {at} us"),
        None => "pending".to_string(),
    };
    format!("op {number} {what} from {} us: {answer}", op.invoked.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Hand-built histories over one key, "a". Times are in microseconds.

    fn op(
        from: u64,
        to: Option<u64>,
        request: Request,
        response: Response,
    ) -> Operation<Request, Response> {
        Operation {
            invoked: Time(from),
            request,
            returned: to.map(|t| (Time(t), response)),
        }
    }
    fn get(from: u64, to: u64, seen: Option<&str>) -> Operation<Request, Response> {
        let request = Request::Get { key: "a".into() };
        op(
            from,
            Some(to),
            request,
            Response::Value(seen.map(Into::into)),
        )
    }
    fn put_request(value: &str) -> Request {
        Request::Put {
            key: "a".into(),
            value: value.into(),
        }
    }
    fn put(from: u64, to: u64, value: &str) -> Operation<Request, Response> {
        op(from, Some(to), put_request(value), Response::Ok)
    }
    fn cas_request(expected: Option<&str>, new: &str) -> Request {
        Request::Cas {
            key: "a".into(),
            expected: expected.map(Into::into),
            new: new.into(),
        }
    }
    fn cas(
        from: u64,
        to: u64,
        expected: Option<&str>,
        new: &str,
        response: Response,
    ) -> Operation<Request, Response> {
        op(from, Some(to), cas_request(expected, new), response)
    }
    fn failed(current: Option<&str>) -> Response {
        Response::CasFailed {
            current: current.map(Into::into),
        }
    }
    fn pending(from: u64, request: Request) -> Operation<Request, Response> {
        op(from, None, request, Response::Ok)
    }

    fn verdict(history: Vec<Operation<Request, Response>>) -> Result<(), (&'static str, String)> {
        let ops: Vec<NumberedOp> = (0..).zip(history).collect();
        let mut budget = BUDGET;
        check_operations(&ops, &mut budget)
    }
    fn passes(history: Vec<Operation<Request, Response>>) {
        assert_eq!(verdict(history), Ok(()));
    }
    fn fails(history: Vec<Operation<Request, Response>>) -> String {
        let (invariant, message) = verdict(history).unwrap_err();
        assert_eq!(invariant, LINEARIZABILITY);
        message
    }

    #[test]
    fn a_sequential_history_passes() {
        passes(vec![
            get(0, 1, None),
            put(2, 3, "x"),
            get(4, 5, Some("x")),
            cas(6, 7, Some("x"), "y", Response::Ok),
            cas(8, 9, Some("x"), "z", failed(Some("y"))),
            get(10, 11, Some("y")),
            cas(12, 13, None, "w", failed(Some("y"))),
        ]);
    }

    #[test]
    fn valid_concurrent_histories_pass() {
        // Two overlapping puts, and reads that saw them in the order y, x.
        passes(vec![
            put(0, 10, "x"),
            put(1, 10, "y"),
            get(2, 8, Some("y")),
            get(11, 12, Some("x")),
        ]);
        // Two overlapping Cas from absent: exactly one may win.
        passes(vec![
            cas(0, 10, None, "x", failed(Some("y"))),
            cas(0, 10, None, "y", Response::Ok),
            get(11, 12, Some("y")),
        ]);
        // Keys are independent.
        let mut b = put(0, 1, "x");
        b.request = Request::Put {
            key: "b".into(),
            value: "x".into(),
        };
        passes(vec![b, get(2, 3, None)]);
    }

    #[test]
    fn a_stale_read_fails() {
        // y was written and acknowledged, then a later read saw the old x.
        let message = fails(vec![put(0, 1, "x"), put(2, 3, "y"), get(4, 5, Some("x"))]);
        assert!(message.contains("key \"a\""), "{message}");
        assert!(message.contains("op 2 get"), "{message}");
    }

    #[test]
    fn a_lost_write_fails() {
        // An acknowledged put that no later read sees, with nothing else
        // writing.
        fails(vec![put(0, 1, "x"), get(2, 3, None)]);
        fails(vec![
            put(0, 1, "x"),
            put(2, 3, "y"),
            get(4, 5, Some("y")),
            get(6, 7, None),
        ]);
    }

    #[test]
    fn a_cas_against_the_wrong_value_fails() {
        // It matched a value the key did not hold.
        fails(vec![
            put(0, 1, "x"),
            cas(2, 3, Some("w"), "y", Response::Ok),
        ]);
        // It failed although the key held the expected value.
        fails(vec![
            put(0, 1, "x"),
            cas(2, 3, Some("x"), "y", failed(Some("x"))),
        ]);
        // It failed and reported a value the key did not hold.
        fails(vec![
            put(0, 1, "x"),
            cas(2, 3, Some("w"), "y", failed(Some("v"))),
        ]);
    }

    #[test]
    fn broken_real_time_order_fails() {
        // Each answer is possible on its own, but the get began after the put
        // of y was answered, so it cannot see x.
        let history = || vec![put(0, 1, "x"), put(5, 10, "y"), get(11, 20, Some("x"))];
        fails(history());
        // Shift the get to overlap the put of y, and it is fine.
        let mut overlapping = history();
        overlapping[2].invoked = Time(9);
        passes(overlapping);
    }

    #[test]
    fn a_pending_operation_may_have_taken_effect_or_not() {
        // Seen by a later read.
        passes(vec![pending(0, put_request("x")), get(5, 6, Some("x"))]);
        // Not seen.
        passes(vec![pending(0, put_request("x")), get(5, 6, None)]);
        // A pending Cas that took effect.
        passes(vec![
            put(0, 1, "x"),
            pending(2, cas_request(Some("x"), "y")),
            get(5, 6, Some("y")),
        ]);
        // Seen and then gone again: impossible.
        fails(vec![
            pending(0, put_request("x")),
            get(5, 6, Some("x")),
            get(7, 8, None),
        ]);
        // Seen before it was invoked: impossible.
        fails(vec![get(0, 1, Some("x")), pending(2, put_request("x"))]);
        // A pending Cas cannot install its value if the expected one is gone.
        fails(vec![
            put(0, 1, "z"),
            pending(2, cas_request(Some("x"), "y")),
            get(5, 6, Some("y")),
        ]);
    }

    #[test]
    fn not_leader_answers_did_not_happen() {
        let entry = |op: u64, request: Request, response: Response, at: u64| HistoryEntry {
            id: evocation_core::RequestId {
                client: evocation_core::ClientId(0),
                op,
            },
            node: evocation_core::NodeId(0),
            invoked: Time(at),
            request,
            returned: Some((Time(at + 1), response)),
        };
        let history: Vec<HistoryEntry<RaftNode>> = vec![
            entry(0, put_request("x"), Response::NotLeader { hint: None }, 0),
            entry(
                1,
                Request::Get { key: "a".into() },
                Response::Value(None),
                5,
            ),
        ];
        let ops = operations(history.iter());
        assert_eq!(ops.len(), 1);
        assert_eq!(check_history(history.iter()), Ok(()));
        // Had the put taken effect, the get could not see `None`.
        let mut as_ok = ops.clone();
        as_ok.insert(0, (0, put(0, 1, "x")));
        let mut budget = BUDGET;
        assert!(check_operations(&as_ok, &mut budget).is_err());
    }

    #[test]
    fn running_out_of_budget_is_reported_not_passed() {
        let history: Vec<NumberedOp> = (0..)
            .zip([put(0, 10, "x"), put(0, 10, "y"), get(11, 12, Some("y"))])
            .collect();
        let (invariant, message) = check_operations(&history, &mut 2).unwrap_err();
        assert_eq!(invariant, LINEARIZABILITY_UNKNOWN);
        assert!(message.contains("budget"), "{message}");
    }

    /// 300 overlapping puts on "a", then a get that saw a value none of them
    /// wrote. Proving that needs every subset of the puts: far beyond any
    /// budget, which must stop the search.
    fn hostile_key() -> Vec<Operation<Request, Response>> {
        let mut history: Vec<_> = (0..300).map(|i| put(0, 10, &format!("v{i}"))).collect();
        history.push(get(11, 12, Some("nobody")));
        history
    }

    /// Move an operation to key "b".
    fn on_b(mut op: Operation<Request, Response>) -> Operation<Request, Response> {
        match &mut op.request {
            Request::Get { key } | Request::Put { key, .. } | Request::Cas { key, .. } => {
                *key = "b".into();
            }
        }
        op
    }

    #[test]
    fn a_hostile_key_on_its_own_ends_in_unknown_and_uses_up_the_budget() {
        let ops: Vec<NumberedOp> = (0..).zip(hostile_key()).collect();
        let mut budget = BUDGET;
        let (invariant, message) = check_operations(&ops, &mut budget).unwrap_err();
        assert_eq!(invariant, LINEARIZABILITY_UNKNOWN);
        assert!(message.contains("key \"a\""), "{message}");
        assert!(budget < 5, "the budget was used up, {budget} left");
    }

    #[test]
    fn a_hostile_key_does_not_hide_a_violation_on_another_key() {
        // Key "b" has a lost write: put x, then a later get sees nothing.
        let mut history = hostile_key();
        history.push(on_b(put(0, 1, "x")));
        history.push(on_b(get(2, 3, None)));
        let ops: Vec<NumberedOp> = (0..).zip(history).collect();
        let mut budget = BUDGET;
        let (invariant, message) = check_operations(&ops, &mut budget).unwrap_err();
        assert_eq!(invariant, LINEARIZABILITY, "{message}");
        assert!(message.contains("key \"b\""), "{message}");
    }

    // ----- pruning -----

    /// Which of `history` (by position) survive pruning.
    fn kept(history: Vec<Operation<Request, Response>>) -> Vec<u64> {
        prune((0..).zip(history).collect())
            .into_iter()
            .map(|(n, _)| n)
            .collect()
    }

    #[test]
    fn pruning_drops_every_unanswered_get() {
        let pending_get = pending(0, Request::Get { key: "a".into() });
        assert_eq!(kept(vec![pending_get, get(1, 2, None)]), [1]);
    }

    #[test]
    fn pruning_drops_unanswered_writes_of_values_nobody_observed() {
        // Nothing reads x or y, so the pending put and Cas go; answered
        // operations always stay.
        let history = vec![
            pending(0, put_request("x")),
            pending(0, cas_request(None, "y")),
            put(1, 2, "z"),
            get(3, 4, Some("z")),
        ];
        assert_eq!(kept(history), [2, 3]);
    }

    #[test]
    fn pruning_keeps_an_unanswered_write_whose_value_is_observed() {
        // Read later by a Get.
        assert_eq!(
            kept(vec![pending(0, put_request("x")), get(5, 6, Some("x"))]),
            [0, 1]
        );
        // Reported by a failed Cas.
        let history = vec![
            pending(0, put_request("x")),
            cas(5, 6, Some("w"), "y", failed(Some("x"))),
        ];
        assert_eq!(kept(history), [0, 1]);
        // Only expected by a Cas, answered or not.
        let history = vec![
            pending(0, put_request("x")),
            pending(5, cas_request(Some("x"), "y")),
        ];
        assert_eq!(kept(history), [0]);
        let history = vec![
            pending(0, cas_request(None, "x")),
            cas(5, 6, Some("x"), "y", Response::Ok),
        ];
        assert_eq!(kept(history), [0, 1]);
    }

    #[test]
    fn pruning_looks_only_at_the_key_itself() {
        // "x" is read on key b, not on a: the pending put on a is not needed.
        // `check_operations` prunes per key, so the violation on a stays.
        let history = vec![
            pending(0, put_request("x")),
            on_b(put(0, 1, "x")),
            on_b(get(2, 3, Some("x"))),
            get(4, 5, Some("q")),
        ];
        let ops: Vec<NumberedOp> = (0..).zip(history).collect();
        let mut budget = BUDGET;
        let (invariant, message) = check_operations(&ops, &mut budget).unwrap_err();
        assert_eq!(invariant, LINEARIZABILITY);
        assert!(message.contains("key \"a\""), "{message}");
    }

    #[test]
    fn pruning_never_changes_the_verdict_on_100000_random_histories() {
        use evocation_core::rng::{self, Domain};
        // Small histories over one key with values from {v0, v1, v2}, many
        // operations unanswered, answers drawn at random (so many histories are
        // not linearizable). Deterministic: every draw comes from a keyed stream.
        let value = |r: &mut _| format!("v{}", rng::between(r, 0, 2));
        let maybe = |r: &mut _| (rng::between(r, 0, 3) > 0).then(|| value(r));
        let (mut pass, mut fail, mut dropped) = (0, 0, 0);
        for i in 0..100_000 {
            let mut r = rng::stream(i, Domain::Scenario, u64::MAX, 7);
            let n = rng::between(&mut r, 1, 8);
            let history: Vec<_> = (0..n)
                .map(|_| {
                    let from = rng::between(&mut r, 0, 12);
                    let to = from + rng::between(&mut r, 0, 6);
                    let (request, response) = match rng::between(&mut r, 0, 2) {
                        0 => (
                            Request::Get { key: "a".into() },
                            Response::Value(maybe(&mut r)),
                        ),
                        1 => (put_request(&value(&mut r)), Response::Ok),
                        _ => {
                            let expected = maybe(&mut r);
                            let request = cas_request(expected.as_deref(), &value(&mut r));
                            let response = match rng::between(&mut r, 0, 1) {
                                0 => Response::Ok,
                                _ => Response::CasFailed {
                                    current: maybe(&mut r),
                                },
                            };
                            (request, response)
                        }
                    };
                    let answered = rng::between(&mut r, 0, 1) == 0;
                    op(from, answered.then_some(to), request, response)
                })
                .collect();
            let pruned: Vec<_> = prune((0..).zip(history.clone()).collect())
                .into_iter()
                .map(|(_, op)| op)
                .collect();
            dropped += history.len() - pruned.len();
            let ok =
                |h: &[Operation<Request, Response>]| match lin::check(&KeyModel, h, &mut 1_000_000)
                {
                    Verdict::Linearizable => true,
                    Verdict::NotLinearizable { .. } => false,
                    Verdict::Unknown => panic!("history {i} ran out of budget"),
                };
            let before = ok(&history);
            assert_eq!(before, ok(&pruned), "history {i}: {history:?}");
            if before {
                pass += 1;
            } else {
                fail += 1;
            }
        }
        // Not vacuous: both verdicts are common, and pruning really drops.
        assert!(pass > 20_000 && fail > 20_000, "{pass} pass, {fail} fail");
        assert!(dropped > 50_000, "{dropped} dropped");
    }
}
