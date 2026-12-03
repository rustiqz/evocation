# Evocation: Requirements

Evocation is a lean Rust framework for deterministic simulation testing (DST)
of distributed algorithms.

Deadline: Dec 4, 2026, 2:00 PM PT (Kiroween, Skeleton Crew). M7-M9 target the
deadline (feature freeze Dec 3, 12:00 PT), and so does M21 (MCP server), which
is dropped ahead of M9 if time runs short. M10 onward is the roadmap for making
Evocation usable by other people; it is not part of the hackathon submission.

## Goals
- G1. A user writes a node as a small sans-I/O state machine and runs a whole
  simulated cluster in one process, driven by a single seed.
- G2. Same seed + same build = byte-identical trace.
- G3. When an invariant breaks, the run replays exactly and is shrunk to a
  minimal failing scenario.
- G4. Two apps prove it: a Raft KV store, and a lock service with a planted bug
  that Evocation catches.
- G5. A live web playground lets anyone hunt, shrink and step through a failure.
- G6. Usable by others: a Rust developer writes their own node and finds a
  first bug within an hour, without forking this repository.
- G7. The same node code that is simulated also runs on a real network, with
  real clocks, disks and OS-level faults.
- G8. An AI agent can hunt, shrink, replay and read failures through MCP, with
  the same results as the CLI.

## Functional requirements

### Simulator core (M1)
- R1.1 `Node` trait: `on_start`, `on_restart`, `on_message`, `on_request`, `on_timer`,
  optional `describe`. Nodes act only through `Ctx`.
- R1.2 `Ctx` offers: `id`, `peers`, `now` (skewed local clock), `rand_range`, `send`,
  `respond`, `set_timer`, `cancel_timer`, `disk`, `note`.
- R1.3 Virtual clock in microseconds; time jumps to the next event.
- R1.4 Network: delay, drop, duplicate, reorder, directed partitions. Client traffic
  uses the same network (no duplication).
- R1.5 Disk: `write/append/delete` are volatile until `fsync`; reads see pending writes.
  A crash loses pending ops, or keeps a seeded prefix in torn mode.
- R1.6 Faults: crash/restart, pause/resume, partition/heal, clock skew, network change,
  amnesia (restart with an empty disk under the same identity), lying disk (for
  a while `fsync` returns but saves nothing), disk snapshot and rollback
  (restart from an old copy of the durable state, as after restoring a backup
  or VM snapshot), slow node (for a while every message to or from a node
  takes a multiple of its normal delay: fail-slow hardware). Amnesia, lying
  disk, snapshot, rollback and slow node are never generated at random; an
  app adds them explicitly.
- R1.7 All randomness derives from the seed.
- R1.8 Determinism test: run a seed twice, assert identical traces.

### Invariants, trace, replay (M2)
- R2.1 Named invariants are checked after every event; the first violation stops the run.
- R2.2 The trace is an ordered event log, serializable as JSON lines.
- R2.3 Replay from a seed or a saved scenario reproduces the run exactly.

### Apps (M3 lock service, M4 Raft)
- R3.1 `apps/lock-service`: lease-based lock with a planted mutual-exclusion bug
  (no fencing check) and a fixed variant. Evocation must find a failing seed for
  the buggy variant and none for the fixed one.
- R4.1 `apps/raft-kv`: leader election, log replication, persistence, KV store
  (`get`, `put`, `cas`). Safety invariants: election safety, log matching, leader
  completeness, state-machine safety.
- R4.2 A linearizability checker validates the client history, including pending
  operations.

### Shrinking (M5)
- R5.1 Reduce a failing scenario (faults, then client ops) while the same invariant fails.
- R5.2 Shrinking is deterministic.

### Front ends (M6)
- R6.1 CLI: `list`, `run`, `hunt` (parallel), `replay`, `shrink`. Opt-in swarm
  mode (`--swarm` on `run`, `hunt`, `shrink`): each seed turns on a random
  subset of the random fault kinds and a random fault count.
- R6.2 Web playground (WASM + plain JS) on GitHub Pages: app picker, hunt, shrink,
  step-through timeline, per-node state.
- R6.3 Hunt farm: superseded by R8.
- R6.4 README and demo script.
- R6.5 Optional terminal viewer: `evocation tui --app A [--variant V] (--seed N | --file F)`
  steps through one run's trace.

