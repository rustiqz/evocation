# Evocation: Design

## 1. Layout
```
core/              evocation-core: simulator, invariants, trace, shrink, checker
apps/lock-service/ depends on core, serde, serde_json
apps/raft-kv/      depends on core, serde, serde_json
cli/               native CLI (the only place with files and threads)
web/               wasm wrapper + static playground
.kiro/             specs, steering, hooks
```
`cli` and `web` depend on the apps; apps never depend on them. Each app exposes a
type-erased `AppSpec` (generics inside, plain functions returning traces outside).

## 2. Scenario vs. execution
A `Scenario` is plain serializable data: seed, node count, deadline, event limit,
network config, torn-write flag, timed faults, timed client operations. It is
generated from the seed, then executed. Shrinking edits the scenario.

## 3. Node interface
Handlers mutate `&mut self` and act through `Ctx`. `Ctx` records actions that the
simulator applies after the handler returns. Disk operations apply immediately.
Associated types: `Msg`, `Timer`, `Request`, `Response`. A request carries a
`RequestId` (client + operation number) which the node passes to `ctx.respond`.
A crash drops the node struct; a restart builds a new one from the factory.

## 4. Time and events
- `Time` / `Duration` are `u64` microseconds. Handlers take zero virtual time.
- Queue ordered by `(time, seq)`: equal times run in scheduling order.
- Local clock per node: `local = anchor_local + (true - anchor_true) * rate_ppm / 1e6`.
  A skew fault jumps the clock and/or changes the rate. Timers are converted to true
  time when set; a later rate change does not move them.
- Timers: an `armed` set per node. Cancel and crash remove entries; stale timer
  events are ignored when popped.
- Pause: arriving messages and due timers are held and re-delivered on resume.
- Stop at the true-time deadline, or report `EventLimit` (livelock guard).

## 5. Randomness
No shared sequential stream. Each decision gets its own ChaCha8 generator keyed by
`(seed, domain, a, b)`:
| Use | Key |
|---|---|
| Message fate | link (from, to), nth message on that link |
| Node `ctx.rand_range` | node id, incarnation |
| Torn-write prefix | node id, incarnation |
| Scenario generation | its own domain |
| Swarm scenario generation (opt-in, section 8) | its own domain |
Removing a fault only disturbs randomness where behaviour actually changes, which
keeps shrinking effective.

## 6. Network
- Unordered links. Per message: drop?, duplicate?, one delay per copy, uniform in
  `[delay_min, delay_max]`. Probabilities are integer ppm.
- Directed blocked links with a count (overlapping partitions), checked on arrival.
  A message is also dropped if the destination is down.
- Client traffic: same rules, no duplication. Self-sends: minimum delay, no faults.
- `SetNet` fault: temporary config; the base config returns afterwards.
- `SlowNode` fault (section 8): a message to or from a slow node takes `factor`
  times the delay drawn for it (each copy of a duplicate too). The factor is
  fixed when the message is sent: a window that opens or ends while it is in
  flight does not change it. It multiplies the delays already drawn and makes
  no extra random draws, so no stream shifts. If both ends are slow, the larger
  factor applies. Clients are never slow; self-sends are not slowed.

## 7. Disk
`durable` map plus an ordered `pending` op list. `fsync` applies pending. A crash
discards pending, or applies a prefix in torn mode. `fsync` is synchronous.
`wipe` (crate-private, used only by the `Amnesia` fault) erases both durable
data and pending ops: the disk is replaced or its data directory deleted.

**Lying disk.** While a `LyingDisk` window is open (a crate-private counter on
the disk, so windows may overlap), `fsync` returns as usual but saves nothing:
the ops stay pending and reads still see them. The trace logs
`FsyncLied{node, unsaved}` (the number of ops left pending) instead of
`Fsync`. A crash in the window treats those ops like any pending ops: lost, or
a seeded prefix kept in torn mode. The first honest `fsync` after the window
saves everything still pending. The window belongs to the disk, so it goes on
across a crash and restart inside it (and across an `Amnesia` wipe).

**Snapshot and rollback.** `take_snapshot` (crate-private, used by
`DiskSnapshot`) copies the durable data only, as a backup or VM snapshot of
the disk would. Pending ops are not durable, so they are not in it, and that
includes writes a lying `fsync` left pending: a snapshot taken in a lying
window holds the last honestly saved state. A later snapshot replaces the
earlier one. `roll_back` (used by `Rollback`) makes the durable data exactly
the snapshot and drops anything pending. The snapshot is kept, so the same
one can be restored again. How it combines with the other disk faults:
- `Amnesia` wipes the disk but not the snapshot, which is stored elsewhere.
  A later `Rollback` restores it.
- A `Rollback` does not open or close a lying window. The window belongs to
  the disk and goes on after the restore.
- With torn writes, the crash before a rollback may keep a prefix of the
  pending ops. The restore then replaces all durable data anyway.
**Known limitation:** the window of an in-flight asynchronous fsync is not modelled.
`write_json`/`read_json` are helpers; serialized types must not contain HashMap.

## 8. Faults
`Crash{node, down_for}`, `Pause{node, duration}`, `Partition{group, duration}`,
`ClockSkew{node, jump_us, rate_ppm}`, `SetNet{config, duration}`,
`Amnesia{node, down_for}`, `LyingDisk{node, duration}`, `DiskSnapshot{node}`,
`Rollback{node, down_for}`. Each fault carries its own end, so removing one
item removes the whole fault. Crashing a down node, wiping a down node,
opening a lying-disk window on a down node, rolling back a down node or one
with no snapshot, and pausing a paused or down node do nothing.

`Amnesia` models a fault Raft assumes never happens: a node comes back with an
empty disk under the same identity (a replaced disk, a wiped data directory).
It crashes the node exactly as `Crash` does, then wipes its disk (section 7),
then restarts it after `down_for`. Trace order: the crash's own events first
(`Crash`, then `CrashLost` if writes were pending, then `Dropped` for held
messages), then `DiskWiped{node}`. `with_random_faults` never generates
`Amnesia`, so every generated scenario and trace hash is unchanged by it; an
app must add it explicitly (section 17).

`LyingDisk` models a disk that confirms an `fsync` without saving the data, as
Postgres found in 2018 ("fsyncgate"). It breaks the promise that what a node
saved before answering survives a crash. For `duration`, `fsync` on the node's
disk lies (section 7). Trace events: `LyingDiskStart{node}` when the disk
starts lying, `FsyncLied{node, unsaved}` for each lying `fsync`, and
`LyingDiskEnd{node}` when the last open window on that disk ends. Like
`Amnesia`, `with_random_faults` never generates it.

`DiskSnapshot` and `Rollback` model a node restored from an old backup or VM
snapshot. It comes back under the same identity with an old but plausible
state (an old term, an old vote, a shorter log), which Raft assumes cannot
happen.
- `DiskSnapshot{node}` copies the node's durable disk state (section 7) and
  logs `DiskSnapshot{node}`. Nothing else happens and the node does not
  notice. It also works on a down node, whose disk is still there.
- `Rollback{node, down_for}` crashes the node exactly as `Crash` does,
  replaces its durable state with its last snapshot, logs
  `DiskRolledBack{node}` and restarts the node after `down_for`. The trace
  order is the crash's own events, then `DiskRolledBack`, as for
  `DiskWiped`.
- A `Rollback` is ignored without a snapshot or if the node is down.
- `with_random_faults` and `with_swarm_faults` never generate either fault.

`SlowNode{node, duration, factor}` models fail-slow hardware (Gunawi et al.,
"Fail-Slow at Scale", FAST 2018): a node that is alive but very slow, such as
one with a dying disk or a bad network card. For `duration`, every message to
or from the node takes `factor` times its normal delay (section 6). The node
stays up and notices nothing else.
- Trace events: `SlowStart{node, factor}` when a window opens, with that
  window's factor, and `SlowEnd{node, factor}` when it ends, with the factor
  that still applies (1 means normal speed).
- **Overlapping windows** on one node: each window counts on its own, and the
  largest factor among the open ones applies. When a window ends, its factor
  leaves the set and the largest remaining one applies. For example, x3 from
  1 s to 5 s and x10 from 2 s to 3 s give x3, then x10, then x3 again.
- The windows belong to the hardware, so they also apply while the node is
  down and go on across a crash and restart. A message to a down node is
  dropped anyway.
- A `SlowNode` on a node that does not exist, or with factor 0, is ignored.
- `with_random_faults` and `with_swarm_faults` never generate it.

**Swarm mode** (opt-in; Groce et al., "Swarm Testing", 2012). The six random
kinds are `Crash`, `Pause`, `Partition`, `CutLink`, `ClockSkew` and `SetNet`.
Normally every seed draws 12 faults from all six. In swarm mode
(`Scenario::with_swarm_faults`), each seed also turns on only a random
non-empty subset of the kinds and picks a fault count from {6, 12, 24, 48}.
A run that is not drowned in every kind of fault at once reaches some bugs
far more often: over seeds 0..3000, Raft KV with `skip_fsync` fails 90 seeds
in swarm mode and 16 normally.
- Randomness: its own domain, `Domain::Swarm`, which no other draw uses.
  Stream `(Swarm, 0, 0)` picks the kinds (every non-empty subset is equally
  likely; `CutLink` is left out with one node) and the count. Stream
  `(Swarm, i, 1)` draws random fault `i`: time, node and duration as usual,
  then a kind from the subset, then that kind's own draws, as in
  `with_random_faults`.
- Swarm mode replaces only the randomly generated faults. Settings, client
  ops and the faults a variant adds on purpose (`Amnesia` faults, lying-disk
  windows with their crashes) are the same as without it.
- Without swarm mode nothing changes: `with_random_faults` makes the same
  draws as before, so every scenario, outcome and trace hash is unchanged.
