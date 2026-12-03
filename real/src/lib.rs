//! Run an Evocation app on a real cluster (R9.1-R9.6, design 23).
//!
//! The simulator runs every node in one thread on virtual time. Here each
//! node is its own OS process, talking TCP on 127.0.0.1, with the monotonic
//! clock and a disk file that is fsynced and renamed. The apps' code is the
//! same: a node process drives it through `evocation_core::host`.
//!
//! - [`driver`] (`evocation real`) starts the processes, runs the nemesis
//!   (pause with SIGSTOP/SIGCONT, crash with SIGKILL and restart on the same
//!   disk), and writes the run record with the app's own verdict.
//! - [`node`] (`evocation real-node`) is one node process.
//! - [`client`] (`evocation real-client`) is raft-kv's client process: it
//!   sends the workload and prints the history the verdict judges.
//! - [`net`] adds partitions (iptables) and delay and loss (tc netem), each
//!   command through `sudo -n`; the driver itself never runs as root.
//!
//! Linux (and other Unix without the network faults): the nemesis sends
//! signals with `kill`.

// The workspace's clippy bans keep wall clocks and threads out of
// simulations. This crate is not a simulation: real time and threads are
// its job.
#![allow(clippy::disallowed_types, clippy::disallowed_methods)]

pub mod apps;
pub mod client;
pub mod disk;
pub mod driver;
pub mod frame;
pub mod net;
pub mod node;
pub mod ports;
pub mod rand;
mod signals;

pub use apps::default_nemesis;
pub use client::ClientArgs;
pub use driver::{Nemesis, Options, Record, run};
pub use node::NodeArgs;

/// Entry point of a node process (`evocation real-node`).
pub fn run_node(args: &NodeArgs) -> Result<(), String> {
    apps::run_node(args)
}

/// Entry point of the client process (`evocation real-client`).
pub fn run_client(args: &ClientArgs) -> Result<(), String> {
    apps::run_client(args)
}