### Playground v2 (M7)
- R7.1 Cluster view: nodes drawn in a circle, coloured by role and greyed out
  while crashed or paused; messages animate along links; partitions and cut
  links are drawn.
- R7.2 Playback: play/pause, speeds 1x, 10x and 100x, and a draggable timeline
  with markers for faults and for the violation.
- R7.3 Linked panes: selecting an event highlights the nodes and messages it
  involves; hovering a node shows its state.
- R7.4 Side by side: the same scenario on two variants, with the first point
  where the traces differ marked.
- R7.5 Guided tour: a gallery story steps through its timed steps, moving the
  cluster view and timeline to each one.
- R7.6 Shareable links: app, variant, seed or gallery file, swarm flag and
  position are kept in the URL; opening the URL restores them. A bad or
  unknown value shows a message and falls back to the defaults, never a
  broken page.
- R7.7 Polish: a first-visit explanation, keyboard shortcuts, dark mode, and a
  phone layout that includes the cluster view.
- R7.8 Fault editing: add, change or remove faults in the current scenario and
  rerun it; the view marks where the new run first differs from the old one.
- R7.9 Swarm mode in the playground (`hunt` and `run` take the swarm flag), so
  any farm find replays in the browser.

### Hunt farm (M8)
- R8.1 A droplet hunts every app and variant in swarm mode over ever-growing
  seed ranges, at the lowest CPU priority.
- R8.2 It publishes a summary JSON (seeds searched, failures by invariant,
  recent finds) to a separate data repository using a deploy key scoped to that
  repository. No inbound ports except SSH.
- R8.3 The playground shows the summary, with its age, and replays any find in
  the browser. If the data cannot be fetched it shows a bundled snapshot; the
  site never depends on the droplet.
- R8.4 The farm pauses while a real-cluster run (M9) is in progress.

### Real runtime (M9)
- R9.1 A runtime crate runs an app's nodes as separate OS processes over real
  TCP, with a real monotonic clock and a real disk (file writes plus fsync).
  The apps' code is unchanged.
- R9.2 Core exposes the minimum needed to drive a `Node` from outside the
  simulator (build a `Ctx`, collect the actions it produced). The simulator's
  behaviour and trace hashes are unchanged.
- R9.3 A client process runs a workload and records the history; the app's own
  checker judges it (linearizability for raft-kv, no-stale-write for
  lock-service).
- R9.4 A nemesis injects real faults: pause and resume (SIGSTOP/SIGCONT),
  crash and restart (SIGKILL, then a new process on the same disk), partitions
  (iptables rules per port) and delay and loss (tc netem). Linux only.
- R9.5 Each run writes a record: app, variant, duration, the faults applied and
  when, the history and the verdict. Records can be published like farm
  results and shown in the playground.
- R9.6 Lock-service buggy on the real cluster: pausing the lock holder past its
  lease produces a real stale write; fenced does not. Raft-kv correct and
  figure-8 run under real chaos for a set time and report their verdicts.

### MCP server (M21)
- R21.1 `evocation mcp` runs a Model Context Protocol server over stdio
  (JSON-RPC 2.0, one message per line) so AI agents (Kiro, Claude, others) can
  drive Evocation. No network listener.
- R21.2 Tools `list_apps`, `run`, `hunt`, `replay`, `shrink` and
  `trace_window` mirror the CLI: the same outcome, trace hash, lowest failing
  seed and shrink counts the CLI prints, as JSON, plus the CLI commands that
  reproduce the result.
- R21.3 `trace_window` returns a bounded slice of a run's trace around an
  entry index or around the violation, with each node's last described state
  at the end of the slice, so an agent reads tens of entries instead of
  thousands. The server keeps no state: a trace is recomputed from its
  scenario (G2).
- R21.4 Same arguments and same build give the same result. Bad arguments give
  a tool error, never a panic or an exit. Stdout carries only protocol
  messages. The server reads scenario files it is pointed at and writes none.
- R21.5 Kiro uses it: `.kiro/settings/mcp.json` registers the server, and
  KIRO.md shows a session in which Kiro hunts, shrinks and explains a bug
  through it.

### Library use and testing (M10)
- R10.1 The CLI is also a library: a user's own binary passes its own `AppSpec`
  list and gets every subcommand. This repository's binary passes the two demo
  apps.
