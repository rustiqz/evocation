//! SplitMix64: a small seeded generator for the nemesis and the client's
//! workload (no new dependency; this is not a simulation, so it need not
//! match core's RNG).

pub struct SplitMix(u64);

impl SplitMix {
    /// A generator for `seed`, with `stream` keeping different users apart.
    pub fn new(seed: u64, stream: u64) -> SplitMix {
        let mut rng = SplitMix(seed ^ 0x9e37_79b9_7f4a_7c15);
        rng.0 ^= stream.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        rng
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A value in `0..n` (`n > 0`).
    pub fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n
    }

    /// A value in `low..=high`.
    pub fn between(&mut self, low: u64, high: u64) -> u64 {
        low + self.below(high - low + 1)
    }
}
