# Evocation: Requirements

Evocation is a lean Rust framework for deterministic simulation testing (DST)
of distributed algorithms. Deadline: Dec 4, 2026, 2:00 PM PT (Kiroween, Skeleton Crew).

## Goals
- G1. A user writes a node as a small sans-I/O state machine and runs a whole
  simulated cluster in one process, driven by a single seed.
- G2. Same seed + same build = byte-identical trace.
- G3. When an invariant breaks, the run replays exactly and is shrunk to a
  minimal failing scenario.
- G4. Two apps prove it: a Raft KV store, and a lock service with a planted bug
  that Evocation catches.
- G5. A live web playground lets anyone hunt, shrink and step through a failure.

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
- R6.3 Optional hunt farm on a DigitalOcean droplet publishing results; the
  playground never depends on it.
- R6.4 README and demo script.
- R6.5 Optional terminal viewer: `evocation tui --app A [--variant V] (--seed N | --file F)`
  steps through one run's trace.

## Non-functional requirements
- N1. Determinism: no wall clock, no threads in a simulation, no real I/O, no
  HashMap/HashSet in node or simulator logic, no global state.
- N2. Apps depend only on `evocation-core`, `serde` and `serde_json`.
- N3. `core` and apps compile for `wasm32-unknown-unknown`.
- N4. Lean, readable, commented code.
- N5. Property tests (proptest) for the framework.
- N6. `.kiro/` is committed. CLAUDE.md, AGENTS.md and other tool-specific files
  are never committed.
- N7. MIT license.

## Out of scope
Real networking in apps, async runtimes, Byzantine faults, Raft
membership changes and snapshots, disk corruption, fsync errors, disk latency.
