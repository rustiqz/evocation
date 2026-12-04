<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/evocation-lockup-horizontal-onDark.svg">
  <img alt="Evocation" src="docs/assets/evocation-lockup-horizontal-onLight.svg" height="48">
</picture>

# Evocation

Deterministic simulation testing for distributed algorithms: a whole cluster in one process, on virtual time, driven by one seed.

**Live playground:** https://rustiqz.github.io/evocation/

**Demo video (3 min):** https://youtu.be/3uiOH_eYcIQ

## The problem

Distributed-systems bugs hide in rare orderings of crashes, delays, pauses and partitions. On real machines you see such a bug once, in production or in a long test run, and then you cannot make it happen again. The logs show what went wrong, but not the exact interleaving that caused it.

Evocation is for engineers who build or learn consensus, distributed locks and replicated storage, and want to see those bugs happen, again and again, on demand.

## What Evocation does

- **One process, one thread, virtual time.** Every node of the cluster runs in the same process. Time jumps from event to event, so ten simulated seconds take milliseconds.
- **A simulated world.** The network drops, duplicates, delays and reorders messages, and partitions cut links. The disk loses unsynced writes on a crash, or keeps a random prefix of them (torn writes). Nodes crash, restart, pause and have skewed clocks.
- **One seed.** All randomness comes from the seed. The same seed and the same build give a byte-identical trace, so every failure replays exactly.
- **Checks.** Invariants run after every event; a linearizability checker examines the client history at the end of each run.
- **Shrinking.** A failing scenario is cut down to the few faults and operations that still break the same invariant.

