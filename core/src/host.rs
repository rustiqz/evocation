//! Drive a [`Node`] from outside the simulator (R9.2).
//!
//! A real runtime (the `evocation-real` crate) runs each node in its own
//! process, with a real clock, network and disk. It keeps one [`Host`] per
//! node and calls handlers through it:
//!
//! ```text
//! let out = host.call(now, &mut disk, &mut node, |n, ctx| n.on_message(ctx, from, msg));
//! if out.fsynced { /* save disk.durable() to a file, before any send */ }
//! for action in out.actions { /* send, respond, set or cancel timers, log notes */ }
//! ```
//!
//! The simulator does not use this module; its own path (`sim.rs`) is
//! unchanged, so traces and hashes stay the same.

use crate::disk::{Disk, DiskLog};
use crate::id::NodeId;
use crate::node::{Action, Ctx, Node};
use crate::rng::{self, Domain};
use crate::time::Time;
use rand_chacha::ChaCha8Rng;

/// What a `Ctx` borrows, kept between handler calls of one node process.
pub struct Host {
    id: NodeId,
    peers: Vec<NodeId>,
    rng: ChaCha8Rng,
    next_timer: u64,
}

/// What one handler call did.
pub struct Output<N: Node> {
    /// The effects it asked for, in the order it asked.
    pub actions: Vec<Action<N>>,
    /// Whether it called `fsync`. The runtime must make the durable data
    /// safe before it applies `actions`: nodes reply only after an fsync.
    pub fsynced: bool,
}

impl Host {
    /// A host for node `id` of a cluster where `peers` are the other nodes.
    /// Its randomness comes from `(seed, Domain::Node, id, incarnation)`, the
    /// key the simulator uses too; pass a new `incarnation` after each restart.
    pub fn new(id: NodeId, peers: Vec<NodeId>, seed: u64, incarnation: u64) -> Host {
        Host {
            id,
            peers,
            rng: rng::stream(seed, Domain::Node, u64::from(id.0), incarnation),
            next_timer: 0,
        }
    }

    /// Run one handler at local time `now` and collect what it did.
    pub fn call<N: Node>(
        &mut self,
        now: Time,
        disk: &mut Disk,
        node: &mut N,
        handler: impl FnOnce(&mut N, &mut Ctx<N>),
    ) -> Output<N> {
        let mut ctx = Ctx {
            id: self.id,
            peers: &self.peers,
            now,
            rng: &mut self.rng,
            disk,
            next_timer: &mut self.next_timer,
            actions: Vec::new(),
        };
        handler(node, &mut ctx);
        let actions = ctx.actions;
        // The disk log is for the simulator's trace; here only fsyncs matter.
        let fsynced = std::mem::take(&mut disk.log)
            .iter()
            .any(|entry| matches!(entry, DiskLog::Fsync));
        Output { actions, fsynced }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::{RequestId, TimerId};
    use crate::time::Duration;

    /// Echoes messages back, sets a timer per message and keeps a count on disk.
    struct Echo;

    impl Node for Echo {
        type Msg = u64;
        type Timer = u64;
        type Request = ();
        type Response = ();
        fn on_start(&mut self, ctx: &mut Ctx<Self>) {
            ctx.note("started");
        }
        fn on_restart(&mut self, _: &mut Ctx<Self>) {}
        fn on_message(&mut self, ctx: &mut Ctx<Self>, from: NodeId, msg: u64) {
            let count: u64 = ctx.disk().read_json("count").unwrap_or(0);
            ctx.disk().write_json("count", &(count + 1));
            if msg.is_multiple_of(2) {
                ctx.disk().fsync();
            }
            let noise = ctx.rand_range(0..1000);
            ctx.send(from, msg + noise);
            ctx.set_timer(Duration::millis(msg), msg);
        }
        fn on_request(&mut self, _: &mut Ctx<Self>, _: RequestId, _: ()) {}
        fn on_timer(&mut self, _: &mut Ctx<Self>, _: u64) {}
    }

    fn replies(seed: u64, incarnation: u64) -> Vec<u64> {
        let mut host = Host::new(NodeId(1), vec![NodeId(0)], seed, incarnation);
        let mut disk = Disk::default();
        (0..5)
            .map(|i| {
                let out = host.call(Time(i), &mut disk, &mut Echo, |n, ctx| {
                    n.on_message(ctx, NodeId(0), 0)
                });
                match out.actions[0] {
                    Action::Send(NodeId(0), reply) => reply,
                    _ => panic!("expected a send first"),
                }
            })
            .collect()
    }

    #[test]
    fn a_call_returns_its_actions_in_order_and_whether_it_fsynced() {
        let mut host = Host::new(NodeId(1), vec![NodeId(0), NodeId(2)], 7, 0);
        let mut disk = Disk::default();
        let out = host.call(Time(5), &mut disk, &mut Echo, |n, ctx| {
            assert_eq!(ctx.id(), NodeId(1));
            assert_eq!(ctx.peers(), &[NodeId(0), NodeId(2)]);
            assert_eq!(ctx.now(), Time(5));
            n.on_message(ctx, NodeId(2), 4);
        });
        assert!(out.fsynced);
        assert!(matches!(out.actions[0], Action::Send(NodeId(2), _)));
        assert!(matches!(
            out.actions[1],
            Action::SetTimer(TimerId(0), Duration(4_000), 4)
        ));
        assert_eq!(out.actions.len(), 2);

        // An odd message writes without fsync: the write stays pending, and
        // timer ids keep counting across calls.
        let out = host.call(Time(6), &mut disk, &mut Echo, |n, ctx| {
            n.on_message(ctx, NodeId(0), 3)
        });
        assert!(!out.fsynced);
        assert!(matches!(out.actions[1], Action::SetTimer(TimerId(1), _, 3)));
        assert_eq!(disk.read_json::<u64>("count"), Some(2));
        assert_eq!(disk.read_durable("count"), Some(&b"1"[..]));

        let out = host.call(Time(7), &mut disk, &mut Echo, |n, ctx| n.on_start(ctx));
        assert!(matches!(&out.actions[..], [Action::Note(text)] if text == "started"));
        assert!(!out.fsynced);
    }

    #[test]
    fn randomness_is_keyed_by_seed_node_and_incarnation() {
        assert_eq!(replies(7, 0), replies(7, 0));
        assert_ne!(replies(7, 0), replies(7, 1));
        assert_ne!(replies(7, 0), replies(8, 0));
    }

    #[test]
    fn the_durable_part_of_a_disk_round_trips_and_pending_writes_do_not() {
        let mut disk = Disk::default();
        disk.write("a", vec![1, 2]);
        disk.append("log", vec![3]);
        disk.fsync();
        disk.append("log", vec![4]); // never fsynced: a crash loses it
        let restored = Disk::from_durable(disk.durable().clone());
        assert_eq!(restored.read("a"), Some(vec![1, 2]));
        assert_eq!(restored.read("log"), Some(vec![3]));
        assert_eq!(restored.durable(), disk.durable());
    }
}
