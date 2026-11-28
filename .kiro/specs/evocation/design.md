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
Removing a fault only disturbs randomness where behaviour actually changes, which
keeps shrinking effective.

## 6. Network
- Unordered links. Per message: drop?, duplicate?, one delay per copy, uniform in
  `[delay_min, delay_max]`. Probabilities are integer ppm.
- Directed blocked links with a count (overlapping partitions), checked on arrival.
  A message is also dropped if the destination is down.
- Client traffic: same rules, no duplication. Self-sends: minimum delay, no faults.
- `SetNet` fault: temporary config; the base config returns afterwards.

## 7. Disk
`durable` map plus an ordered `pending` op list. `fsync` applies pending. A crash
discards pending, or applies a prefix in torn mode. `fsync` is synchronous.
**Known limitation:** the window of an in-flight asynchronous fsync is not modelled.
`write_json`/`read_json` are helpers; serialized types must not contain HashMap.

## 8. Faults
`Crash{node, down_for}`, `Pause{node, duration}`, `Partition{group, duration}`,
`ClockSkew{node, jump_us, rate_ppm}`, `SetNet{config, duration}`. Each fault carries
its own end, so removing one item removes the whole fault. Crashing a down node and
pausing a paused or down node do nothing.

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
    /// Run a scenario given as JSON (build nodes, add invariants, run).
    pub run: fn(variant: &str, scenario_json: &str) -> Result<RunReport, String>,
    /// Shrink a failing scenario; returns the smaller scenario as JSON (M5).
    pub shrink: fn(variant: &str, scenario_json: &str) -> Result<String, String>,
}
```
Each app exposes `pub fn app() -> AppSpec`. Unknown variants and bad JSON are
errors, never panics. `shrink` is added in M5.

## 12. Lock service (M3)
**Cluster:** node 0 is the coordinator, node 1 the resource, nodes 2.. are
lockers. All are variants of one `Node` enum. Lockers are nodes (not scenario
clients) so that pauses and clock skew apply to them; the scenario has no client ops.

**Flow:**
1. A locker's timer fires and it sends `Acquire`, remembering its local send time.
2. If the lock is free, the coordinator issues the next fencing token (strictly
   increasing), persists and fsyncs it with the holder, replies
   `Granted{token, ttl}` and arms an expiry timer. Otherwise it replies `Denied`.
3. The locker treats the lease as valid until `send time + ttl` on its own clock.
   After a random think time it checks the lease and sends `Write{token}` to the
   resource, then `Release{token}`.
4. The resource records each accepted token durably (fsync before replying).

**Details:**
- Each `Acquire` carries a per-locker request number `req`, echoed in `Granted`
  and `Denied`. A locker acts only on a reply that matches its current request,
  so a lease is never timed from the wrong send. The counter is kept on disk
  (fsynced before each send), so a restarted locker never reuses a number and
  cannot mistake an old reply for a new one.
- The resource appends every accepted token to its disk, in order, and fsyncs
  before replying. `no-stale-write` reads that list, so it sees every decrease,
  including across resource crashes with torn writes. A single "highest token"
  value would hide a decrease after a crash.
- The coordinator persists `{token, holder}` with an fsync before it announces a
  grant, and again on release and expiry. After a restart with a lease out, it
  waits one full TTL before granting again.
- `AppSpec.run` returns an error, never a panic, for any scenario it cannot run:
  fewer than 3 or more than 16 nodes, or `max_events` above 1,000,000. Requests
  to the (client-less) lock service are ignored, and faults naming missing nodes
  are ignored by the simulator.
- `generate` builds 5 nodes, enables torn writes, and adds 12 random faults over
  10 s (crashes, pauses, partitions, link cuts, clock skew, network storms). The
  lease TTL is 300 ms, so faults of 10 ms to 2 s can outlast a lease. Both
  variants use the same scenario for a given seed.
- Lockers retry after 5-50 ms and think 1-250 ms before writing, which keeps the
  lock contended and gives a delayed write a chance to land after a newer one.

**Variants:** `buggy` (default): the resource accepts every write. `fenced`: the
resource rejects a write whose token is lower than the highest it has accepted.
The coordinator and locker are identical in both.

**The planted bug:** the locker's lease check says nothing about when the write
*arrives*. A delayed message, a pause or a slow clock lets a stale holder write
after a newer holder has written.

**Invariant `no-stale-write`:** the tokens accepted by the resource never
decrease. Equal tokens are allowed (duplicates).

A coordinator restart must never reissue a token, and release or expiry must
only affect the matching token.

## 13. Shrinking (M5)
`core/src/shrink.rs`, generic over the scenario's request type, taking a function
that runs a scenario and returns the violated invariant's name, if any.
1. Confirm the input fails.
2. ddmin over faults, then over client ops: remove chunks, halving the chunk size;
   keep a removal only if the **same invariant** still fails. Repeat both passes
   until nothing changes.
3. Then lower `deadline` to the violation time.
Deterministic, and the result is never larger than the input.

## 14. State snapshots for viewers
After a handler runs, if `describe()` is not null and differs from the node's
last value, append `Event::State { node, state }`. Viewers rebuild any node's
state at any step from the trace alone.

## 15. CLI (M5/M6)
Dependencies: `clap` (derive), `rayon`. The only crate with files and threads.
```
evocation list
evocation run    --app A [--variant V] --seed N [--trace out.jsonl]
evocation hunt   --app A [--variant V] [--seeds 0..10000] [--jobs N]
evocation replay --app A [--variant V] --file scenario.json [--trace out.jsonl]
evocation shrink --app A [--variant V] (--seed N | --file f.json) [--out min.json]
```
`hunt` reports the **lowest** failing seed whatever the thread timing, and treats
`EventLimit` as a failure to report. `run` and `replay` print outcome and trace
hash. Exit code: 0 clean, 1 violation found, 2 usage or input error.

## 16. Web playground (M6)
- `web/` is a `cdylib` using `wasm-bindgen`, exposing `list_apps`, `hunt(app,
  variant, start, count)`, `run`, `shrink`; all values cross as JSON strings.
  Seeds cross as strings (JavaScript numbers cannot hold every u64).
- `web/static/`: plain HTML, CSS and JS modules, no framework. Hunt runs in small
  chunks (or a Web Worker) so the page stays responsive.
- UI: app and variant picker, Hunt, seed box, Shrink, event timeline with
  step/jump controls, per-node state panel, message list, violation highlighted,
  trace hash shown (to compare with the CLI).
- GitHub Actions builds the WASM and deploys to GitHub Pages on push to `main`.
- The playground never depends on a server.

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
- Invariants: election safety (at most one leader per term, remembered across the
  run), log matching, leader completeness, state-machine safety.
- The scenario has random client ops over a few keys.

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

## 19. Hunt farm (optional, R6.3)
A script run on the droplet that executes `evocation hunt` over large seed ranges
and writes a static summary. Nothing else depends on it.