The idea comes from FoundationDB's [simulation testing](https://apple.github.io/foundationdb/testing.html) and TigerBeetle's [VOPR](https://github.com/tigerbeetle/tigerbeetle/blob/main/docs/internals/vopr.md). Evocation is a lean take on the same idea, small enough to read and learn from.

## Quickstart

You need Rust 1.98 (the version CI uses) and Cargo. Run every command from the repository root.

```sh
git clone https://github.com/rustiqz/evocation.git
cd evocation
cargo build --release
cargo test --workspace
```

Hunt: check seeds 0 to 9999 of the lock service in parallel. The command reports the lowest failing seed (11), plus a replay and a shrink command for it:

```sh
target/release/evocation hunt --app lock-service --seeds 0..10000
```

Shrink seed 453 from 12 faults to 1 (a single pause), and save the result:

```sh
target/release/evocation shrink --app lock-service --seed 453 --out min.json
```

Replay the saved scenario. Every replay prints the same outcome and trace hash (`711e8d6b9d40977d` on this build):

```sh
target/release/evocation replay --app lock-service --file min.json
```

The same scenario passes once the resource checks fencing tokens:

```sh
target/release/evocation replay --app lock-service --variant fenced --file min.json
```

Run one seed and write its trace as JSON lines:

```sh
target/release/evocation run --app raft-kv --variant stale-reads --seed 53 --trace trace.jsonl
```

`evocation list` shows every app and variant. Exit codes: 0 when nothing failed, 1 when a run violated an invariant or hit the event limit, 2 for usage or input errors.

`./demo.sh` runs the whole tour (under 10 seconds on 8 cores). The full check (`./check.sh`) also needs `rustup component add clippy rustfmt` and `rustup target add wasm32-unknown-unknown`.

## Terminal viewer

Step through one run in the terminal:

```sh
target/release/evocation tui --app lock-service --seed 11
target/release/evocation tui --app raft-kv --variant figure-8 --file apps/raft-kv/scenarios/figure-8.json
```

The scenario runs once. The viewer then walks its finished trace and simulates nothing again:
- **Top:** a banner names the violated invariant and its time, or says the run passed.
- **Left:** the event timeline.
- **Right:** each node's status, role and state at the cursor.

Keys:
- **Up/Down or j/k:** one event.
- **PgUp/PgDn:** one page.
- **Home/End:** first or last event.
- **v:** the violation.
- **t:** type a time in ms, then Enter, to jump there.
- **q, Esc or Ctrl-C:** quit.

## MCP server

`evocation mcp` offers the CLI to AI agents (Kiro, Claude and others) through the [Model Context Protocol](https://modelcontextprotocol.io). It speaks JSON-RPC 2.0 on stdin and stdout, one message per line, and opens no network port. It stops when stdin closes.

```sh
target/release/evocation mcp
```

Every tool only reads: it runs simulations and may read a scenario file. It writes nothing.

| Tool | Does what | CLI equivalent |
|---|---|---|
| `list_apps` | Apps, descriptions and variants | `evocation list` |
| `run` | Outcome, trace size and hash of one scenario | `evocation run` / `replay` |
| `replay` | `run`, but only for a `scenario` or `file` | `evocation replay` |
| `hunt` | Lowest failing seed in `seeds` (at most 100,000 per call) | `evocation hunt` |
| `shrink` | Faults and ops before and after, and the shrunk scenario as JSON | `evocation shrink` |
| `trace_window` | Up to 100 entries on each side of an entry or of the violation, plus each node's last state | `evocation tui` |

Each tool takes `app`, an optional `variant` and one source: `seed` (with optional `swarm`), `scenario` (JSON, such as the scenario `shrink` returns) or `file`. A tool returns the same outcome, trace hash, lowest seed and shrink counts as the CLI, and the CLI commands that reproduce its result. A scenario given inline appears in those commands as `scenario.json`. The server keeps nothing between calls: it reruns a trace from its scenario each time.

Kiro picks the server up from `.kiro/settings/mcp.json`, which runs `cargo run --release -q -p evocation-cli -- mcp` from the repository root. Paths in `file` are relative to that root. The tests in `cli/tests/mcp.rs` start the binary, speak to it over its stdin and stdout, and compare its answers with the CLI's output.

## Hunt farm

A small droplet hunts around the clock. A systemd timer starts a tick every 10 minutes. Each tick runs `hunt --all` in swarm mode over the next chunk of seeds for each app and variant, and publishes the totals and recent finds as `farm.json` to [rustiqz/evocation-data](https://github.com/rustiqz/evocation-data). The playground's Hunt farm panel reads that file, and a click on a find replays it in the browser. If the file cannot be fetched, the panel shows a snapshot bundled with the site. The service runs as its own unprivileged user at the lowest CPU priority. Setup, hardening and operation are in [`ops/README.md`](ops/README.md).

Over about 49,000 swarm seeds per variant (the bundled snapshot), the farm found 6 of the 7 bug variants at random:
- `buggy`, `stale-reads`, `amnesia`, `lying-fsync` and `rollback` fail hundreds to thousands of times each;
- `lease-reads` failed once, on seed 13017 (`evocation run --app raft-kv --variant lease-reads --seed 13017 --swarm`);
- `figure-8` never failed: it needs the hand-built scenario.

The correct variants, `fenced` and `correct`, never failed. A seed means the same run only on the same build, so the counts start again whenever CI publishes a new binary.

## Real cluster

The same app code also runs on a real cluster. Each node is its own OS process on 127.0.0.1, with the monotonic clock and a disk file that is fsynced and renamed into place. Every link between two nodes has its own TCP port, so a firewall rule can cut exactly one link. Linux only.

```
evocation real --app lock-service --variant buggy --duration 8 --nemesis holder --out record.json
evocation real --app raft-kv --variant correct --duration 30 --nemesis random --out record.json
```

- **The nemesis** injects real faults. `--nemesis` takes `none` or a comma list:
  - `holder` pauses a lock-service locker (SIGSTOP, then SIGCONT 1 s later) right after it passes its lease check. That is past its lease, so another locker takes the lock.
  - Every 0.5 to 2 s one of the other kinds hits, drawn at random. `pause` pauses a node. `crash` kills it with SIGKILL, then starts a new process on the same disk. `partition` cuts 1 or 2 nodes off from the rest with iptables. `netem` delays and drops the traffic into one node with tc netem.
  - Shorthands: `random` is `pause,crash`, `both` is `holder,pause,crash` (lock-service's default), and `all` is every random kind. raft-kv's default is `random`.
- **Root**: `partition` and `netem` need it, and only they get it. The driver runs as a normal user, refuses to run as root, and runs each iptables and tc command through `sudo -n`. [`ops/real-sudoers`](ops/real-sudoers) allows exactly those commands. Without it, the run stops before it starts and says so. `check.sh` and CI need no root. The real network faults are tested only with `EVOCATION_REAL_ROOT=1`.
- **The client**: raft-kv gets a separate client process. Four clients send `Get`, `Put` and `Cas` to the leader they last heard of and record when each operation started and what came back. An operation with no answer within 1 s stays pending.
- **The verdict** is the app's own check. For lock-service it is no-stale-write, run on the resource's disk file. For raft-kv it is the same linearizability check the simulator uses, run on the client's history. Exit code 1 means it failed.
- **The record** (`--out`) is JSON. It holds every fault with its time (a fault still on at the end is ended and logged "end of run"), the client's operations, the verdict, counts of the nodes' events by type, the notable ones (starts, restarts, notes), and the last 100 events of each type. Every event the nodes reported goes, as it arrives, to a JSON-lines file next to the record (`record.json` gets `record.events.jsonl`). A 60 s raft-kv run with every fault reports about 275,000 events; its record is 2 MB, and the driver stays under 30 MB of memory.
- **Cleanup**: nodes start under `setpriv --pdeathsig KILL`, so if the driver dies they die with it, even a paused one. On Ctrl-C (or SIGTERM, SIGHUP, an error) the driver kills its processes, removes its network rules and deletes its run directory.

On a run checked event by event, the holder nemesis paused n3 at 0.229 s, just after n3 passed its lease check for token 1. Lockers n4 and n2 then took tokens 2 to 6 and wrote them. n3 resumed at 1.237 s and wrote token 1; buggy accepted it: "resource accepted token 1 after token 6". Fenced meets the same fault and rejects the write ("rejected stale write, token 1 (highest 5)").

A raft-kv run (correct, `--nemesis all --seed 3`, 20 s), checked against its record the same way:
- n2 had led term 1 since 0.175 s. At 1.773 s the nemesis cut n0 and n1 off from n2, n3 and n4.
- n2 still had a majority. It answered the clients' operations 123 to 233, each within 1.2 ms.
- Cut off, n1 and n0 called elections for terms 2 to 12. Two votes out of five never win.
- The heal came at 3.257 s. n1's vote requests from the cut reached n3 and n4 at 3.442 s and n2 at 3.446 s, about 185 ms late (most likely TCP's retransmission timer, which backs off during a cut). n2 stepped down to term 12.
- n1 could not win, because its log stopped at entry 103 and theirs at 216. n4 won term 13 at 3.669 s. Until then the clients got `NotLeader` (operations 234 to 249); from 3.726 s n4 answered.
- The verdict: 1,040 operations (1,023 answered, 129 of them `NotLeader`, and 17 pending), linearizable. The run also had 6 pauses, 2 crashes, 2 more partitions and 3 netem faults.

On the droplet:
- lock-service `buggy` produced a real stale write. The holder nemesis paused n3 from 0.217 to 1.220 s. The resource accepted token 4 at 0.964 s, then n3's token 1 at 1.226 s. `fenced` held under the same nemesis.
- raft-kv `correct` and `figure-8` stayed linearizable for 60 s under pauses, crashes, partitions and netem.
- Before #32, the driver kept every node event in memory, and the droplet (458 MB) killed a 60 s raft-kv run with every fault for lack of memory. Since #32, events go to the events file as they arrive and the record stays compact. Re-run on the droplet with the same seed: the driver peaked at 21 MB, the record was 961 KB plus a 56 MB events file, and the nemesis replayed the same fault schedule as the two earlier runs, since it comes from the seed.

`cli/tests/real.rs` checks lock-service and raft-kv under real faults, and the cleanup after SIGKILL and SIGINT during a pause. Publishing real-run records and showing them in the playground come later.

## The two apps

Both apps are built on the same core, in separate folders: `apps/lock-service` and `apps/raft-kv`. Each has variants: versions of the same app with one rule broken, or run in a broken environment. The counts below are failing seeds out of 0..499, from `evocation run` on this build.

### Lock service (`apps/lock-service`)

A coordinator grants a lease with a fencing token (a number that always increases). Lockers hold the lease, do some work and write to a resource. The planted bug is a check-then-act gap: a locker checks its lease and then writes, but nothing guards the moment the write arrives.

| Variant | What it breaks | What catches it | Seeds 0..499 |
|---|---|---|---|
| `buggy` (default) | The resource accepts every write, so a holder paused or slowed past its lease writes after a newer holder | Invariant `no-stale-write` | 22 fail, first seed 11 |
| `fenced` | Nothing: the resource rejects a token lower than the highest it has accepted | (passes) | 0 fail |

### Raft KV (`apps/raft-kv`)

Five servers run Raft (leader election, log replication, persistence) under a key-value store with `get`, `put` and `cas`. Four invariants check election safety, log matching, leader completeness and state-machine safety after every event. A linearizability checker (Wing and Gong search with memoization) checks the clients' history at the end.

| Variant | What it breaks | What catches it | Seeds 0..499 |
|---|---|---|---|
| `correct` (default) | Nothing | (passes) | 0 fail |
| `stale-reads` | A leader answers `get` from its own map, without the log | Linearizability only: the logs stay correct | 8 fail, first seed 53 |
| `amnesia` | Environment: a server restarts with an empty disk under the same identity | `leader-completeness` (13), `state-machine-safety` (1) | 14 fail, first seed 17 |
| `lying-fsync` | Environment: for a while, `fsync` returns without saving, then the node loses power | `leader-completeness` | 7 fail, first seed 0 |
| `rollback` | Environment: a server is restored from an old snapshot of its disk | `leader-completeness` (24), `election-safety` (1), `state-machine-safety` (2) | 27 fail, first seed 19 |
| `figure-8` | A leader commits entries of older terms by counting copies (Raft paper, section 5.4.2) | `leader-completeness`, with the hand-built schedule only | 0 fail (0 of 10,000) |
| `lease-reads` | Leaders answer reads from a lease timed on their own clock (dissertation, section 6.4.1); correct only while clocks drift less than 1% | Linearizability, with the hand-built schedule only | 0 fail (0 of 10,000) |

`amnesia`, `lying-fsync` and `rollback` run the correct servers: only the environment is broken. Raft assumes that what a server saved stays saved, and these faults break that assumption.

## The fault model

Random faults, drawn from the seed (12 per scenario in both apps):

- **Crash** and restart: volatile state is lost, and unsynced writes are lost or torn.
- **Pause** (think of a long garbage-collection pause): the node's events wait until it resumes.
- **Partition** of a group of nodes, and **CutLink**, one direction of one link.
- **ClockSkew**: a node's clock jumps and runs fast or slow.
- **SetNet**: a network storm with longer delays, 20% drops and 10% duplicates.

Environment faults, never generated at random; a variant adds them on purpose:

- **Amnesia**: crash, erase the whole disk, restart under the same identity.
- **LyingDisk**: for a while, `fsync` returns as usual but saves nothing.
- **DiskSnapshot** and **Rollback**: copy a node's durable state, and later restore it.
- **SlowNode**: for a while, every message to or from a node takes a multiple of its normal delay (fail-slow hardware).

**Swarm mode** (`--swarm` on `run`, `hunt` and `shrink`) follows swarm testing ([Groce et al., ISSTA 2012](https://doi.org/10.1145/2338965.2336763)). Each seed turns on only a random subset of the six random fault kinds, and picks 6, 12, 24 or 48 faults. Over seeds 0..2999 it finds more failures where a bug needs a lot of one fault (`amnesia`: 161 failing seeds against 110), and fewer where it needs a fault that half the swarm seeds switch off (lock service `buggy`, which needs pauses: 60 against 80). It is opt-in: without the flag, every scenario and hash stays the same.

## The gallery

Eight scenario files are built into the web playground's Scenarios picker. Each one has a `comment` field with its story, step by step, every step starting with its time. Every story was checked against the trace of exactly that file. Replay any of them with `evocation replay --app A --variant V --file PATH`.

| File | App, variant | What happens |
|---|---|---|
| `apps/raft-kv/scenarios/figure-8.json` | raft-kv, `figure-8` | Hand-built Figure 8: an old-term entry committed by counting copies is missing from the next leader's log |
| `apps/lock-service/scenarios/stale-write.json` | lock-service, `buggy` | Seed 453 shrunk to one pause: a paused holder writes with token 1 after tokens 2 and 3 |
| `apps/lock-service/scenarios/slow-node.json` | lock-service, `buggy` | No fault but slowness: a write slowed 28 times arrives after its lease ended and a newer holder wrote |
| `apps/raft-kv/scenarios/stale-reads.json` | raft-kv, `stale-reads` | Seed 53 shrunk: a leader cut off by a partition answers a read with a value that was already overwritten |
| `apps/raft-kv/scenarios/amnesia.json` | raft-kv, `amnesia` | Seed 17 shrunk: three wiped disks leave a committed entry on one server, and a leader is elected without it |
| `apps/raft-kv/scenarios/lying-fsync.json` | raft-kv, `lying-fsync` | Seed 0 shrunk: a server acknowledges an entry its disk never saved, loses power, and the entry is lost |
| `apps/raft-kv/scenarios/rollback.json` | raft-kv, `rollback` | Seed 19 shrunk: two servers restored to term-1 snapshots lose a committed entry, and one of them is elected leader without it |
| `apps/raft-kv/scenarios/lease-reads.json` | raft-kv, `lease-reads` | Hand-built: a leader's clock jumps back 0.5 s, so it trusts an expired lease and serves a stale read |

**Random seeds never fail; the written-down schedule fails every time.** `hunt --variant figure-8 --seeds 0..10000` finds nothing, although the bug changes the run on 444 of those seeds. `figure-8.json` fails `leader-completeness` at 1.149 s on every replay, with the same trace hash. Lease reads are the same: no failure in 10,000 normal seeds or 3,000 swarm seeds, yet `lease-reads.json` fails every time. Some bugs need an order of events that random faults almost never produce, and a scenario file can write that order down.

```sh
target/release/evocation hunt --app raft-kv --variant figure-8 --seeds 0..10000
target/release/evocation replay --app raft-kv --variant figure-8 --file apps/raft-kv/scenarios/figure-8.json
```

## Real incidents these scenarios echo

| Scenario | Real-world counterpart |
|---|---|
| `stale-write.json` (pause past a lease) | Martin Kleppmann, [How to do distributed locking](https://martin.kleppmann.com/2016/02/08/how-to-do-distributed-locking.html) (2016): a client paused by garbage collection past its lease writes anyway, a problem HBase used to have. His fix is the fencing token the `fenced` variant uses. |
| `slow-node.json` (slow node) | Gunawi et al., [Fail-Slow at Scale](https://www.usenix.org/conference/fast18/presentation/gunawi) (FAST 2018): a study of 101 reports of fail-slow hardware from 12 institutions. The same Kleppmann article cites a GitHub incident in which packets were delayed in the network for about 90 seconds. |
| `stale-reads.json` (reads from a deposed leader) | Kyle Kingsbury, [Jepsen: etcd and Consul](https://aphyr.com/posts/316-jepsen-etcd-and-consul) (2014): "consistent" reads returned the local state of any node that believed it was leader, so an old leader cut off by a partition served stale reads. |
| `amnesia.json` (empty disk, same identity) | The etcd v2.3 [administration guide](https://etcd.io/docs/v2.3/admin_guide/) says a member whose data directory is lost must be removed from the cluster and re-added with an empty one. Alagappan et al., [Protocol-Aware Recovery for Consensus-Based Storage](https://www.usenix.org/conference/fast18/presentation/alagappan) (FAST 2018), show that unmodified LogCabin and ZooKeeper can lose data after storage faults. |
| `lying-fsync.json` (fsync that saves nothing) | PostgreSQL, ["fsyncgate 2018"](https://wiki.postgresql.org/wiki/Fsync_Errors): after a failed write-back, Linux could report a later `fsync` as successful although the data had been dropped. |
| `rollback.json` (restore from an old backup) | The same etcd [administration guide](https://etcd.io/docs/v2.3/admin_guide/) warns against restarting a member from an out-of-date backup: the member had agreed to store data through Raft and rejoins without it. |
| `figure-8.json` | Ongaro and Ousterhout, [In Search of an Understandable Consensus Algorithm](https://raft.github.io/raft.pdf) (2014), section 5.4.2 and Figure 8: why counting replicas is not enough to commit entries from earlier terms. The production analogue is Apache Kafka's [KIP-101](https://cwiki.apache.org/confluence/display/KAFKA/KIP-101+-+Alter+Replication+Protocol+to+use+Leader+Epoch+rather+than+High+Watermark+for+Truncation): truncating to the high watermark let a fast leader change lose a committed message, and replica logs could diverge after multiple hard failures. The fix marks every message with a leader epoch, the same idea as Raft's terms. |
| `lease-reads.json` (clock beyond the assumed bound) | Jepsen, [CockroachDB beta-20160829](https://jepsen.io/analyses/cockroachdb-beta-20160829) (2017): linearizability violations such as stale reads can occur when the clock offset exceeds CockroachDB's configured threshold. Lease reads are from Ongaro's [dissertation](https://github.com/ongardie/dissertation), section 6.4.1. |

## Architecture

```
core/               evocation-core: simulator, network, disk, faults, invariants,
                    trace, shrinker, linearizability checker
apps/lock-service/  lease lock with fencing tokens (depends on core, serde, serde_json)
apps/raft-kv/       Raft key-value store (depends on core, serde, serde_json)
cli/                the evocation command (files, threads, the terminal viewer, MCP)
real/               evocation-real: an app on a real cluster (processes, TCP, disk files)
web/                WASM wrapper and the static playground (web/static/)
.kiro/              specs, steering, hooks and the MCP settings
```

- **Nodes** implement a small `Node` trait (start, restart, message, request and timer handlers) and act only through a `Ctx`: send, respond, set timers, read the virtual clock and the disk, draw random numbers.
- **The `AppSpec` boundary.** Each app is generic inside: its own node, message and request types. It hands the front ends an `AppSpec` of plain functions over scenario JSON: `generate`, `generate_swarm`, `run`, `check` and `shrink`. The CLI and the web call the same functions.
- **The trace** records every event (sends, deliveries, drops, timers, faults, disk operations, node state snapshots) and is written as JSON lines. Its hash is the FNV-1a hash of those lines, a short fingerprint of the whole run.
- **The CLI and WASM agree.** `web/compare.mjs` runs on every pull request in CI. It checks that the browser build and the CLI give the same outcome and trace hash for every variant of both apps on seeds 0..199 plus 453. It also checks that they produce the same shrunk scenarios for the pinned seeds, and that every gallery file replays identically in both.
- **The playground** (`web/static/`) is plain HTML, CSS and JavaScript over the WASM build, with hunt and shrink in a Web Worker. It is deployed to GitHub Pages and needs no server. A "Swarm mode" checkbox applies to Hunt, Run and Shrink. The Hunt farm panel shows what the farm (`ops/README.md`) has found, and a click on a find replays it in swarm mode. If the farm's data cannot be fetched within 5 s, the panel shows the snapshot bundled with the site. Selecting an event marks the nodes, clients and message it involves, and hovering a node shows its state. A gallery story has a guided tour (Previous step, Next step) that moves the cluster view and timeline to each step. The URL keeps the app, variant, seed or gallery file, swarm flag and position, for example `#app=lock-service&variant=buggy&seed=11&t=4729088`; opening it restores the run, and a bad value shows a message and falls back to the defaults. The Edit faults panel adds, changes or removes faults of the run on show; Rust checks the edit, the new run is marked where it first differs from the old one, and the edited scenario shrinks and downloads as `edited.json` for `evocation replay --file`.
- **Side by side** (in the Run panel) runs the scenario on show on another variant of the same app, with the same faults and operations, and marks the first entry where the traces differ. On the Figure 8 scenario, figure-8 and correct agree on entries 0 to 576. At entry 577 (0.86 s), figure-8's leader n0 commits entries 2 to 5, from term 1, by counting copies (its commit index goes from 1 to 5), while correct's n0 sends its next AppendEntries instead.

## Determinism rules

Same scenario plus same build gives a byte-identical trace. To keep that promise, code in `core/` and `apps/` follows these rules ([full version](.kiro/steering/determinism.md)):

- no wall clock: use the node's virtual clock (`ctx.now()`);
- no ambient randomness: every random draw comes from a ChaCha8 stream keyed by the seed and its use;
- no threads, async or real I/O inside a simulation;
- no `HashMap` or `HashSet`: use `BTreeMap`, `BTreeSet` or `Vec`;
- no global mutable state;
- no floating point in simulation decisions: probabilities are integer parts per million;
- the core and the apps must build for `wasm32-unknown-unknown`.

`clippy.toml` rejects `HashMap`, `HashSet`, `Instant`, `SystemTime` and `thread::spawn`, and `./check.sh` runs clippy with warnings as errors.

## What it cannot see

- **Wrong code that random faults never reach.** `figure-8` and `lease-reads` pass 10,000 random seeds and fail only with a hand-built schedule. Of the test-only bug flags, `forget_vote_on_restart` is caught only by a hand-built split-vote scenario; `commit_unvouched` by 1 generated seed in 2,000; `accept_stale_appended` by none. Hand-built files (`stale-appended.json`, `commit-unvouched.json`) catch the last two. `keep_vote_on_new_term`, a liveness bug, is caught only by a convergence test, not by an invariant. "10,000 seeds clean" says as much about the fault generator as about the code.
- **Performance and load failures.** The checks catch wrong answers, not slow ones. With slow nodes, correct Raft stays safe while its mean answer time rises from 64.8 ms to 78.8 ms and 761 fewer operations get a real answer; nothing flags it.
- **Your production code.** Evocation tests models written against its `Node` API, not your binaries. `evocation real` runs those same models on real processes, sockets and disks, but on one machine's loopback, and it injects no clock skew or disk faults. The window of an asynchronous `fsync` still in flight is not modelled, and neither is silent data corruption.
- **Thin clients.** Clients do not retry or follow the leader hint, so most Raft operations are answered "not leader"; safety is checked on every operation that completes.
- **Smallest failures.** The shrinker removes faults until none can go, which is not always the smallest scenario that fails.
- **One build.** A seed means the same run only on the same build. A change to timing or message handling can move it, so pinned seeds and hand-built schedules are checked by tests.

## Related work

Evocation's nodes are sans-I/O state machines: one seed fixes the whole run, failures shrink to a few faults, it all runs in a browser, and the same node code also runs on a real cluster.
- [Jepsen](https://jepsen.io/) tests real clusters as black boxes, with real faults and a history checker. Its runs cannot be replayed exactly or shrunk; Evocation's real cluster borrows its nemesis and checker idea.
- [FoundationDB's simulation](https://apple.github.io/foundationdb/testing.html) and [TigerBeetle's VOPR](https://github.com/tigerbeetle/tigerbeetle) are deterministic simulation built into one database. Evocation is a small, general harness for teaching and trying out algorithms.
- [madsim](https://github.com/madsim-rs/madsim) and [turmoil](https://github.com/tokio-rs/turmoil) simulate Rust async code by replacing the runtime, network and file system. Evocation instead asks nodes to be handlers with no I/O, which keeps the simulator small and lets it build for the browser.
- [Antithesis](https://antithesis.com/) is a commercial service that makes whole unmodified systems deterministic at the hypervisor level. Evocation needs nodes written against its API, but it is free, local and runs in a browser tab.

## License

MIT. See [LICENSE](LICENSE).
