# Lock service scenarios

- `stale-write.json`: the shrunk scenario of seed 453 (one pause). A locker
  paused past its lease writes with an old fencing token after newer holders.
  It fails `buggy` (`no-stale-write`) and passes `fenced`:
  `evocation replay --app lock-service --variant buggy --file apps/lock-service/scenarios/stale-write.json`

- `slow-node.json`: no fault but slowness. The shrunk scenario of seed 3 of
  the slow-nodes-only test (`slow_scenario` in `src/tests.rs`): two SlowNode
  windows. A slowed write leaves before its lease ends and arrives after a
  newer holder wrote. It fails `buggy` (`no-stale-write`) and passes `fenced`:
  `evocation replay --app lock-service --variant buggy --file apps/lock-service/scenarios/slow-node.json`.
  A test checks that it equals the current shrink of that scenario.

Each file's `comment` field is its title, its expected outcome, and its story
step by step, each step starting with its time (floored to the millisecond).
The simulator ignores that field. The story is checked against the trace of
exactly this file, event by event. The web playground's Scenarios picker
includes it (manifest in `web/src/lib.rs`).
