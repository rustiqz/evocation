//! The simulated network: decides each message's fate and tracks partitions.

use crate::id::Endpoint;
use crate::rng::{self, Domain};
use crate::time::Duration;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Network behaviour. Probabilities are parts per million (20_000 = 2%).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetConfig {
    pub delay_min: Duration,
    pub delay_max: Duration,
    pub drop_ppm: u32,
    /// Applies to node-to-node traffic only.
    pub dup_ppm: u32,
}

impl Default for NetConfig {
    fn default() -> Self {
        NetConfig {
            delay_min: Duration::millis(1),
            delay_max: Duration::millis(20),
            drop_ppm: 0,
            dup_ppm: 0,
        }
    }
}

type Link = (Endpoint, Endpoint); // directed: (from, to)

pub(crate) struct Network {
    seed: u64,
    pub config: NetConfig,
    /// How many partitions currently block each link (they may overlap).
    blocked: BTreeMap<Link, u32>,
    /// Messages sent so far on each link: the key for the next random stream.
    sent: BTreeMap<Link, u64>,
}

impl Network {
    pub fn new(seed: u64, config: NetConfig) -> Self {
        Network {
            seed,
            config,
            blocked: BTreeMap::new(),
            sent: BTreeMap::new(),
        }
    }

    /// The delay of every copy that will arrive: none (dropped), one, or two.
    /// Reordering needs no code: it falls out of independent delays.
    pub fn route(&mut self, from: Endpoint, to: Endpoint) -> Vec<Duration> {
        if from == to {
            return vec![self.config.delay_min]; // loopback is never faulted
        }
        let nth = self.sent.entry((from, to)).or_default();
        let link = ((from.code() as u64) << 32) | to.code() as u64;
        let mut r = rng::stream(self.seed, Domain::Net, link, *nth);
        *nth += 1;

        let c = self.config;
        // Always draw all four values, so changing a probability does not
        // change the delays.
        let dropped = rng::chance(&mut r, c.drop_ppm);
        let duplicated = rng::chance(&mut r, c.dup_ppm);
        let first = Duration(rng::between(&mut r, c.delay_min.0, c.delay_max.0));
        let second = Duration(rng::between(&mut r, c.delay_min.0, c.delay_max.0));

        let between_nodes = matches!((from, to), (Endpoint::Node(_), Endpoint::Node(_)));
        match (dropped, duplicated && between_nodes) {
            (true, _) => vec![],
            (false, true) => vec![first, second],
            (false, false) => vec![first],
        }
    }

    pub fn is_blocked(&self, from: Endpoint, to: Endpoint) -> bool {
        self.blocked.contains_key(&(from, to))
    }

    pub fn block(&mut self, links: &[Link]) {
        for &l in links {
            *self.blocked.entry(l).or_default() += 1;
        }
    }

    pub fn unblock(&mut self, links: &[Link]) {
        for l in links {
            if let Some(n) = self.blocked.get_mut(l) {
                *n -= 1;
                if *n == 0 {
                    self.blocked.remove(l);
                }
            }
        }
    }
}
