//! Virtual time. Nothing here ever reads a real clock.

use serde::{Deserialize, Serialize};

/// A point in virtual time, in microseconds since the simulation started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Time(pub u64);

/// A span of virtual time, in microseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Duration(pub u64);

impl Duration {
    pub const fn micros(us: u64) -> Self {
        Self(us)
    }
    pub const fn millis(ms: u64) -> Self {
        Self(ms * 1_000)
    }
    pub const fn secs(s: u64) -> Self {
        Self(s * 1_000_000)
    }
}

impl std::ops::Add<Duration> for Time {
    type Output = Time;
    fn add(self, d: Duration) -> Time {
        Time(self.0.saturating_add(d.0))
    }
}

/// Nominal clock speed: one local microsecond per true microsecond.
pub const NOMINAL_RATE_PPM: u32 = 1_000_000;

/// A node's possibly wrong clock.
///
/// `local = anchor_local + (true - anchor_true) * rate_ppm / 1_000_000`
///
/// Anchoring means a rate change bends the clock from "now" onwards instead of
/// rewriting the past.
#[derive(Clone, Copy, Debug)]
pub struct Clock {
    anchor_true: Time,
    anchor_local: Time,
    rate_ppm: u32,
}

impl Default for Clock {
    fn default() -> Self {
        Clock {
            anchor_true: Time(0),
            anchor_local: Time(0),
            rate_ppm: NOMINAL_RATE_PPM,
        }
    }
}

impl Clock {
    /// What this node believes the time is.
    pub fn local(&self, now: Time) -> Time {
        let elapsed = now.0.saturating_sub(self.anchor_true.0) as u128;
        let scaled = elapsed * self.rate_ppm as u128 / NOMINAL_RATE_PPM as u128;
        Time(self.anchor_local.0.saturating_add(scaled as u64))
    }

    /// Jump the clock by `jump_us` and run at `rate_ppm` from now on.
    pub fn skew(&mut self, now: Time, jump_us: i64, rate_ppm: u32) {
        self.anchor_local = Time(self.local(now).0.saturating_add_signed(jump_us));
        self.anchor_true = now;
        self.rate_ppm = rate_ppm.max(1); // a stopped clock would never fire timers
    }

    /// How much true time passes while this clock counts `local` (rounded up).
    pub fn to_true(&self, local: Duration) -> Duration {
        let t = (local.0 as u128 * NOMINAL_RATE_PPM as u128).div_ceil(self.rate_ppm as u128);
        Duration(t.min(u64::MAX as u128) as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_clock_runs_ahead_and_shortens_timers() {
        let mut c = Clock::default();
        c.skew(Time(1_000), 500, 2_000_000); // jump +500 us, then double speed
        assert_eq!(c.local(Time(1_000)), Time(1_500));
        assert_eq!(c.local(Time(2_000)), Time(3_500));
        assert_eq!(c.to_true(Duration(1_000)), Duration(500));
    }
}
