---
inclusion: always
---
# Determinism rules

Evocation promises: same scenario + same build = byte-identical trace.
Every change to `core/` or `apps/` must keep that promise.

- No wall clock (`Instant`, `SystemTime`). Use `ctx.now()`.
- No ambient randomness. Use `ctx.rand_range()` or a keyed RNG from `core::rng`.
- No threads, async or real I/O in a simulation.
- No `HashMap` / `HashSet`. Use `BTreeMap` / `BTreeSet` / `Vec`.
- No global or `static mut` state.
- No floating point in simulation decisions; probabilities are integer ppm.
- Apps depend only on `evocation-core`, `serde` and `serde_json`.
- `core` and apps must build for `wasm32-unknown-unknown`.

Run `./check.sh` before calling a task done.

Style: lean, readable code with clear comments. This is a teaching-quality skeleton.
