# Evocation: Design

## 1. Layout
```
core/              evocation-core: simulator, invariants, trace, shrink, checker
apps/lock-service/ depends on core only
apps/raft-kv/      depends on core only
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

## 10. Invariants, trace, replay
`check(&World)` runs after every event. World exposes true time, node states
(if up), disks and history. The trace is a list of entries serialized as JSON lines;
its hash backs the determinism and replay tests. A seed is valid for one build.

## 11. Shrinking
Delta debugging over faults, then client operations. A removal is kept only if the
same invariant still fails.

## 12. Linearizability
Wing & Gong search with memoization over a pluggable sequential `Model`. Pending
operations may take effect at any point after invocation, or never.

## 13. Apps
- **lock-service**: coordinator, resource and clients are variants of one `Node`
  type. A pause or clock skew makes a client act on an expired lease. The buggy
  resource accepts it; the fixed resource checks fencing tokens.
- **raft-kv**: persist term, vote and log, fsync before replying.
