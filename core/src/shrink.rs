//! Shrinking: turn a failing scenario into a small one that fails the same way.
//!
//! A random scenario that breaks an invariant usually carries a dozen faults,
//! most of which have nothing to do with the bug. The shrinker deletes them in
//! chunks (the "ddmin" idea: try big chunks first, then halve the chunk size)
//! and keeps a deletion only if the run still breaks the **same** invariant.
//! Because every run is deterministic, so is the shrinker: the same input and
//! the same build always give the same result.
//!
//! The shrinker knows nothing about apps. It is handed a function that runs a
//! scenario and says how (or whether) it failed.

use crate::scenario::Scenario;
use crate::sim::Outcome;
use crate::time::Time;

/// How a run failed: which invariant broke, and when.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub invariant: String,
    pub time: Time,
}

impl Failure {
    /// The failure an outcome reports, if it is a violation. `EventLimit` is
    /// not an invariant failure, so it gives `None`.
    pub fn of(outcome: &Outcome) -> Option<Failure> {
        match outcome {
            Outcome::Violation {
                invariant, time, ..
            } => Some(Failure {
                invariant: invariant.clone(),
                time: *time,
            }),
            _ => None,
        }
    }
}

/// Shrink `scenario`, which must fail. `run` executes a scenario and returns
/// its failure, or `None` if it passes.
///
/// 1. Confirm the input fails.
/// 2. If there are at most [`SUBSET_SEARCH_MAX_FAULTS`] faults, look for the
///    smallest failing set of up to [`SUBSET_SEARCH_MAX_SIZE`] of them.
/// 3. Remove faults, then client operations, in shrinking chunks, keeping a
///    removal only if the same invariant still fails. Repeat until neither
///    pass removes anything.
/// 4. Lower the deadline to the violation time, if that still fails the same way.
///
/// The result never has more faults or operations, nor a later deadline.
pub fn shrink<R: Clone>(
    scenario: &Scenario<R>,
    mut run: impl FnMut(&Scenario<R>) -> Option<Failure>,
) -> Result<Scenario<R>, String> {
    let Some(target) = run(scenario) else {
        return Err("the scenario does not fail, so there is nothing to shrink".into());
    };
    // A candidate is acceptable if it breaks the invariant we started with.
    let mut same_failure = |s: &Scenario<R>| run(s).filter(|f| f.invariant == target.invariant);

    let mut best = scenario.clone();

    // Chunk removal can get stuck: if fault 0 alone causes the failure, but so
    // do faults 6..=9 together, removing the first half (which holds fault 0)
    // still fails, and the result is four faults instead of one. Trying small
    // sets directly finds the one. 20 faults means at most 1,351 runs.
    if best.faults.len() <= SUBSET_SEARCH_MAX_FAULTS
        && let Some(faults) = smallest_subset(&best.faults, SUBSET_SEARCH_MAX_SIZE, |faults| {
            let candidate = Scenario {
                faults: faults.to_vec(),
                ..best.clone()
            };
            same_failure(&candidate).is_some()
        })
    {
        best.faults = faults;
    }

    loop {
        let before = (best.faults.len(), best.ops.len());
        best.faults = reduce(&best.faults, |faults| {
            let candidate = Scenario {
                faults: faults.to_vec(),
                ..best.clone()
            };
            same_failure(&candidate).is_some()
        });
        best.ops = reduce(&best.ops, |ops| {
            let candidate = Scenario {
                ops: ops.to_vec(),
                ..best.clone()
            };
            same_failure(&candidate).is_some()
        });
        if (best.faults.len(), best.ops.len()) == before {
            break; // a full round removed nothing: done
        }
    }

    // Nothing after the violation matters, so end the run there. The run
    // processes every event at the deadline itself, so it should fail just as
    // before; check rather than assume.
    if let Some(failure) = same_failure(&best)
        && failure.time < best.deadline
    {
        let earlier = Scenario {
            deadline: failure.time,
            ..best.clone()
        };
        if same_failure(&earlier).is_some() {
            best = earlier;
        }
    }
    Ok(best)
}

/// The subset search runs only on scenarios with at most this many faults.
pub const SUBSET_SEARCH_MAX_FAULTS: usize = 20;
/// The largest subset the subset search tries.
pub const SUBSET_SEARCH_MAX_SIZE: usize = 3;

