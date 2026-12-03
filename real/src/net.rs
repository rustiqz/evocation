//! Network faults that need root: partitions with iptables and delay and loss
//! with tc netem, all on the loopback interface (design 23).
//!
//! The driver never runs as root. Each command below runs on its own through
//! `sudo -n`, which fails at once instead of asking for a password, and
//! `ops/real-sudoers` allows exactly these commands and no others:
//!
//! - partitions: a chain `EVOCATION`, jumped to from `INPUT -i lo`, holds one
//!   DROP rule per port and direction (`--dport` for data into the port,
//!   `--sport` for what comes back). Every link has its own port (see
//!   [`crate::ports`]), so a rule cuts exactly one link. Healing flushes the
//!   chain.
//! - delay and loss: a `prio` qdisc replaces `lo`'s root. Its first three
//!   bands work as the default qdisc does; the fourth is a `netem` qdisc, and
//!   `u32` filters on ports send a node's traffic there. Ending the fault
//!   deletes the filters.
//!
//! Setup also clears what a run killed with SIGKILL left behind. One real run
//! at a time per machine: runs would share the chain and the qdisc.

use std::process::{Command, Stdio};

/// The chain holding the partition rules.
const CHAIN: &str = "EVOCATION";

/// The program in place of `sudo`: `EVOCATION_SUDO`, for tests, or `sudo`.
fn sudo_program() -> String {
    std::env::var("EVOCATION_SUDO").unwrap_or_else(|_| "sudo".to_string())
}

pub struct Net {
    sudo: String,
    /// The iptables chain exists and is jumped to: remove it at the end.
    iptables: bool,
    /// Our qdisc is on `lo`: remove it at the end.
    tc: bool,
}

impl Net {
    /// Prepare what the enabled faults need. Fails, with what to do about
    /// it, if sudo will not run the commands.
    pub fn setup(partition: bool, netem: bool) -> Result<Net, String> {
        let mut net = Net {
            sudo: sudo_program(),
            iptables: false,
            tc: false,
        };
        if partition {
            // A new chain, or the one a killed run left: empty it.
            if net.run("iptables", &["-w", "-N", CHAIN]).is_err() {
                net.run("iptables", &["-w", "-F", CHAIN]).map_err(refused)?;
            }
            net.iptables = true;
            let jump = ["INPUT", "-i", "lo", "-j", CHAIN];
            if net
                .run("iptables", &[&["-w", "-C"][..], &jump].concat())
                .is_err()
            {
                net.run("iptables", &[&["-w", "-I"][..], &jump].concat())
                    .map_err(refused)?;
            }
        }
        if netem {
            // `replace` also drops the filters and netem of a killed run.
            net.run(
                "tc",
                &[
                    "qdisc", "replace", "dev", "lo", "root", "handle", "1:", "prio", "bands", "4",
                ],
            )
            .map_err(refused)?;
            net.tc = true;
        }
        Ok(net)
    }

    /// Drop all traffic on `ports`, both ways.
    pub fn cut(&mut self, ports: &[u16]) -> Result<(), String> {
        for port in ports {
            let port = port.to_string();
            for side in ["--dport", "--sport"] {
                self.run(
                    "iptables",
                    &["-w", "-A", CHAIN, "-p", "tcp", side, &port, "-j", "DROP"],
                )?;
            }
        }
        Ok(())
    }

    /// Remove every partition rule.
    pub fn heal(&mut self) -> Result<(), String> {
        self.run("iptables", &["-w", "-F", CHAIN])
    }

    /// Delay traffic on `ports` by `delay_ms` (plus or minus `jitter_ms`) and
    /// lose `loss` percent of it.
    pub fn slow(
        &mut self,
        ports: &[u16],
        delay_ms: u64,
        jitter_ms: u64,
        loss: u64,
    ) -> Result<(), String> {
        let (delay, jitter, loss) = (
            format!("{delay_ms}ms"),
            format!("{jitter_ms}ms"),
            loss.to_string(),
        );
        self.run(
            "tc",
            &[
                "qdisc", "replace", "dev", "lo", "parent", "1:4", "handle", "40:", "netem",
                "delay", &delay, &jitter, "loss", &loss,
            ],
        )?;
        for port in ports {
            let port = port.to_string();
            for side in ["dport", "sport"] {
                self.run(
                    "tc",
                    &[
                        "filter", "add", "dev", "lo", "parent", "1:", "protocol", "ip", "prio",
                        "1", "u32", "match", "ip", side, &port, "0xffff", "flowid", "1:4",
                    ],
                )?;
            }
        }
        Ok(())
    }

    /// Send all traffic through the normal bands again.
    pub fn unslow(&mut self) -> Result<(), String> {
        self.run(
            "tc",
            &["filter", "del", "dev", "lo", "parent", "1:", "prio", "1"],
        )
    }

    /// Run `sudo -n tool args`; the error quotes the command and its stderr.
    fn run(&self, tool: &str, args: &[&str]) -> Result<(), String> {
        let shown = format!("{} -n {tool} {}", self.sudo, args.join(" "));
        let out = Command::new(&self.sudo)
            .arg("-n")
            .arg(tool)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("cannot run `{shown}`: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(format!(
                "`{shown}` failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }
}

/// The error when setup fails: most likely sudo said no.
fn refused(error: String) -> String {
    format!(
        "the partition and netem faults run iptables and tc through `sudo -n`, \
         and that failed: {error}. Install ops/real-sudoers (see ops/README.md), \
         or leave partition and netem out of --nemesis"
    )
}

impl Drop for Net {
    /// Leave `lo` as we found it, whatever happened. Errors are ignored:
    /// there is nothing left to do about them, and setup clears leftovers.
    fn drop(&mut self) {
        if self.iptables {
            let _ = self.run("iptables", &["-w", "-F", CHAIN]);
            let _ = self.run("iptables", &["-w", "-D", "INPUT", "-i", "lo", "-j", CHAIN]);
            let _ = self.run("iptables", &["-w", "-X", CHAIN]);
        }
        if self.tc {
            let _ = self.run("tc", &["qdisc", "del", "dev", "lo", "root"]);
        }
    }
}

/// True if this process is root in the initial user namespace: the driver
/// refuses to run then. Root inside a user namespace (`unshare -r`) is not
/// root on the machine, so it is allowed. Linux only; elsewhere false.
pub fn running_as_root() -> bool {
    let euid = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("Uid:"))
                .and_then(|ids| ids.split_whitespace().nth(1).map(str::to_string))
        });
    let initial_namespace = std::fs::read_to_string("/proc/self/uid_map")
        .map(|map| map.split_whitespace().collect::<Vec<_>>() == ["0", "0", "4294967295"])
        .unwrap_or(false);
    euid.as_deref() == Some("0") && initial_namespace
}
