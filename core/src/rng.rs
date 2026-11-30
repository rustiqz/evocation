//! All randomness in a run comes from here.
//!
//! Instead of one shared stream (where one extra draw shifts every later value),
//! each decision gets its own generator keyed by `(seed, domain, a, b)`. Removing
//! a fault during shrinking then only changes randomness where behaviour changed.

use rand_chacha::ChaCha8Rng;
use rand_chacha::rand_core::{RngCore, SeedableRng};

/// What a random stream is used for.
#[derive(Clone, Copy, Debug)]
pub enum Domain {
    /// Fate of one message: `a` = link, `b` = how many sent on that link before.
    Net = 1,
    /// A node's own randomness: `a` = node, `b` = incarnation.
    Node = 2,
    /// Torn-write cut point at a crash: `a` = node, `b` = incarnation.
    Crash = 3,
    /// Scenario generation.
    Scenario = 4,
    /// Swarm scenario generation: `(0, 0)` picks the fault kinds and count,
    /// `(i, 1)` draws random fault `i`.
    Swarm = 5,
}

/// The generator for one key. The four numbers fill ChaCha's 32-byte seed
/// directly, so different keys can never collide.
pub fn stream(seed: u64, domain: Domain, a: u64, b: u64) -> ChaCha8Rng {
    let mut key = [0u8; 32];
    let words = [seed, domain as u64, a, b];
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = words[i / 8].to_le_bytes()[i % 8];
    }
    ChaCha8Rng::from_seed(key)
}

/// A value in `lo..=hi`. We do this ourselves so a library upgrade cannot change
/// how seeds map to values. The modulo bias is negligible for simulation ranges.
pub fn between(rng: &mut ChaCha8Rng, lo: u64, hi: u64) -> u64 {
    let x = rng.next_u64();
    match hi.saturating_sub(lo).checked_add(1) {
        Some(span) => lo + x % span,
        None => x, // the range covers all of u64
    }
}

/// True with probability `ppm / 1_000_000`.
pub fn chance(rng: &mut ChaCha8Rng, ppm: u32) -> bool {
    between(rng, 0, 999_999) < ppm as u64
}