- It lives in the core and the apps (`AppSpec.generate_swarm`), not in the
  front ends, because only the app knows which of its faults are random
  (a lying-disk window's `Crash` looks like any random crash).

## 9. History
Invoke time is when the client sends; return time is when the response reaches the
client. An operation without a response is pending.

## 10. Invariants, trace, replay (M2)
- `core/src/invariant.rs`:
  - `World<'a, N>`: read-only view with true time, node ids, `node(id)` (None while
    crashed), `disk(id)` and the client history.
  - `trait Invariant<N: Node> { fn name(&self) -> &str;
    fn check(&mut self, world: &World<N>) -> Result<(), String>; }`
    `&mut self` lets an invariant remember earlier states.
- `Simulation::add_invariant`. All invariants are checked, in registration order,
  after every processed event.
- New outcome `Violation { invariant, event_index, time, message }`. The first
  violation ends the run; later `step()` calls return the same outcome. An
  `Event::Violation` entry is appended to the trace, and `event_index` is its
  position there.
- `Trace` gains `Deserialize` and `from_json_lines` (returns `Result<Trace, String>`; the error names the line). All event
  fields become owned, deserializable types. File I/O stays in `cli`.
- The trace hash backs the determinism and replay tests. A seed is valid for one build.

## 11. Apps and the AppSpec boundary
`core/src/app.rs` defines the type-erased boundary used by `cli` and `web`:
```rust
pub struct RunReport {
    pub outcome: Outcome,
    pub trace: Trace,
    pub trace_hash: u64,
}
pub struct AppSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub variants: &'static [&'static str],           // first is the default
    /// Scenario generated from a seed, as JSON.
    pub generate: fn(variant: &str, seed: u64) -> Result<String, String>,
    /// The same in swarm mode (section 8).
    pub generate_swarm: fn(variant: &str, seed: u64) -> Result<String, String>,
    /// Run a scenario given as JSON (build nodes, add invariants, run).
    pub run: fn(variant: &str, scenario_json: &str) -> Result<RunReport, String>,
    /// Like `run`, but only the outcome: no trace clone, no hash. `hunt` uses it.
    pub check: fn(variant: &str, scenario_json: &str) -> Result<Outcome, String>,
    /// Shrink a failing scenario; returns the smaller scenario as JSON (M5).
    pub shrink: fn(variant: &str, scenario_json: &str) -> Result<String, String>,
}
```
Each app exposes `pub fn app() -> AppSpec`. Unknown variants and bad JSON are
errors, never panics. `check` and `shrink` are added in M5. `shrink` of a
scenario that does not end in a violation is an error.

## 12. Lock service (M3)
**Cluster:** node 0 is the coordinator, node 1 the resource, nodes 2.. are
lockers. All are variants of one `Node` enum. Lockers are nodes (not scenario
clients) so that pauses and clock skew apply to them; the scenario has no client ops.

**Constants:** lease TTL 300 ms; locker safety margin 50 ms; work time 1-100 ms;
reply timeout 300 ms; coordinator grace 100 ms.

**Flow:**
1. A locker's timer fires and it sends `Acquire{req}`, remembering its local send time.
2. If the lock is free, the coordinator issues the next fencing token (strictly
   increasing), persists and fsyncs it with the holder, replies
   `Granted{req, token, ttl}` and arms an expiry timer for TTL + grace. Otherwise
   it replies `Denied{req}`.
3. The locker treats the lease as valid until `send time + ttl` on its own clock.
   After a random think time (1-250 ms) it **checks the lease with a safety
   margin**: `now + 50 ms < valid_until`. If that fails it sends `Release` and
   goes idle.
4. If the check passes, the locker "works" for a random 1-100 ms (a timer) and
   then sends `Write{token}` **without checking the lease again**.
5. The locker waits for the matching `WriteReply` (accepted or rejected) and only
   then sends `Release{token}`. If no reply arrives within 300 ms it goes idle
   without releasing and lets the lease expire.
6. The resource records each accepted token durably (fsync before replying).

**The planted bug:** a check-then-act gap. The lease is checked at the start of
the work, never when the write is sent, and nothing guards the moment the write
*arrives*. A pause during the work lets a holder write after its lease has
expired and a newer holder has written. Pauses are the main trigger: in
practice other faults (a slow or jumped clock, a delayed message) rarely open
the gap on their own.

**Why the grace:** the coordinator keeps a lease for TTL + 100 ms. With normal
timing a write sent after a passed check (at most TTL - 50 ms after the Acquire
was sent, plus 100 ms of work, plus up to 20 ms of network delay) always arrives
before a newer holder could possibly write. So without faults the bug cannot
show; it needs a fault to open the gap, almost always a pause.
The 100 ms is not a fix: any fault longer than that defeats it.

**Details:**
- Each `Acquire` carries a per-locker request number `req`, echoed in `Granted`
  and `Denied`. A locker acts only on a reply that matches its current request,
  so a lease is never timed from the wrong send. The counter is kept on disk
  (fsynced before each send), so a restarted locker never reuses a number and
  cannot mistake an old reply for a new one.
- The resource appends every accepted token to its disk, in order, and fsyncs
  before replying. A single "highest token" value would hide a decrease after a
  crash, so the invariant keeps the list instead (see below). After a restart the
  fenced resource rebuilds its highest token from that list.
- The coordinator persists `{token, holder}` with an fsync before it announces a
  grant, and again on release and expiry. After a restart with a lease out, it
  waits one full TTL + grace before granting again. A `Release` counts only from
  the current holder with the current token; an expiry only for the current token.
- `AppSpec.run` returns an error, never a panic, for any scenario it cannot run:
  fewer than 3 or more than 16 nodes, or `max_events` above 200,000. Requests
  to the (client-less) lock service are ignored, and faults naming missing nodes
  are ignored by the simulator.
- `generate` builds 5 nodes, enables torn writes, and adds 12 random faults over
  10 s (crashes, pauses, partitions, link cuts, clock skew, network storms). The
  lease TTL is 300 ms, so faults of 10 ms to 2 s can outlast a lease. Both
  variants use the same scenario for a given seed.
- Lockers retry after 5-50 ms, which keeps the lock contended.

**Slow nodes alone also open the gap.** A test (`tests.rs`) builds lock
scenarios with no fault except 4 `SlowNode` windows. Each window has a random
node, start, length (10 ms to 2 s) and factor (5 to 50), drawn from stream
`(i, 1)` of the scenario domain; the normal faults use `(i, 0)`. On seeds
0..500, 151 buggy seeds fail `no-stale-write`, the first on seed 3. Fenced
passes all of them. A slow locker's write can leave before its lease ends and
arrive after a newer holder wrote. Seed 3 shrinks to 2 slow windows and no
other fault, and is in the web gallery as
`apps/lock-service/scenarios/slow-node.json`. Windows and factors tried on
seeds 0..500 (buggy failing seeds, first failing seed; fenced 0 in every
row):

| windows | factors | failing | first |
|---|---|---|---|
| 1 | 2-5 | 0 | none |
| 4 | 2-5 | 0 | none |
| 4 | 2-10 | 0 | none |
| 4 | 2-20 | 11 | 153 |
| 1 | 5-50 | 41 | 2 |
| 2 | 5-50 | 89 | 2 |
| **4** | **5-50** | **151** | **3** |
| 8 | 5-50 | 157 | 3 |
| 12 | 5-50 | 194 | 2 |
| 4 | 10-100 | 252 | 3 |
| 8 | 10-100 | 298 | 2 |

So a few-times slowdown is absorbed by the grace and the safety margin, and a
slowdown of tens of times is not.

**Variants:** `buggy` (default): the resource accepts every write. `fenced`: the
resource rejects a write whose token is lower than the highest it has accepted.
The coordinator and locker are identical in both.

**Invariant `no-stale-write`:** it remembers the accepted-token list it has
already checked. On each event it fails if
- the list it saw before is no longer a prefix of the current one (the resource
  lost an accepted write, for example after a crash), or
- a new token is lower than the one before it (equal tokens are allowed:
  duplicates).
Only the new entries are parsed and compared.

A coordinator restart must never reissue a token, and release or expiry must
only affect the matching token.

## 13. Shrinking (M5)
`core/src/shrink.rs`, generic over the scenario's request type, taking a function
that runs a scenario and returns, if it fails, the violated invariant's name and
the violation time (step 3 needs the time).
1. Confirm the input fails.
2. Small subsets: if the input has at most 20 faults, try every subset of its
   faults of size 0, 1, 2 and 3, smallest size first, then in index order (ops
   and deadline unchanged). The first subset that fails the **same invariant**
   replaces the faults. With more than 20 faults, skip this step. (ddmin alone
   can get stuck on a larger set when the failure has two independent causes.)
3. ddmin over faults, then over client ops: remove chunks, halving the chunk size;
   keep a removal only if the same invariant still fails. Repeat both passes
   until nothing changes.
4. Then lower `deadline` to the violation time. Keep the lower deadline only if
   the result still fails the same invariant.
Deterministic, and the result is never larger than the input.

## 14. State snapshots for viewers
After a handler runs, if `describe()` is not null and differs from the node's
last value, append `Event::State { node, state }`. Viewers rebuild any node's
state at any step from the trace alone.
- A crash clears the node's remembered state, so the first non-null state after
  a restart is logged again, even if it equals the state before the crash.
- Viewers treat a crashed node as having no state, from its `Crash` event until
  its next `State` event.
- `describe()` is only for viewers: it must not change behaviour. State events
  change trace hashes, not outcomes.
- Lock service: every role describes itself (`role` plus its fields: the
  coordinator's token and holder, the resource's highest and last accepted
  token, a locker's phase with its request, token and lease end). The variant is
  not part of the state, so both variants log the same states until the fenced
  resource first rejects a write.

## 15. CLI (M5/M6)
Dependencies: `clap` (derive), `rayon`, `serde_json`, and `ratatui` with
`crossterm` for the terminal viewer (section 20). The only crate with files,
threads and a terminal.
```
evocation list
evocation run    --app A [--variant V] --seed N [--swarm] [--trace out.jsonl]
evocation hunt   --app A [--variant V] [--seeds 0..10000] [--jobs N] [--swarm]
evocation replay --app A [--variant V] --file scenario.json [--trace out.jsonl]
evocation shrink --app A [--variant V] (--seed N [--swarm] | --file f.json) [--out min.json]
evocation tui    --app A [--variant V] (--seed N [--swarm] | --file f.json)
evocation mcp
```
`hunt` reports the **lowest** failing seed whatever the thread timing, and treats
`EventLimit` as a failure to report. `run` and `replay` print outcome and trace
hash. `hunt` uses `AppSpec.check`. Exit code: 0 clean, 1 violation or
`EventLimit`, 2 usage or input error (including shrinking a scenario that does
not fail). Bad input never panics.
- `--jobs` is 1 to 256; anything else exits 2.
- `hunt` prints a replay hint for any failure, and a shrink hint only for a
  violation (an `EventLimit` run cannot be shrunk).
- `shrink` prints `faults: A -> B`, `ops: C -> D` and the old and new deadline.
- `--swarm` builds a seed's scenario in swarm mode (`AppSpec.generate_swarm`,
  section 8). A seed means a different scenario with and without it, so
  `hunt --swarm` puts `--swarm` in its `replay:` and `shrink:` hints, and
  `run` and `hunt` say "swarm" in their first line. `shrink --swarm` needs
  `--seed`: a file already holds its faults, so `--swarm` with `--file`
  exits 2. `replay` has no `--swarm` for the same reason. Without `--swarm`
  every output is the same as before.
- Output never panics. A closed stdout pipe (`| head`) is not an error: printing
  stops, file writes still happen, and the exit code is the command's own. Any
  other stdout write error exits 2.

## 16. Web playground (M6)
**Dependencies** of `web/`: `wasm-bindgen` (exact version, so wasm-pack fetches
a matching `wasm-bindgen-cli`), `serde`, `serde_json`, `evocation-core` and the
apps. Built with `wasm-pack build --target web`.

**Wrapper** (`web/src/lib.rs`, a `cdylib` + `rlib`): plain Rust functions that
return `Result<String, String>`, tested natively, and thin `#[wasm_bindgen]`
exports over them. Every export returns one JSON string, `{"ok": ...}` or
`{"error": "..."}`. Errors are returned, never thrown, and bad input never
panics.
- `list_apps()`: name, description and variants of each app.
- `list_scenarios()`: the scenario gallery, in manifest order. For each file:
  `app`, `variant`, `name` (file name without `.json`), `title` (the first
  comment line), `path` (from the repository root), `comment` (all its lines)
  and `scenario` (the file's text, an opaque string for `run`).
- `hunt(app, variant, start, count)`: checks seeds `start..start+count` in
  order and reports the **lowest** failing seed (violation or `EventLimit`) with
  its outcome and scenario, as the CLI does, or `null`. A seed that errors ends
  the hunt with that error. `count` is 1 to 10,000 per call.
- `edit_faults(scenario, faults)` (R7.8, section 21): the scenario with its
  fault list replaced by `faults` (a JSON array), after checking each one,
  as `{scenario, summary}`.
- `run(app, variant, source)` and `shrink(app, variant, source)`: `source` is a
  seed (decimal digits) or a scenario (JSON object). Since M8, `hunt`, `run`
  and `shrink` take a last argument `swarm` (section 21): a seed then builds
  its swarm-mode scenario, and `swarm` with a scenario is an error. `run` returns the outcome,
  the trace hash, the trace entries and the scenario. `shrink` returns the
  shrunk scenario and the faults and deadline before and after.

**Crossing into JavaScript:**
- Seeds cross as decimal strings, hashes as 16-digit hex strings (as the CLI
  prints them). JavaScript numbers cannot hold every u64.
- Scenario JSON is an opaque string in JavaScript: it is passed back to the
  wrapper exactly as received, never parsed and re-serialized (that would round
  u64 seeds). For display the wrapper sends the faults separately.
- In trace entries and fault lists, integers above 2^53 - 1 (for example disk
  digests) are sent as strings, so nothing shown is rounded.

**Static site** (`web/static/`): plain HTML, CSS and JS modules, no framework,
no build step besides wasm-pack (output in `web/static/pkg/`, not committed).
- Hunt and shrink run in a Web Worker so the page stays responsive. The worker
  hunts in chunks and reports progress; Stop terminates it and starts a fresh
  one.
- If the worker breaks, the page recovers. A call that throws (a wasm trap:
  a panic, or out of memory) comes back marked `fatal`, because the wasm
  instance must not be used after a trap. An error that escapes the worker,
  or one that stops it from loading, fires its `error` event. Either way the
  job shows the error, the worker is terminated, and the next call starts a
  fresh one. That happens on the next call rather than at once, so a worker
  that cannot load does not restart in a loop. A worker killed without any
  event still leaves Stop.
- UI: app and variant picker; Hunt (start seed and count); seed box with Run and
  Shrink; event timeline with step and jump controls (start, previous, next,
  end, jump to violation, slider); per-node state panel rebuilt from `State`
  events up to the selected entry (a crashed node shows as down); message list;
  violation highlighted; trace hash shown (to compare with the CLI).
- After Shrink, the faults before and after are shown, and the shrunk scenario
  can be replayed in the timeline.
- **Scenarios gallery.** Random seeds never find some failures (`figure-8`
  passes every seed), so the page also offers scenario files. Choosing one sets
  the app and variant, runs the file through the normal `run` path and shows it
  in the timeline. A story panel shows its comment lines: the title, the
  expected outcome, then one button per step. A step starts with its time,
  floored to the millisecond ("2.161 s: ..."). Clicking it selects the first
  trace entry at or after that time. The panel shows the matching
  `evocation replay --app A --variant V --file <path>` line. Any other run
  (a seed, a hunt, a shrunk replay) or a change of app or variant takes the
  story off the page.
- **Gallery files**: `apps/raft-kv/scenarios/figure-8.json` (hand-built) and
  the shrunk scenario of each pinned shrink seed of a shipped failing variant:
  `apps/lock-service/scenarios/stale-write.json` (buggy 453),
  `apps/lock-service/scenarios/slow-node.json` (buggy, the slow-nodes-only
  scenario of seed 3, shrunk; section 12) and
  `apps/raft-kv/scenarios/` `stale-reads.json` (53), `amnesia.json` (17),
  `lying-fsync.json` (0) and `rollback.json` (19), plus the hand-built
  `apps/raft-kv/scenarios/lease-reads.json` (section 17). `stale-appended.json` and
  `commit-unvouched.json` stay out: their bug flags exist only in tests.
- **Pass rule**: each gallery file fails its own variant, and the app's
  correct servers show that the failure belongs to that variant:
  - `figure-8.json`, `stale-reads.json` and `lease-reads.json` pass on
    `correct`, and
    `stale-write.json` and `slow-node.json` pass on `fenced` (the lock
    service's correct version; its default variant is `buggy`).
  - `amnesia.json`, `lying-fsync.json` and `rollback.json` belong to variants
    that run the correct servers in a broken environment, so `correct` cannot
    pass them. Instead `correct` gives the same outcome as the variant, and
    passes once the file's own environment faults (Amnesia, LyingDisk or
    Rollback) are removed.
- **Manifest**: one list in `web/src/lib.rs` names each file's app, variant
  and path. The deploy publishes only `web/static`, so the files are compiled
  into the wasm with `include_str!` rather than fetched.
- **File format**: a scenario plus a `comment` array (ignored by the
  simulator). Line 1 is the title. Line 2 is the expected outcome:
  "Expected: V fails I at T s; G passes.", where G is the app's correct
  version (`correct`, or `fenced` for the lock service). For a variant that
  runs the correct servers in a broken environment (`amnesia`, `lying-fsync`,
  `rollback`) G fails the same way, so line 2 instead says that with its K
  faults removed the file passes. Every later line is a step beginning with
  its time, in order, none after the violation, and the last one reaches it.
  Each story is checked against the trace of exactly that file, event by
  event.
- All text from the wrapper is rendered with `textContent`, never `innerHTML`.
- Asset paths are relative, so the site works under `/evocation/` on Pages.
- The playground never depends on a server.

**Checks and deployment:**
- `web/compare.mjs` (Node, no packages) loads the wasm build and runs the CLI on
  seeds 0..200 plus 453 for every variant of both apps. It fails on any
  difference in outcome or trace hash, and on any difference in the shrunk
  scenarios for lock-service `buggy` seeds 11 and 453, raft-kv `stale-reads`
  seed 53, raft-kv `amnesia` seed 17, raft-kv `lying-fsync` seed 0 and
  raft-kv `rollback` seed 19. It replays every gallery file in the wasm build
  and with `evocation replay --file`, and fails on any difference in outcome
  or trace hash. A gallery file shrunk from one of those seeds must equal the
  shrunk scenario, apart from its `comment`.
- A native test reads the gallery through the manifest. It checks that each
  file fails its variant on the invariant and at the time line 2 states, and
  that its steps are well formed. It also checks that the correct servers pass
  the file, or for the three environment variants that they pass once the K
  faults are removed.
- `check.sh` also builds `evocation-web` for `wasm32-unknown-unknown`.
- GitHub Actions: on pull requests run `check.sh`, build the wasm and run
  `compare.mjs`; on push to `main` do the same and deploy `web/static/` to
  GitHub Pages (source: "GitHub Actions"). Tool and action versions are pinned
  (actions by commit SHA).
- Serve locally with any static file server from `web/static/`, for example
  `python3 -m http.server -d web/static`.

## 17. Raft KV (M4)
- 5 nodes. `Msg`: RequestVote and AppendEntries with their replies. `Timer`:
  Election (randomised via `ctx.rand_range`), Heartbeat.
- `currentTerm`, `votedFor` and the log are written **and fsynced** before any
  message or response that depends on them. Must be correct with torn writes.
- A new leader appends a no-op. A leader commits by counting replicas only for
  entries of its current term.
- `Request`: `Get`, `Put`, `Cas`, all (including reads) go through the log.
  `Response`: `Value`, `Ok`, `CasFailed`, `NotLeader{hint}`.
- `NotLeader` is sent only if the operation was **not** appended. If the outcome
  is unknown, send nothing (the operation stays pending).
- Invariants: election safety, log matching, leader completeness, state-machine
  safety. Each remembers what it saw (a leader per term, entries seen committed
  or applied), so a crash cannot erase the evidence.
- The scenario has random client ops over a few keys.

**Parameters:**
- Variants: `correct` (the default, every bug off), `stale-reads` (the
  `stale_reads` flag, below) and `amnesia` (correct servers, broken
  environment, below), `lying-fsync` (correct servers, lying disks, below)
  `figure-8` (the `commit_old_terms_by_count` flag, below), `rollback`
  (correct servers restored from old snapshots, below) and `lease-reads`
  (the `lease_reads` flag, below). `correct`, `stale-reads`, `figure-8` and
  `lease-reads` get the same scenario for a seed; `amnesia`
  gets that scenario plus 6 `Amnesia` faults, `lying-fsync` plus 8 lying-disk
  windows, each with a crash inside it, `rollback` plus 12 snapshot-and-rollback
  pairs. Swarm mode (`generate_swarm`) adds the same extra faults.
- Timing: election timeout 150-300 ms (drawn anew each time), heartbeat
  every 50 ms, at most 4 entries per AppendEntries (small on purpose, so a
  follower that is behind catches up over several rounds).
- Persistence: term, vote and log are one disk record, written and fsynced
  at the end of any handler that changed them.
- Scenario: 5 nodes, 10 s, torn writes, the 12 random faults of section 8, and
  100 client ops from 4 clients over keys `a`, `b`, `c`, each sent to a random
  node. Ops are a third each `Get`, `Put` and `Cas`. A `Cas` expects one of the
  3 most recent values written to its key before it (in time order), or
  absence if there were none.
- Random streams (domain `Scenario`, key `(i, k)`): fault `i` `(i, 0)`, op `i`
  `(i, 1)`, the `Cas` look-back of op `i` `(i, 2)`, `Amnesia` fault `i`
  `(i, 3)`, lying-disk window `i` and its crash `(i, 4)`, snapshot-and-rollback
  pair `i` `(i, 5)`, and in the fail-slow test only, slow window `i`
  `(i, 6)`. No two draws share a stream. Swarm mode draws its random
  faults from its own domain (section 8); the other keys are the same.
- Limits: 1 to 16 nodes, `max_events` at most 200,000.

**Deliberate bugs.** A `Bugs` struct of flags, all off in `correct`, each
breaking one rule so tests can show the checks are not vacuous:
`vote_twice`, `skip_vote_log_check`, `skip_prev_check`, `apply_uncommitted`,
`skip_fsync`, `forget_vote_on_restart`, `commit_unvouched` (a follower commits
past the last index the leader vouched for), `accept_stale_appended` (a leader
acts on replies from older terms), `keep_vote_on_new_term` (a liveness bug,
caught by a convergence test rather than an invariant), `stale_reads` and
`commit_old_terms_by_count` and `lease_reads`. `stale_reads` is shipped as
variant `stale-reads`, `commit_old_terms_by_count` as `figure-8` and
`lease_reads` as `lease-reads`; the others are for tests only.

**`stale_reads`:** a server that believes it is leader answers a `Get` at once
from its own applied map, without appending it to the log. A leader that was
deposed without hearing of it, or a new leader that has not yet applied its
predecessor's last writes, returns an old value. The logs stay correct, so the
four invariants cannot see it; only the linearizability check (section 18) can.
On seeds 0..500 it fails 8 seeds, all as `linearizability`, the first on seed
53, which shrinks from 12 faults and 100 ops to 2 faults (a network storm and a
partition of n0) and 6 ops.

**`amnesia`:** the correct servers, run on the normal scenario for the seed
plus 6 `Amnesia` faults (section 8), each at a random time on a random node,
down for 10 ms to 2 s. They come from their own streams, so the normal faults
and the ops are the same as for `correct`. The servers do nothing special: a
wiped server finds no record on disk and starts like a new one, with an empty
log, term 0 and no vote. It can then vote again in a term it already voted in,
and it no longer counts as a replica of entries it had stored, so an entry
the leader counted as committed may survive on fewer than a majority. Correct
servers are expected to break; the point is that the checks notice.
Counts tried on seeds 0..500 (failing seeds, first failing seed): 1 (1, 435),
2 (2, 435), 3 (3, 153), 4 (7, 19), 6 (14, 17), 8 (30, 17). With 6, 13 seeds
fail `leader-completeness` and one (394) `state-machine-safety`; the first,
seed 17, shrinks from 18 faults and 100 ops to 7 faults (4 of them `Amnesia`)
and 6 ops, and still fails `leader-completeness`. Without its `Amnesia`
faults the shrunk scenario passes.

**`lying-fsync`:** the correct servers, run on the normal scenario for the
seed plus 8 `LyingDisk` windows (section 8). Each window starts at a random
time on a random node and lasts 10 ms to 2 s; at a random moment strictly
inside it, the same node crashes for 10 ms to 2 s (the power cut the lie
hides). The windows come from their own streams, so the normal faults and the
ops are the same as for `correct`. The servers do nothing special: they fsync
before answering, as always, and cannot tell that the fsync lied. After the
crash a server has lost (or, with torn writes, partly kept) the term, votes
and entries it wrote during the window, although it already answered as if
they were saved. An entry the leader counted as committed may then survive on
fewer than a majority.
Windows tried on seeds 0..500 (failing seeds, first failing seed): 1, 2, 3
and 4 (none), 6 (5, 19), 8 (7, 0), 10 (9, 4), 12 (9, 4), 16 (11, 61). All
failures are `leader-completeness`. With 8, seeds 0, 15, 19, 61, 94, 139 and
293 fail; seed 0 shrinks from 28 faults and 100 ops to 12 faults (one
`LyingDisk`) and 1 op, and still fails `leader-completeness`. Without the
`LyingDisk` fault the shrunk scenario passes.

**`rollback`:** the correct servers, run on the normal scenario for the seed
plus 12 pairs. Each pair is a `DiskSnapshot` of a random node at a random
time and, 1 to 5 s later, a `Rollback` of the same node, down for 10 ms to
2 s. A rollback past the deadline does not happen. The pairs come from their
own streams, so the normal faults and the ops are the same as for `correct`.
The servers do nothing special. A restored server reloads the term, vote and
log it had at the snapshot and carries on as if nothing happened. It forgets
any vote it cast and any entry it stored since. Unlike an `amnesia` server it
looks healthy: its log is not empty, so it can still win elections. It can
also vote again in a term it already voted in, once it hears that term again.
Pairs and gaps tried on seeds 0..500 (failing seeds, first failing seed):

| gap | 1 pair | 2 | 4 | 6 | 8 | 10 | 12 | 16 |
|---|---|---|---|---|---|---|---|---|
| 0.1-1 s | 0 | 0 | 1, 440 | 10, 100 | 10, 3 | | | |
| 0.1-3 s | 0 | 0 | 4, 41 | 7, 41 | 8, 6 | | | |
| 1-5 s | 3, 74 | 3, 74 | 8, 74 | 8, 219 | 12, 48 | 21, 33 | **27, 19** | 43, 16 |
| 2-6 s | | | 4, 4 | | 15, 33 | | 30, 15 | |

With 12 pairs and a 1-5 s gap, 27 seeds fail: 24 `leader-completeness`,
seed 195 `election-safety`, and seeds 427 and 487 `state-machine-safety`.
The first, seed 19, shrinks from 36 faults and 100 ops to 9 faults (3
rollbacks) and no ops. It still fails `leader-completeness`, and it passes
without its rollbacks.

**`commit_old_terms_by_count`:** in `advance_commit`, a leader commits the
highest index stored on a majority even if that entry is from an older term.
This is the mistake shown in Figure 8 of the Raft paper (section 5.4.2). A
later leader whose log lacks the entry can still win and overwrite it.

**Hand-built scenarios** (`apps/raft-kv/scenarios/`, with a README). Some
bugs need an order of events so precise that random seeds never produce it.
These files write the schedule down with exact times: crashes, pauses,
partitions, link cuts and slow clocks. The network delay is fixed at 10 ms,
with no drops or duplicates. Each file has a `comment` field (ignored by the
simulator) that explains it step by step. Each file fails with its bug and
passes on `correct` (tests in `tests.rs`):
- `figure-8.json`: variant `figure-8` fails `leader-completeness` at 1.149 s.
  The hard part is that a new leader appends a no-op of its own term, which
  normally travels with the old entries. Four old entries fill one batch
  (`MAX_BATCH`), so the no-op travels in a second message. The old entry
  reaches a majority and is committed by counting; the leader then crashes
  and its links are cut before the no-op arrives. `evocation hunt --variant
  figure-8 --seeds 0..10000` finds no failure, although the flag changes the
  run (the trace hash differs from `correct`) on 444 of those seeds.
- `stale-appended.json`: `accept_stale_appended` fails `leader-completeness`.
  A paused follower holds the leader's old-term AppendEntries. The leader's
  log is cut back and it is re-elected. Then the follower's stale success
  reply makes the leader count it as storing the new no-op, so the no-op is
  committed with two real copies.
- `commit-unvouched.json`: `commit_unvouched` fails `state-machine-safety`.
  A paused follower with stale entries rejects 9 held AppendEntries at once.
  The leader backs up one index per rejection, to index 1, and a short link
  cut drops the retries that would repair the follower's log. The next
  heartbeat vouches only for entries 1 to 4, and the buggy follower commits
  and applies its stale entry 6.

**`lease_reads`** (Raft dissertation, section 6.4.1). Not a bug in itself: a
textbook optimisation that is correct only while clocks drift less than an
assumed bound. CockroachDB's Jepsen tests showed the same thing: clock offsets
beyond the configured maximum broke its guarantees.
- Each leader broadcast is a heartbeat round. The leader notes its start on
  its own clock, and the AppendEntries carry the round number, which every
  answer echoes. The field is left out of the JSON when unset, so other
  variants' messages and traces are unchanged.
- Any answer in the leader's term counts as an acknowledgement, success or
  not. Once a majority (the leader included) has acknowledged a round, the
  leader holds a lease until round start + `LEASE` on its clock. `LEASE` is
  `ELECTION_MIN / (1 + MAX_DRIFT)`: 150 ms / 1.01 = 148.514 ms, with
  `MAX_DRIFT` = 1% (10,000 ppm).
- While the lease holds, and only once an entry of the leader's own term is
  committed, a `Get` is answered at once from the leader's applied map.
  Otherwise it goes through the log, as in `correct`. A new leader's map may
  lack entries an earlier leader committed until its own no-op commits.
- **Two rules from section 4.2.3, with `lease_reads` only.** A server ignores
  RequestVote (not even adopting its term) while it leads, and for a minimum
  election timeout (150 ms on its own clock) after it last heard from its
  leader. A restarted server does the same for 150 ms after the restart,
  because it may have answered a heartbeat just before the crash. Without
  these rules a rival could win during a lease even with perfect clocks: a
  voter that just acknowledged the leader could still vote for a candidate
  whose timer fired. Ignoring a message is always safe in Raft, so these
  rules cost only liveness.

*Why it is safe when clocks drift less than `MAX_DRIFT`* (no clock runs more
than 1.01 times as fast as another, and no clock jumps):
- Let round r start at true time T. Every follower in the acknowledging
  majority got the round at T or later and then refuses votes for 150 ms on
  its own clock.
- A new leader needs a majority of votes, so at least one of them comes from
  that acknowledging majority. That vote cannot come before that follower's
  150 ms have passed.
- During the lease, the leader's clock advances `LEASE` = 150 / 1.01 ms. A
  follower's clock runs at most 1.01 times as fast, so it advances at most
  150 ms over the same true time. The follower's window therefore lasts at
  least until the lease ends.
- So no other leader exists during the lease. The leader's map, complete
  once its own no-op is committed, holds every write a client was told
  succeeded, and a lease read is linearizable.
- A `ClockSkew` fault breaks the assumption. A leader whose clock jumps back,
  or runs slow, holds its lease too long in true time. A voter whose clock
  jumps forward, or runs fast, starts voting too early.

*Results:*
- With the ClockSkew faults removed from each generated scenario,
  `lease-reads` passes seeds 0..500, with no Unknown verdict.
- Gets on those seeds: 2,473 answered from the lease (mean 23.4 ms) and 194
  through the log (mean 276.3 ms), mean 41.8 ms overall. `correct` answers
  2,518 Gets on the same scenarios, mean 63.0 ms.
- **Random seeds do not find the failure, even with clock skew.** Seeds 0..500
  of the normal scenarios all pass (pinned in a test), `hunt` finds none in
  0..10,000, and none in 0..3,000 with `--swarm`.
- Rate skew alone (±20%) cannot break the lease. A new leader needs at least
  250 ms: 150 ms of vote refusal, then an election timeout of at least
  150 ms, both shortened by at most 1/1.2. A lease stretched by a slow clock
  lasts at most about 185 ms (148.514 / 0.8).
- A stale lease read needs the leader cut off, a large clock jump, a write
  done on the new leader and a read sent to the old one, all within about
  150 ms. Adding extra ClockSkew faults to the scenario did not help much:
  6, 12 or 24 jumps of up to 500 ms, and 6 of up to 2 s, gave no failure on
  seeds 0..500; 12 of up to 2 s gave one (seed 191). That scenario is not
  shipped.
- `scenarios/lease-reads.json` builds the schedule by hand, like
  `figure-8.json`. Leader n0's clock jumps back 0.5 s as a partition cuts it
  off, and it serves a stale read at 1.310 s. The file fails `lease-reads`
  on linearizability, passes `correct`, and passes `lease-reads` once its
  ClockSkew fault is removed.

**Slow nodes** (a test, not a variant). The correct servers, run on the
normal scenario plus 4 `SlowNode` windows (random node, start, 10 ms to 2 s,
factor 5 to 50, stream `(i, 6)`), pass seeds 0..500: no invariant fails and
every history is linearizable. They answer more slowly. Time from invoke to
answer, over answered operations only:

| | without slow nodes | with slow nodes |
|---|---|---|
| all answers: mean, max | 63.6 ms, 2066.9 ms (44,118 answers) | 106.6 ms, 8644.5 ms (43,826) |
| answers other than `NotLeader`: mean, max | 64.8 ms, 1952.9 ms (7,765) | 78.8 ms, 5875.9 ms (7,004) |

Raft does not use time for safety, so slowness costs latency and some
answers, never correctness.

**Known limit:** clients do not retry or follow `hint`, so most ops are
answered `NotLeader` (about 73% over seeds 0..10000), about 16% complete and
the rest stay pending. Safety is still checked on every op that completes.

## 18. Linearizability checker (R4.2)
`core/src/lin.rs`: Wing & Gong search with memoization on (set of linearized
ops, model state), over a pluggable model:
```rust
pub trait Model {
    type State: Clone + Ord;
    type Request;
    type Response;
    fn init(&self) -> Self::State;
    /// Next state if `resp` is a legal answer (`None` = pending, any answer).
    fn apply(&self, s: &Self::State, req: &Self::Request,
             resp: Option<&Self::Response>) -> Option<Self::State>;
}
```
Pending ops may take effect at any point after invocation, or never. `NotLeader`
ops are excluded. The KV history is checked per key to keep the search small. A
search budget reports `Unknown` rather than hanging. It runs after a simulation
ends and its failure is reported as invariant `linearizability`.

**Details:**
- `lin::check(model, history, &mut budget) -> Verdict` (`Linearizable`,
  `NotLinearizable { longest }`, `Unknown`). Each search step costs one unit
  per 64 operations (the memo key size), so the budget bounds time and memory.
  One budget of 2,000,000 covers a run. Keys are checked in order; each gets
  the remaining budget divided by the keys still to check and returns what it
  does not use. All keys together use at most 2,000,000, and with `k` keys each
  gets at least 2,000,000 / `k`, so a key that needs no more is fully checked
  whatever the others do: a hostile key cannot hide a violation on another.
  Correct servers on seeds 0..2000 use at most 135 per run (39,533 before
  pruning); a used-up budget costs about 0.5 s.
- **Pruning.** Before a key is checked, its pending operations that cannot
  change the verdict are dropped: every unanswered `Get`, and every unanswered
  `Put` or `Cas` whose new value appears, on that key, in no answered `Get`
  value, no `CasFailed` current value and no `Cas` expected value (answered or
  not). Network storms leave many writes unanswered, and each one could double
  the search. Sound because an unanswered operation may always be treated as
  never having happened, and a value nobody observed must have been
  overwritten before anyone could see it (the full argument is on `prune`). A
  test checks that `lin::check` gives the same verdict before and after
  pruning on 100,000 random histories of 1 to 8 operations.
- An operation answered at the same time as another was invoked counts as
  concurrent with it (this can only accept more histories).
- The check runs only when the run `Completed` (an invariant violation or
  `EventLimit` already ends it). Its failure is a `Violation` whose
  `Event::Violation` is appended as the last trace entry, at the time of the
  last event. Runs that pass are unchanged, so their traces and hashes are too.
- `Unknown` is reported as invariant `linearizability-unknown`: not a pass, and
  a different name, so shrinking never trades a real violation for it.
- Raft KV: `apply_uncommitted` fails the check with the four invariants off
  (first on seed 10). `stale_reads` fails only the check (section 17). No
  other deliberate bug fails it on seeds 0..500.

## 19. Hunt farm
Superseded by section 22.

## 20. Terminal viewer (R6.5)
`evocation tui` steps through one run's trace in the terminal (`cli/src/tui.rs`,
ratatui over crossterm). Only `cli/` changes; the core and the apps are untouched,
so N1-N3 still hold.
- **One run.** The scenario comes from a seed (as `run`, with `--swarm` allowed)
  or a file (as `replay`). It runs once through `AppSpec.run` before the screen
  opens. Stepping only moves a cursor over the finished trace; nothing is
  simulated again.
- **Layout.**
  - Top: app, variant, seed or file, and a banner: red with the violated
    invariant, its time and message; green "passed" for a run with no
    violation; yellow for the event limit. Below it, the cursor's position and
    time.
  - Left: the timeline, as index, time and one line per event (the web page's
    wording). The cursor is highlighted, and the violation entry is in red.
  - Right: a node table rebuilt from the entries up to the cursor. Status (up,
    crashed or paused) comes from `Crash`, `Restart`, `Pause` and `Resume`.
    Role and state come from the latest `State` event: term, log and commit
    for Raft KV, holder and token, highest token or phase for the lock service.
  - Bottom: the key help line, the time prompt while typing, or a note.
- **Keys.** Up/Down or j/k one event; PgUp/PgDn one page (the timeline's
  height); Home/End; `v` the violation; `t` then a time in ms (up to three
  decimals, parsed exactly, no floats) and Enter jumps to the first entry at
  or after it, or the last entry if there is none (Esc cancels, bad input
  leaves the cursor and says so); `q`, Esc or Ctrl-C quits.
- **Terminal.** `ratatui::try_init` enters raw mode and the alternate screen
  and installs a panic hook that restores the terminal. `ratatui::restore`
  runs on every way out of the loop, including a terminal error. If stdout is
  not a terminal the command exits 2 with a message, before running anything.
  The exit code is otherwise the one `run` would give (0 passed, 1 violation
  or event limit).
- **Tests** (no real terminal): `Viewer` draws into ratatui's `TestBackend`
  and takes key events directly. They cover the banner for lock-service buggy
  seed 11, `v` landing on trace entry 1562, `t` with whole and fractional
  times, past the end and with bad input, "passed" for raft-kv correct seed 1,
  the stepping keys, the node table following seed 453's pause, and the time
  parser.

## 21. Playground v2 (M7)
Plain JS, no framework, no server, as section 16.
- **Cluster view**: SVG. Nodes on a circle, role and term from `describe()`;
  crashed and paused from fault events. A message is drawn from its send event
  to its deliver or drop event. Partitions and cut links come from fault
  events up to the cursor.
- **Model** (`web/static/model.js`, pure, tested with `node --test web/`
  against CLI trace fixtures in `web/fixtures/`): the cluster at a cursor.
  Messages pair oldest first per link (from, to), between real endpoints:
  each client is its own endpoint (the view still draws all clients as one
  point). `Sent` adds one, and a client's `Invoke` is its request's send.
  `Duplicated` (no payload in the trace) copies the `Sent` just before it.
  `Delivered` takes the oldest with its payload. `Dropped` has no payload: a
  random drop follows its `Sent` and takes the newest. A partition or
  destination-down drop happens on arrival, and delays and pauses reorder
  arrivals, so it takes the oldest message whose payload P has more copies in
  flight than later deliveries need, else the oldest. The need for P on link
  L after entry i is the maximum, over later entries on L, of (Delivered of P
  so far) - (Sent, Invoke or Duplicated of P so far), floored at 0. Over every
  app and variant, seeds 0..59 with and without swarm (1080 traces), every
  delivery pairs with a message of its own payload.
- **Playback**: a time cursor over the trace. Speeds are virtual time per real
  second: 1x is 1 ms per second, 10x and 100x are 10 and 100 ms. Timeline
  markers come from fault and violation events; a dropped message flashes for
  0.6 real seconds at any speed.
- **Selection** (R7.3): one selected event; panes highlight what it names.
  `involved(model, index)` in `model.js` gives its nodes, whether it names a
  client, its message (paired as above) and the related entries: the other
  end of its message (send and arrival or drop) and of its request (`Invoke`
  and `Return`; a `Return` names the node of its `Invoke`). The cluster view
  rings those nodes and the clients and draws the message's link in the
  selection colour; the event lists mark the related rows; the node table
  marks the nodes. Hovering or tapping a node shows its state at the cursor
  under the view.
- **Side by side** (R7.4, refined for `feat/m7-side-by-side`): a "Side by
  side" block in the Run panel. "Compare with" lists the app's other
  variants; "Run side by side" runs the scenario on show (Rust's string, so
  a seed, a gallery file, a shrunk or an edited scenario alike) on that
  variant. Faults a variant adds for a seed are those already in the
  scenario, so the two runs share every fault and op. `compare.js` (pure,
  tested in `web/side.test.mjs` against CLI traces) gives the first
  difference with `firstDifference` and the entry to mark on each side (the
  shorter trace's last entry if one is the start of the other). The block
  shows both outcomes and hashes, a line naming the two entries at the
  difference ("figure-8 #577 State ... / correct #577 Sent ..."), "Jump to
  the difference", and two event windows, one per variant, that follow the
  cursor: up to the difference both show the same index, after it the
  other run shows the last entry at or before the cursor's time. The
  difference gets a timeline marker and an outline in both windows and in
  the main event list. A new run clears the comparison; it has no link.
  Styles are new classes only (another branch restyles the page).
- **Guided tour** (R7.5, `web/static/tour.js`): comment steps that start with
  a time ("0.191 s: ...", the format the gallery test enforces) become tour
  stops. A tour bar above the cluster view (Previous step, Next step, "Step k
  of n" and the step's text) moves the cursor to the first entry at or after
  the stop's time; clicking a step in the story panel does the same.
- **URL** (R7.6, `web/static/link.js`):
  `#app=A&variant=V&seed=N|file=NAME&swarm=1&t=MICROS`. Opening a URL
  runs it and moves the cursor (the last entry at or before `t`). The page
  writes the URL with `history.replaceState` after each run and cursor move
  (at most every 300 ms), so no history entry per step; `swarm` only when on,
  `t` only with a seed or file. A shrunk scenario has no link: the URL then
  keeps only app, variant and swarm. Editing the hash on an open page opens
  the new link (not while a job runs). Parsing falls back value by value and
  lists every problem in a notice: unknown keys and repeated keys are
  ignored; an unknown app or variant shows the defaults (first app, its first
  variant) and runs nothing; a seed must be a u64 in decimal (leading zeros
  dropped); a file names its own app and variant (a different `app` or
  `variant` is reported, `swarm=1` is turned off); a seed and a file together
  run neither; `swarm` is `1` or `0`; `t` is whole microseconds, clamped to
  the run's end with a message. Tests in `web/link.test.mjs` run against the
  real catalogue (`evocation list` and the gallery manifest).
- **Fault editing** (R7.8): an "Edit faults" panel shows the faults of the run
  on show as a form: one row per fault (time, kind, one box per field, in
  microseconds), Remove, and Add fault (at the cursor's time). The form's
  data is `web/static/faults.js` (pure, tested in `web/faults.test.mjs`):
  it knows every kind of core's `Fault` and writes the rows as JSON text with
  digits copied as typed, so JavaScript never rounds a number. The wrapper's
  `edit_faults(scenario, faults)` (section 16) checks every fault and
  returns the new scenario: serde parses each `{at, fault}` (unknown fields
  rejected), then nodes must exist, a cut link needs two different nodes,
  a partition a non-empty group, a slow node factor at least 1, a clock
  rate from 1 to 10,000,000 ppm (at most 10 times normal speed: at
  4,294,967,295 a raft-kv run hits the event limit with 246k entries, a
  31 MB reply and about 1.5 GB of memory; generators stay within 0.8 to
  1.2 times), and a network `delay_min <= delay_max` with ppm values at most
  1,000,000. A fault after the deadline is allowed (variants generate some;
  it never happens). Every fault of the generators and the gallery passes,
  and writing them back unchanged gives the same trace hash (a native test).
  The list is sorted by time (stable); everything else is kept, except the
  `comment`, whose story no longer holds. A rejected edit shows Rust's
  error ("fault 2: node 9 does not exist ...") and changes nothing: the run
  on show, the last valid edited scenario and the form stay. A valid one
  runs through `run` and lands on the first entry where its trace differs
  from the run it was edited from (`firstDifference`: entries compared as
  JSON; if one trace is the start of the other, the shorter one's length,
  shown on its last entry). That entry gets a timeline marker, a dashed
  outline in the event list and a line with "Jump to the difference". The
  edited scenario downloads as `edited.json` (Rust's exact string), its CLI
  line is `evocation replay --app A --variant V --file edited.json`, and
  "Shrink edited scenario" shrinks it (`evocation shrink ... --file
  edited.json`). Like a shrunk scenario it has no shareable link. Side by
  side (R7.4) will reuse `firstDifference`.
- **Swarm**: `hunt`, `run` and `shrink` take a swarm flag (a "Swarm mode"
  checkbox in the App panel; the CLI lines shown gain `--swarm`).
  `compare.mjs` compares swarm outputs too: every app and variant on swarm
  seeds 0..50, plus one pinned failing swarm seed per variant that fails in
  swarm mode (lock-service buggy 103, raft-kv stale-reads 131, amnesia 73,
  lying-fsync 161, rollback 55; the lowest failing seed from 50 up),
  which must still fail, and the shrunk swarm scenario of lock-service buggy
  seed 14.

## 22. Hunt farm (M8)
Two PRs: `feat/m8-farm` (CLI, CI, droplet scripts, publishing) and
`feat/m8-panel` (playground panel and swarm in the playground).
- **CLI**: `evocation hunt --all [--json]` checks every seed in the range
  instead of stopping at the lowest failure, and lists every failing seed in
  seed order, whatever the thread count. `--json` prints one line per failure,
  `{"seed", "outcome": {"kind", "invariant"?}}` (seed as a JSON number), then
  one summary line `{"searched": "START..END", "failures": N}`. Without
  `--json` it prints the usual first line (ending ", every failure"), one
  `seed N: <outcome>` line per failure and `N failing seeds in seeds A..B`
  (or `no failure in seeds A..B`). `--json` requires `--all`. Exit codes as
  `hunt`; a seed that errors ends it with the lowest such seed's error.
  Without `--all`, output is unchanged.
- **Binary**: a CI job on every push to `main` builds `evocation` for
  `x86_64-unknown-linux-gnu` on `ubuntu-24.04` (the droplet's glibc) and
  uploads `evocation`, `evocation.sha256` and `build.txt` (the commit SHA) to
  a fixed prerelease tag `farm-latest`, replacing the old assets. Release
  assets are public, so the droplet needs no GitHub token. Only that job gets
  `contents: write`.
- **Droplet layout**: system user `farm` (no login shell, no sudo), state in
  `/var/lib/evocation-farm/` (`bin/`, `cursors/<app>-<variant>`, `finds/`,
  `data/`, a clone of the data repository, `ssh/` with the deploy key and
  pinned host keys, `tmp/`, and `pause`). Scripts in
  `/usr/local/lib/evocation-farm/`, owned by root, so the farm cannot change
  its own code.
- **`ops/install.sh`** (run once by the user with sudo; safe to rerun):
  creates the user and directories, generates the deploy key on the droplet
  (`ed25519`, the private key never leaves it), pins `github.com`'s SSH host
  keys from `https://api.github.com/meta`, installs the scripts and systemd
  units, and prints the public key with the next steps. It does not start
  the timer.
- **`ops/farm.sh`** (one tick):
  1. Exit at once if `pause` exists (R8.4).
  2. Fetch `evocation.sha256` from `farm-latest`. If it changed, download the
     binary, verify the checksum, swap it in atomically, and reset cursors,
     finds and totals: seeds from an older build may not replay on the site.
  3. Round robin over every app and variant: `hunt --all --json --swarm
     --jobs 1` over the next 500 seeds from the cursor; the cursor advances
     only after a hunt succeeds. Stop starting new chunks after a time budget
     (default 8 minutes), or when the pause file appears. Each chunk goes to
     the app and variant with the fewest seeds searched (ties in `evocation
     list` order), so they take turns. A variant whose hunt fails is skipped
     for the rest of the tick. `finds/<app>-<variant>.json` (totals and the
     last 20 finds) is written before the cursor, and records its own
     `next_seed`; the larger of the two wins, so a crash in between never
     counts a chunk twice. Corrupt state heals itself: at the start of a
     tick, a finds file or cursor that cannot be parsed is logged as an
     error, the finds file is moved aside to `finds/<key>.json.corrupt`
     (replacing an older one), the cursor is removed, and that key starts
     again from seed 0. Building `farm.json` never fails because of one key:
     an entry that cannot be read is published as empty.
  4. Write `farm.json` and publish it: the data repository keeps a single
     commit, amended and force-pushed, so it does not grow until February.
     The `origin` URL is set before every push, so a changed data
     repository takes effect.
     A failed push is retried on the next tick; hunting never waits for it.
  `FARM_ROOT`, `FARM_BIN`, `FARM_BUDGET_SECONDS` and `FARM_NO_PUSH=1` let it
  run locally against a scratch directory (used by `check.sh`), with
  `FARM_CHUNK` (seeds per chunk), `FARM_DATA_REPO` (push target) and
  `FARM_MAX_CHUNKS` (stop after this many chunks; unset means no limit) for
  tests. With `FARM_BIN` the build is `local`. Concurrent ticks are
  prevented with `flock`.
- **systemd**: `evocation-farm.service` (oneshot, `User=farm`, `Nice=19`,
  `CPUSchedulingPolicy=idle`, `IOSchedulingClass=idle`, `MemoryMax=300M`,
  `NoNewPrivileges`, `ProtectSystem=strict`, `ProtectHome`, `PrivateTmp`,
  `ReadWritePaths=/var/lib/evocation-farm`, `TimeoutStartSec=15min`) and
  `evocation-farm.timer` (`OnCalendar=*:0/10`, `Persistent=true`,
  `OnBootSec=2min`).
- **Service hardening**: the service also has `UMask=0077`, no capabilities
  (`CapabilityBoundingSet=` and `AmbientCapabilities=` empty),
  `RestrictSUIDSGID`, `PrivateDevices`, `ProtectClock`, `ProtectHostname`,
  `ProtectKernelTunables`, `ProtectKernelModules`, `ProtectKernelLogs`,
  `ProtectControlGroups`, `ProtectProc=invisible`, `ProcSubset=pid`,
  `RemoveIPC`, `RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX`,
  `RestrictNamespaces`, `RestrictRealtime`, `LockPersonality`,
  `MemoryDenyWriteExecute`, `SystemCallArchitectures=native`, and
  `SystemCallFilter=@system-service` minus `@privileged @resources` with
  `SystemCallErrorNumber=EPERM`.
  - **Score:** `systemd-analyze security --offline=true` goes from 8.3
    EXPOSED to 1.2 OK.
  - **Nothing dropped:** a real tick ran under all of these options as a
    transient user service: the release download with curl and sha256sum,
    jq, the hunt (also with all CPUs), and git pushing to a local
    repository. `ssh` and `git ls-remote` reached GitHub over SSH. So no
    option was removed. Blocking `@resources` is safe because systemd
    applies `Nice=` and the idle scheduling before the tick starts.
  - **Checks:** `check.sh` runs `systemd-analyze verify` on both units (the
    service with `ExecStart` pointed at `/bin/true`, since `farm.sh` exists
    only once installed). It fails if the exposure score is above 3
    (`--threshold=30`, systemd's 0-100 scale). Without `systemd-analyze` it
    prints a message and skips both.
  - **Deploying:** a unit change reaches the droplet by copying `ops/` again
    and rerunning `install.sh`.
- **`farm.json`**: `updated_at` (UTC, RFC 3339), `build` (commit SHA),
  `build_started_at`, `swarm: true`, and `variants`: one object per app and
  variant, in `evocation list` order, with `app`, `variant`,
  `seeds_searched`, `next_seed`, `failures`, `by_invariant` (name to count;
  an event limit counts as `event_limit`) and `recent_finds`, the last 20
  finds (`seed`, `invariant`, `at`), newest first. Seeds are JSON numbers;
  the farm will not pass 2^53 by February.
- **Playground panel** (`feat/m8-panel`): fetches
  `https://raw.githubusercontent.com/rustiqz/evocation-data/main/farm.json`
  with a 5 s timeout, falling back to the bundled
  `web/static/farm-snapshot.json` (marked as a snapshot). Shows the age
  ("updated 12 min ago"), seeds searched and failures per app and variant,
  and recent finds; clicking a find runs that seed in swarm mode. This PR
  also adds the swarm flag to the playground's `hunt` and `run` (R7.9).
  As built:
  - `web/static/farm.js` (no DOM; tested by `web/farm.test.mjs`) loads and
    checks the data. Any failure of the live fetch (timeout, network or HTTP
    error, not JSON, wrong shape) falls back to the snapshot, and the panel
    says why. If the snapshot fails too, the panel says the data is
    unavailable. The fetch runs alongside the wasm and nothing waits for it.
  - The panel shows the totals, a table per app and variant (seeds,
    failures, by invariant), and the newest find of each variant, newest
    first. A find whose app or variant this build does not know is shown
    but not clickable. All its text is set with `textContent`.
  - `farm-snapshot.json` is a copy of a real published `farm.json`. A test
    replays each variant's newest find in it with `evocation run --swarm`
    and checks it fails the stated invariant.
- **Security**: SSH key login only, no inbound ports but SSH, unattended
  upgrades; the deploy key can write only the data repository. `install.sh`
  does not change the SSH or firewall settings; it warns if SSH accepts
  passwords and lists the listening ports.
- **Tests**: `cli/tests/cli.rs` checks `hunt --all --json` against
  `evocation run` on every seed, with 1 and 4 jobs. `ops/farm.test.mjs`
  (`node --test ops/` in `check.sh`) runs ticks against a scratch directory
  with a large time budget and a fixed `FARM_MAX_CHUNKS`, so every cursor is
  exact. It checks:
  - `farm.json`'s shape, and its totals against `hunt --all` over the same
    seeds;
  - the exact cursors after two ticks, in fewest-seeds order;
  - that a corrupt finds file or cursor is moved aside and its key restarts;
  - that the time budget stops a tick, and a pause file changes nothing;
  - that a push to a local bare repository leaves exactly one commit, and a
    changed `FARM_DATA_REPO` takes effect. `check.sh` also runs `bash -n` and, if
  installed, `shellcheck` on `ops/*.sh`.

## 23. Real runtime (M9)
To be refined at the start of M9; fixed points:
- New crate `real/` (`evocation-real`), native only. It may use threads,
  sockets, files and the wall clock.
- Core gains a small public `host` module: create a `Ctx` for a node, call a
  handler, take the actions out. The simulator keeps its own path; trace
  hashes on seeds 0..200 plus 453, with and without swarm, are unchanged.
- One process per node: an event loop over incoming messages, client requests
  and a timer heap. `now` is the monotonic clock since process start.
- Transport: TCP, length-prefixed JSON frames, one connection per peer,
  reconnect with backoff. Messages already derive `Deserialize`.
- Disk: the durable part of `Disk` is serialisable; on fsync it is written to
  a temp file, fsynced and renamed. Restart reads it back.
- Apps expose what the runtime needs (node factory, request and response
  types, history checker) without new dependencies (N2 holds).
- Nemesis: a shell script (pause, crash/restart, iptables, tc netem) driven by
  a schedule; every applied fault is timestamped into the run record.

**Refined for `feat/m9-real-lock`** (lock-service only; raft-kv, iptables
and tc netem come in `feat/m9-real-raft`):
- `core::host`: `Host::new(id, peers, seed, incarnation)` holds what a `Ctx`
  borrows (rng from `Domain::Node`, keyed `(id, incarnation)`, and the timer
  counter). `Host::call(now, disk, node, handler)` runs one handler and returns
  its `Action`s, in order, plus whether it fsynced. `Disk::durable()` and
  `Disk::from_durable()` save and load the durable part. Nothing in the
  simulator changes.
- `real/` (`evocation-real`): std only, no new dependencies. Threads and the
  wall clock are allowed in this crate alone (clippy's bans are lifted at
  its root). `evocation real` is the driver: it spawns one `evocation
  real-node` process per node and runs the nemesis. A node process:
  - listens on 127.0.0.1 and keeps one outgoing TCP connection per peer
    (reconnects with backoff; a message for an unreachable peer is
    dropped). Frames are a 4-byte big-endian length, then
    `{"from": id, "msg": ...}` as JSON, at most 1 MiB;
  - runs an event loop over messages and a timer heap, with `now` taken
    from the monotonic clock since the process started;
  - after a handler fsyncs, writes the durable disk to a temp file,
    fsyncs it, renames it over the old one and fsyncs the directory, all
    before any of its sends;
  - reports `Start`/`Restart`, `Sent`, `Delivered`, `TimerSet`,
    `TimerFired`, `Note` and `State` as core trace `Event`s, one JSON
    line each on stdout.
- Lock-service has no outside clients (lockers are nodes, so a pause hits
  one locker), so its workload is the lockers, as in the simulator. The
  driver records the history: every reported event, timestamped by the
  driver's clock. The verdict is the app's own check: the no-stale-write
  logic, moved out of the invariant into `lock_service::StaleWriteCheck`
  with the same messages. It is fed the resource's durable accepted list
  at the end, which is append-only and fsynced before every reply. A
  separate client process arrives with raft-kv, whose requests need one.
- Nemesis without root:
  - pause is `kill -STOP`, then `kill -CONT` after its time;
  - crash is SIGKILL, then after a down time a new process on the same
    disk file (`on_restart`, next incarnation).
  
  Modes: `holder` pauses a locker for 1 s right after it passes its lease
  check (it reported a `Work` timer), at most one pause at a time and
  1.5 s apart; that is longer than the coordinator's 400 ms hold, so
  another locker can take the lock. `random` pauses or crashes a random
  node every 0.5 to 2 s. `both` (the default) does both, and `none` does
  neither.
- Run record (`--out`, JSON): app, variant, seed, nodes, ports,
  duration_ms, nemesis, faults `[{at_us, kind, node}]`, history
  `[{at_us, node, event}]` and verdict `{ok, invariant, message}`.
  `evocation real --app lock-service --variant V --duration S [--out F]
  [--nemesis M] [--seed N] [--port P]` exits 0 if the verdict holds, 1 if
  it does not, and 2 on bad input. Without `--port` the system picks free
  ports.
- The run ends by killing every process; a pause still on at the end has
  no `resume` entry (until `feat/m9-real-memory`, below). A node process that exits on its own is an error.
  A node also exits when its stdin closes, so it never outlives the driver.
  The driver kills its processes on any error too.
- R9.6 test (`cli/tests/real.rs`, Linux only; it needs the `evocation`
  binary, so it sits with the CLI's tests and runs in `cargo test`):
  - buggy with `holder` for 8 s shows a stale write;
  - fenced passes and rejects at least one stale write, so the fault did
    happen;
  - fenced with `both` for 6 s passes through a crash and restart.
  
  A run that misses its timing condition is tried again, up to 3 times. A
  violation of fenced is never retried. The tests run in parallel, about
  9 s in all.

**Refined for `feat/m9-real-raft`** (raft-kv, network faults, cleanup):
- Ports: one per link, so an iptables rule on a port cuts exactly one
  link. With `n` nodes there are `n * n` ports: node `x` accepts from peer
  `y` on `ports[x * n + y]` and from clients on `ports[x * n + x]`. Peer
  frames are unchanged; on a client port a request is
  `{"client": c, "op": n, "request": ...}` and the answer
  `{"op": n, "response": ...}`. `--port P` gives `P .. P + n * n`;
  without it a run claims a free block of 64 ports outside the kernel's
  ephemeral range with a lock file in the temp directory, so parallel
  runs (the tests) never share a port, even while a crashed node's ports
  are unbound.
- Client process (`evocation real-client`, raft-kv only): 4 clients, each
  one operation at a time with 20 to 100 ms between them, on keys a to c.
  `Get`, `Put` and `Cas` as in the simulator (values `v<op>`, a `Cas`
  expects one of the last 3 values written). A client sends to the leader
  it last heard of (a `NotLeader` hint), else to a random node, and gives
  up on an answer after 1 s: the operation stays pending. It prints one
  JSON line before each send and one per answer, timed by its own
  monotonic clock. The driver adds them to the record as `client_ops`
  `[{op, client, node, invoked_us, request, returned}]`, and the verdict
  is raft-kv's linearizability check (`linearizability::check_real`,
  same rules and budget as in the simulator). Variants: `correct`,
  `stale-reads`, `figure-8`, `lease-reads`; the others break the
  environment, which only the simulator does.
- Nemesis: `--nemesis` is `none` or a comma list of `holder`, `pause`,
  `crash`, `partition`, `netem`; `random` is `pause,crash`, `both` is
  `holder,pause,crash` (lock-service's default), `all` is every random
  kind. raft-kv's default is `random`. Every 0.5 to 2 s one enabled random
  kind is drawn. `partition` isolates 1 or 2 nodes from the others for
  0.5 to 2 s (clients still reach every node); `netem` slows the links
  into one node (delay 20 to 100 ms with jitter, loss 0 to 20 %) for
  0.5 to 2 s; at most one of each at a time. Faults are
  `{at_us, kind, nodes, detail}`; kinds `pause`/`resume`,
  `crash`/`restart`, `partition`/`heal`, `netem`/`netem-end`.
- Root: partition and netem run fixed `iptables` (a chain `EVOCATION`
  jumped to from `INPUT -i lo`) and `tc` (a `prio` qdisc on `lo` whose
  fourth band is `netem`, picked by `u32` port filters) commands, each
  through `sudo -n`; the driver itself refuses to run as root. If sudo
  refuses, the run fails before it starts and names `ops/real-sudoers`,
  a sudoers file whose regular expressions allow exactly those commands
  (sudo 1.9.10 or later). Setup clears what a killed run left behind; the
  teardown runs on every exit the driver handles. `EVOCATION_SUDO` names
  another program in place of `sudo` (tests use a fake that logs).
- Cleanup: nodes and the client start under `setpriv --pdeathsig KILL`
  when that works, so the kernel kills them, paused or not, when the
  driver dies. SIGINT, SIGTERM and SIGHUP set a flag (a minimal handler
  through libc's `signal`, no new crate); the driver then stops as on an
  error: processes killed, network rules removed, run directory deleted
  (a guard, so a panic deletes it too) and its port lock file. Only
  SIGKILL leaves the directory, the lock file and the rules behind; the
  next run clears the rules and takes over the lock file. The driver logs spawns (with pids) and faults on
  stderr.
- Disk files store a value as a JSON string when it is UTF-8 (raft-kv's
  state is JSON) and as a byte array otherwise.
- Tests (`cli/tests/real.rs`): raft-kv correct with `random` for 8 s
  holds with answered operations and at least one fault; figure-8
  reports a linearizability verdict; killing the driver with SIGKILL, or
  sending it SIGINT, during a pause leaves no node process (and SIGINT
  removes the run directory); with partition and netem through a fake
  sudo the driver issues only commands that `ops/real-sudoers` allows
  (`ops/real-sudoers.test.mjs`) and tears them down. The real root faults
  run only with `EVOCATION_REAL_ROOT=1` and sudo allowed; otherwise that
  test prints why it skipped. `check.sh` runs `visudo -c` on the file
  when visudo exists.
- Publishing real-run records and showing them in the playground are a
  follow-up (`feat/m9-real-publish`).

**Refined for `feat/m9-real-memory`** (a 60 s raft-kv run with every fault
reported 304k events; the driver peaked at 1.6 GB and wrote a 212 MB
record; message and timer events were 90 % of them):
- Node events are not kept in memory. Each one is written as it arrives,
  one JSON line `{n, at_us, node, event}` (`n` counts from 0), to an
  events file: next to the record with `--out` (`record.json` gets
  `record.events.jsonl`, written there directly, so a tmpfs `/tmp` holds
  no copy), else `events.jsonl` in the run directory, deleted with it.
  The driver also takes every line already waiting before its nemesis
  checks, so lines do not pile up in the channel.
- In memory, and in the record, stay only what the verdict and the reader
  need: the client history (raft-kv), the faults, counts of events by
  type, the "notable" events (every type except `Sent`, `Delivered`,
  `Dropped`, `Duplicated`, the four timer events, `State` and `Fsync`: so
  `Start`, `Restart`, `Note` and the like), at most 5,000 of them (the
  first; `notable_omitted` counts the rest), and a tail of the last 100
  events of every type. lock-service's verdict already reads the
  resource's disk file.
- Record: app, variant, seed, nodes, ports, duration_ms, nemesis, faults,
  `events {total, by_type, file}`, `notable`, `notable_omitted`, `tail`,
  `client_ops` and verdict. `history` is gone.
- At the end of the run, every fault still on is ended and logged, with
  detail "end of run": a partition is healed (`heal`), netem removed
  (`netem-end`), a paused node resumed (`resume`), after the client has
  stopped and before the processes are killed. A node still down stays
  down; its `crash` has no `restart`.
- Target, measured on that run: driver peak RSS under 64 MB, record under
  5 MB.

## 24. Library use and testing (M10)
- `cli` becomes a library plus a thin binary: `pub fn main_with(apps:
  Vec<AppSpec>) -> ExitCode`.
- A new crate `evocation-test` (it writes files, so not in core):
  `check_seeds(app, variant, seeds)`. Regression seeds live in
  `evocation-regressions/<app>-<variant>.txt`. `EVOCATION_SEEDS=START..END`
  overrides the range.
- A facade crate `evocation` re-exports core, the test helper and the CLI
  library.

## 25. Viewer for any trace (M11)
- Header line: `{"format": 1, "app": ..., "variant": ..., "seed": ...}`; the
  hash covers entries only, so existing hashes are unchanged.
- Generic node table: one column per `describe()` key. Cluster view falls back
  to a plain circle when no `role` key exists.
- TUI: `evocation tui --trace FILE`.

## 26. Publishing and onboarding (M12)
- Crates: `evocation`, `evocation-core`, `evocation-test`, `evocation-cli`,
  `evocation-real`. Version 0.x; breaking changes listed in CHANGELOG.md.
- Template repository for `cargo generate`. Tutorial in the repository and on
  the site.

## 27. Fault points and coverage (M13)
- Scenario field `buggify: {"on": bool, "p_ppm": u32}`: a probability in
  integer parts per million, as the determinism rules require. Absent means
  off, so existing scenarios and hashes are unchanged. Draws come from a new rng
  domain. A true draw is traced as `Buggify {node, name}`.
- `sometimes` names are collected in the run report; `hunt` prints the names
  never seen.

## 28-32. Checkers, smarter search, CI, async handlers, process nodes, fault model, trust (M14-M20)
Designed when their milestone starts. Constraints already fixed: new events
and scenario fields are opt-in so old hashes stay the same; search is
seeded; the async executor and the process adapter step in the simulator's
event order; process nodes run only natively.

## 33. MCP server (M21)
`evocation mcp` in `cli/src/mcp.rs`. It calls the same functions as the other
subcommands, so results match the CLI.
- **Transport**: stdio, newline-delimited JSON-RPC 2.0, handled by hand with
  `serde_json` (no MCP SDK, no async runtime). One request at a time, answered
  in order. Logs go to stderr only. EOF on stdin ends the process with exit 0.
- **Lifecycle**: `initialize` (answers with `serverInfo` `evocation` and the
  crate version, and `capabilities: {"tools": {}}`), the `initialized`
  notification, `ping`, `tools/list`, `tools/call`. Protocol versions
  `2025-06-18`, `2025-03-26` and `2024-11-05`: echo the client's version if it
  is one of them, otherwise answer `2025-06-18`. Unknown methods get JSON-RPC
  error -32601, unparsable lines -32700, bad params -32602. Notifications
  (no `id`) are never answered. `initialize` also returns `instructions`, a
  short hint on how to use the tools, and `tools/list` marks every tool with
  the annotations `readOnlyHint: true` and `openWorldHint: false`.
- **Results**: a tool's result is `content: [{"type": "text", "text": <JSON>}]`
  plus the same object as `structuredContent`. A tool that fails (unknown app,
  bad scenario, shrinking a passing scenario, limits exceeded) returns
  `isError: true` with the message, the same text the CLI prints. Every
  outcome also carries `text`, the exact line the CLI prints for it.
- **Common arguments**: `app` (required), `variant` (default: the first).
  Tools that take a scenario take exactly one source: `seed` (with optional
  `swarm`), `scenario` (a JSON object or string), or `file` (a path).
  `swarm` with `scenario` or `file` is an error, as in the CLI. `seed` is a
  JSON number or a decimal string (a string keeps seeds above 2^53 exact). An
  argument a tool does not take is refused with an error naming it (a typo is
  never ignored); a tool with no arguments says so ("list_apps takes no
  arguments"). In the returned `commands`, a scenario given inline appears as
  `--file scenario.json`.
- **Tools** (all read-only):
  - `list_apps`: name, description and variants of each app.
  - `run` (any source; `replay` is the same tool restricted to `scenario` or
    `file`): `outcome` (`completed`, `event_limit` or `violation` with
    `invariant`, `event_index`, `time_us`, `message`), `entries`,
    `trace_hash` (16 hex digits, as the CLI prints), and `commands`: the
    `evocation run`/`replay`, `shrink` (violations only) and `tui` lines.
  - `hunt`: `seeds` as `"START..END"`, at most 100,000 seeds per call (default
    `0..1000`), `swarm`, `jobs` (1 to 256). Returns `searched`, the lowest
    failing seed or null, its outcome, and `commands` as `hunt` prints them.
    `jobs` in the result is the thread count used: with no `jobs` argument it
    is one per CPU, so it depends on the machine (the seed found does not).
  - `shrink`: `seed` (with `swarm`), `scenario` or `file`. Returns the input
    and shrunk outcomes, `faults` and `ops` before and after, the old and new
    deadline, and the shrunk `scenario` as a JSON object, ready to pass back
    to `run` or `trace_window`.
  - `trace_window`: a scenario source, plus `around` (an entry index, or
    `"violation"`, the default; on a run without a violation it means the last
    entry) and `radius` (default 20, at most 100). Returns `total_entries`,
    `from`, `to`, the entries in the trace's JSON lines format with their
    index, and `states`: one `{node, status, state}` per node at `to`, with
    `status` `up`, `crashed` or `paused` and `state` its last `State` value
    (null while crashed, section 14).
- **Kiro**: `.kiro/settings/mcp.json` registers
  `cargo run --release -q -p evocation-cli -- mcp`, with every tool in
  `autoApprove` (none of them writes anything).
- **Tests** (`cli/tests/mcp.rs`, spawning the binary): initialize handshake;
  `tools/list` names all six tools with input schemas; `run` on lock-service
  buggy seed 11 gives the same hash and violation as `evocation run`; `hunt`
  on `0..200` gives the same lowest seed as `evocation hunt`; `shrink` output
  passed to `run` still violates the same invariant; `trace_window` around the
  violation ends at the violation entry and respects `radius`; bad JSON,
  unknown method, unknown tool, unknown app and an oversized seed range each
  give the right error, and the server keeps answering afterwards; the same
  call twice gives identical results.