- R10.2 A test helper runs a seed range of an app from `cargo test`. On failure
  it fails the test with the invariant, time and the exact replay command, and
  saves the seed to a regression file in the user's repository.
- R10.3 Saved regression seeds run first on every later test run. An
  environment variable widens the seed range (for example in nightly CI).

### Viewer for any trace (M11)
- R11.1 The web playground and the TUI open any trace file, from any app, by
  file picker or drag and drop, with an optional scenario file.
- R11.2 Node state comes from each node's `describe()` output; well-known keys
  (`role`, `term`) drive the cluster view when present.
- R11.3 Trace files start with a versioned header line (format version, app,
  variant, seed if any). The header is not part of the trace hash.

### Publishing and onboarding (M12)
- R12.1 Crates published on crates.io with docs on docs.rs, a CHANGELOG and a
  stated stability policy for the public API.
- R12.2 A `cargo generate` template: a small working app with one invariant and
  one seed-range test.
- R12.3 A tutorial: write a lease-based lock, watch Evocation find the stale
  write, fix it with fencing tokens.
- R12.4 A "what Evocation can and cannot find" page.

### Fault points and coverage (M13)
- R13.1 `ctx.buggify(name)`: in a simulation with buggify on, returns true with
  a seeded probability (integer parts per million) so the node takes a rare
  path; otherwise false. It is always false in the real runtime. Off by
  default.
- R13.2 `ctx.sometimes(name, condition)`: records that a situation happened. A
  hunt reports every name that never happened across its seeds.

### Checkers (M14)
- R14.1 Ready-made linearizability models: register, counter, set, queue,
  lock.
- R14.2 Liveness checks: after the last fault heals, every request is answered
  within a stated time.

### Smarter search (M15)
- R15.1 Mutation of near-miss scenarios, guided by `sometimes` coverage.
- R15.2 Bounded exhaustive search over small fault schedules.
- R15.3 Search is deterministic given its own seed.

### CI (M16)
- R16.1 A GitHub Action that runs the seed-range tests on every pull request
  and a longer hunt nightly.
- R16.2 The hunt farm generalised: any repository can run it and publish its
  own summary, shown by the playground's dashboard.

### Async handlers (M17)
- R17.1 An optional async node API (`async fn` handlers using Evocation's
  time, network and disk) on a single-threaded deterministic executor in core.
  No external async runtime.

### Nodes in any language (M18)
- R18.1 A process adapter drives a node program over stdin/stdout JSON in
  lockstep: one event in, its actions out. Native only.
- R18.2 Determinism holds when the program is single-threaded and uses only the
  time, randomness and disk the protocol gives it. The harness checks this by
  running a seed twice and comparing trace hashes.
- R18.3 Example nodes in TypeScript and Python.

### Fault model (M19)
- R19.1 Partial partitions as a random fault kind (a bridge node that sees both
  sides).
- R19.2 Disk latency, fsync errors and read corruption, opt-in like the other
  environment faults.
- R19.3 Clock drift rates (a clock that runs fast or slow), not just jumps.

### Trust (M20)
- R20.1 A stated determinism guarantee and a trace-hash stability policy
  across releases, enforced by golden-hash tests.
- R20.2 Fuzzing of scenario parsing and of the simulator.

## Non-functional requirements
- N1. Determinism: no wall clock, no threads in a simulation, no real I/O, no
  HashMap/HashSet in node or simulator logic, no global state, no async runtime
  other than Evocation's own executor (R17). The real runtime (M9), the farm,
  the CLI (including its MCP server), the test helper's regression file and the process adapter's process
  handling are outside the simulation and exempt.
- N2. Apps depend only on `evocation-core`, `serde` and `serde_json`.
- N3. `core` and apps compile for `wasm32-unknown-unknown`.
- N4. Lean, readable, commented code.
- N5. Property tests (proptest) for the framework.
- N6. `.kiro/` is committed. CLAUDE.md, AGENTS.md and other tool-specific files
  are never committed.
- N7. MIT license.

## Out of scope
Byzantine faults; running unmodified tokio code (madsim and turmoil do that);
exhaustive model checking of large models; Raft membership changes and
snapshots in raft-kv; a hosted service.
