//! Ctrl-C and friends: SIGINT, SIGTERM and SIGHUP only set a flag, which the
//! driver polls, so it can stop as it does on an error (kill its processes,
//! remove its network rules, delete its run directory). Only SIGKILL cannot
//! be handled.
//!
//! std has no signal API and the design allows no new crate, so this calls
//! libc's `signal` (std links libc already). The handler does the one thing
//! that is safe in a signal handler: store to an atomic. A static is the only
//! place a handler can reach; this crate is not a simulation, so the
//! determinism rules do not apply.

use std::sync::atomic::{AtomicI32, Ordering};

/// The signal that arrived, or 0.
static CAUGHT: AtomicI32 = AtomicI32::new(0);

const SIGHUP: i32 = 1;
const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;

extern "C" fn on_signal(signal: i32) {
    CAUGHT.store(signal, Ordering::SeqCst);
}

unsafe extern "C" {
    /// `sighandler_t signal(int signum, sighandler_t handler)`.
    fn signal(signum: i32, handler: extern "C" fn(i32)) -> usize;
}

/// Catch SIGINT, SIGTERM and SIGHUP from now on.
pub fn install() {
    for signum in [SIGHUP, SIGINT, SIGTERM] {
        // SAFETY: `on_signal` is async-signal-safe (one atomic store) and
        // these signal numbers are valid on Linux and macOS.
        unsafe {
            signal(signum, on_signal);
        }
    }
}

/// The name of the signal that asked us to stop, if one did.
pub fn caught() -> Option<&'static str> {
    match CAUGHT.load(Ordering::SeqCst) {
        0 => None,
        SIGHUP => Some("SIGHUP"),
        SIGINT => Some("SIGINT"),
        _ => Some("SIGTERM"),
    }
}