/// The first subset of `items` for which `keep` is true, trying every subset of
/// size 0, then 1, and so on up to `max_size`. Within a size, subsets come in
/// index order: {0,1}, {0,2}, ..., {1,2}, ... Each subset keeps the items'
/// original order. `None` if no subset that small works.
fn smallest_subset<T: Clone>(
    items: &[T],
    max_size: usize,
    mut keep: impl FnMut(&[T]) -> bool,
) -> Option<Vec<T>> {
    let n = items.len();
    for size in 0..=max_size.min(n) {
        // `picked` holds the chosen indices, always increasing.
        let mut picked: Vec<usize> = (0..size).collect();
        loop {
            let subset: Vec<T> = picked.iter().map(|&i| items[i].clone()).collect();
            if keep(&subset) {
                return Some(subset);
            }
            // Next subset in index order: bump the rightmost index that still
            // has room, and put the ones after it right behind it.
            let Some(i) = (0..size).rev().find(|&i| picked[i] < n - size + i) else {
                break; // that was the last subset of this size
            };
            picked[i] += 1;
            for j in i + 1..size {
                picked[j] = picked[j - 1] + 1;
            }
        }
    }
    None
}

/// Remove as many items as possible while `keep` says the rest still fails.
///
/// Try removing one chunk at a time, starting with the whole list and halving
/// the chunk size down to single items. After a successful removal, the next
/// chunk slides into the same position, so it is tried at once. The final
/// round uses chunks of one, so no single remaining item can be removed.
fn reduce<T: Clone>(items: &[T], mut keep: impl FnMut(&[T]) -> bool) -> Vec<T> {
    let mut items = items.to_vec();
    let mut chunk = items.len();
    while chunk > 0 {
        let mut start = 0;
        while start < items.len() {
            let end = (start + chunk).min(items.len());
            let candidate: Vec<T> = items[..start]
                .iter()
                .chain(&items[end..])
                .cloned()
                .collect();
            if keep(&candidate) {
                items = candidate;
            } else {
                start = end;
            }
        }
        chunk /= 2;
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subsets_come_smallest_first_then_in_index_order() {
        let mut seen = Vec::new();
        let found = smallest_subset(&[0, 1, 2, 3], 3, |s| {
            seen.push(s.to_vec());
            false
        });
        assert_eq!(found, None);
        let expected: Vec<Vec<i32>> = vec![
            vec![],
            vec![0],
            vec![1],
            vec![2],
            vec![3],
            vec![0, 1],
            vec![0, 2],
            vec![0, 3],
            vec![1, 2],
            vec![1, 3],
            vec![2, 3],
            vec![0, 1, 2],
            vec![0, 1, 3],
            vec![0, 2, 3],
            vec![1, 2, 3],
        ];
        assert_eq!(seen, expected);
    }

    #[test]
    fn subset_search_stops_at_the_first_hit_and_handles_short_lists() {
        assert_eq!(
            smallest_subset(&[5, 6, 7], 3, |s| s.contains(&6)),
            Some(vec![6])
        );
        assert_eq!(
            smallest_subset(&[5, 6], 3, |s| s.len() == 2),
            Some(vec![5, 6])
        );
        assert_eq!(smallest_subset::<u8>(&[], 3, |_| true), Some(vec![]));
        assert_eq!(smallest_subset(&[1, 2, 3, 4], 3, |s| s.len() == 4), None);
    }

    #[test]
    fn reduce_finds_the_items_that_matter() {
        // "Fails" while both 3 and 7 are present.
        let items: Vec<u32> = (0..10).collect();
        let kept = reduce(&items, |c| c.contains(&3) && c.contains(&7));
        assert_eq!(kept, vec![3, 7]);
    }

    #[test]
    fn reduce_can_remove_everything() {
        let kept = reduce(&[1, 2, 3], |_| true);
        assert!(kept.is_empty());
    }

    #[test]
    fn reduce_keeps_everything_when_every_item_matters() {
        let items = [1, 2, 3, 4, 5];
        let kept = reduce(&items, |c| c.len() == items.len());
        assert_eq!(kept, items);
    }
}
