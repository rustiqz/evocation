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
/// 2. Remove faults, then client operations, in shrinking chunks, keeping a
///    removal only if the same invariant still fails. Repeat until neither
///    pass removes anything.
/// 3. Lower the deadline to the violation time, if that still fails the same way.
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
