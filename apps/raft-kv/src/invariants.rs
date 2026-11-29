//! The four safety properties of Raft (figure 3 of the paper), checked after
//! every event. Each one remembers what it has seen, so a crash cannot erase
//! the evidence: a leader seen once, or an entry seen committed or applied
//! once, stays on record for the whole run.
//!
//! They read live servers only. A crashed server is checked again once it
//! restarts with what it recovered from disk.

use crate::{Entry, RaftNode};
use evocation_core::{Invariant, NodeId, Simulation, World};
use std::collections::BTreeMap;

pub const ELECTION_SAFETY: &str = "election-safety";
pub const LOG_MATCHING: &str = "log-matching";
pub const LEADER_COMPLETENESS: &str = "leader-completeness";
pub const STATE_MACHINE_SAFETY: &str = "state-machine-safety";

/// Register all four, in the order the paper lists them.
pub(crate) fn add_all(sim: &mut Simulation<RaftNode>) {
    sim.add_invariant(ElectionSafety::default());
    sim.add_invariant(LogMatching);
    sim.add_invariant(LeaderCompleteness::default());
    sim.add_invariant(StateMachineSafety::default());
}

/// Every live server with its id.
fn live<'w>(world: &'w World<RaftNode>) -> impl Iterator<Item = (NodeId, &'w RaftNode)> {
    world.nodes().filter_map(|id| Some((id, world.node(id)?)))
}

/// At most one leader per term, ever.
#[derive(Default)]
pub struct ElectionSafety {
    /// The leader seen for each term.
    leaders: BTreeMap<u64, NodeId>,
}

impl Invariant<RaftNode> for ElectionSafety {
    fn name(&self) -> &str {
        ELECTION_SAFETY
    }
    fn check(&mut self, world: &World<RaftNode>) -> Result<(), String> {
        for (id, node) in live(world).filter(|(_, n)| n.is_leader()) {
            let first = *self.leaders.entry(node.term()).or_insert(id);
            if first != id {
                return Err(format!(
                    "{id:?} and {first:?} were both leader in term {}",
                    node.term()
                ));
            }
        }
        Ok(())
    }
}

/// If two logs hold an entry with the same index and term, they are identical
/// up to that index.
pub struct LogMatching;

impl Invariant<RaftNode> for LogMatching {
    fn name(&self) -> &str {
        LOG_MATCHING
    }
    fn check(&mut self, world: &World<RaftNode>) -> Result<(), String> {
        let nodes: Vec<_> = live(world).collect();
        for (i, (a, x)) in nodes.iter().enumerate() {
            for (b, y) in &nodes[i + 1..] {
                let (x, y) = (x.log(), y.log());
                // The highest index where both have an entry of the same term.
                // Identical prefixes up to it cover every lower match too.
                let shared = x.len().min(y.len());
                let Some(k) = (1..=shared).rev().find(|&k| x[k - 1].term == y[k - 1].term) else {
                    continue;
                };
                if x[..k] != y[..k] {
                    let differ = (1..=k).find(|&j| x[j - 1] != y[j - 1]).unwrap_or(k);
                    return Err(format!(
                        "{a:?} and {b:?} both have index {k} from term {}, but differ at index {differ}",
                        x[k - 1].term
                    ));
                }
            }
        }
        Ok(())
    }
}

/// A committed entry is in the log of every leader of a later term.
#[derive(Default)]
pub struct LeaderCompleteness {
    /// Every committed entry seen so far, by index (1, 2, ... with no gaps:
    /// commits are prefixes), with the term in which it was seen committed.
    committed: Vec<(Entry, u64)>,
}

impl Invariant<RaftNode> for LeaderCompleteness {
    fn name(&self) -> &str {
        LEADER_COMPLETENESS
    }
    fn check(&mut self, world: &World<RaftNode>) -> Result<(), String> {
        for (_, node) in live(world) {
            let known = self.committed.len() as u64;
            for index in known + 1..=node.commit() {
                let entry = node.log()[index as usize - 1].clone();
                self.committed.push((entry, node.term()));
            }
        }
        for (id, node) in live(world).filter(|(_, n)| n.is_leader()) {
            for (i, (entry, seen)) in self.committed.iter().enumerate() {
                // A leader of an older term may still think it leads; only
                // leaders of the commit's term or later must have the entry.
                if *seen <= node.term() && node.log().get(i) != Some(entry) {
                    return Err(format!(
                        "{id:?}, leader in term {}, lacks index {} (term {}), committed in term {seen}",
                        node.term(),
                        i + 1,
                        entry.term
                    ));
                }
            }
        }
        Ok(())
    }
}

/// No two servers ever apply different entries at the same index.
#[derive(Default)]
pub struct StateMachineSafety {
    /// The first entry seen applied at each index (1, 2, ... with no gaps).
    applied: Vec<Entry>,
}

impl Invariant<RaftNode> for StateMachineSafety {
    fn name(&self) -> &str {
        STATE_MACHINE_SAFETY
    }
    fn check(&mut self, world: &World<RaftNode>) -> Result<(), String> {
        for (id, node) in live(world) {
            let log = node.log();
            if node.applied() as usize > log.len() {
                return Err(format!(
                    "{id:?} applied up to index {} but its log ends at {}",
                    node.applied(),
                    log.len()
                ));
            }
            for (i, entry) in log[..node.applied() as usize].iter().enumerate() {
                match self.applied.get(i) {
                    None => self.applied.push(entry.clone()),
                    Some(first) if first == entry => {}
                    Some(first) => {
                        return Err(format!(
                            "{id:?} applied {entry:?} at index {}, but {first:?} was applied there before",
                            i + 1
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}
