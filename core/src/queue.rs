//! The discrete-event queue: always pops the earliest event.

use crate::time::Time;
use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;

struct Item<E> {
    time: Time,
    seq: u64,
    event: E,
}

// Order by (time, seq) only; the payload never influences ordering.
impl<E> PartialEq for Item<E> {
    fn eq(&self, o: &Self) -> bool {
        (self.time, self.seq) == (o.time, o.seq)
    }
}
impl<E> Eq for Item<E> {}
impl<E> PartialOrd for Item<E> {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl<E> Ord for Item<E> {
    fn cmp(&self, o: &Self) -> Ordering {
        (self.time, self.seq).cmp(&(o.time, o.seq))
    }
}

/// Min-queue by time. Events at the same time come out in the order pushed.
pub struct Queue<E> {
    heap: BinaryHeap<Reverse<Item<E>>>, // Reverse turns the max-heap into a min-heap
    next_seq: u64,
}

impl<E> Default for Queue<E> {
    fn default() -> Self {
        Queue {
            heap: BinaryHeap::new(),
            next_seq: 0,
        }
    }
}

impl<E> Queue<E> {
    pub fn push(&mut self, time: Time, event: E) {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.heap.push(Reverse(Item { time, seq, event }));
    }

    pub fn pop(&mut self) -> Option<(Time, E)> {
        self.heap.pop().map(|Reverse(i)| (i.time, i.event))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        /// Earliest time first; equal times in the order they were pushed.
        #[test]
        fn pops_in_time_then_push_order(times in prop::collection::vec(0u64..10, 0..50)) {
            let mut q = Queue::default();
            for (i, &t) in times.iter().enumerate() {
                q.push(Time(t), i);
            }
            let popped: Vec<_> = std::iter::from_fn(|| q.pop()).collect();
            let mut expected: Vec<_> =
                times.iter().enumerate().map(|(i, &t)| (Time(t), i)).collect();
            expected.sort();
            prop_assert_eq!(popped, expected);
        }
    }
}
