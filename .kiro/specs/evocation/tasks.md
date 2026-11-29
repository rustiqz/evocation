# Evocation: Tasks

Deadline: **Dec 4, 2026, 2:00 PM PT**. One milestone = one branch = one PR.
Items slip from the bottom of the list.

## M0 + M1: simulator core (Nov 28) - done
- [x] Workspace, clippy bans, check script
- [x] time, ids, rng, queue, disk, net, node/ctx, scenario, sim, trace
- [x] Determinism test + property tests (queue, disk, network)

## M2: invariants and replay (Nov 29) - branch `feat/m2-invariants-replay`
Requirements R2.x, design section 10.
- [x] `invariant.rs`: `World`, `Invariant`
- [x] `add_invariant`, `Outcome::Violation`, `Event::Violation`
- [x] `Trace::from_json_lines`; event fields deserializable
- [x] Fix: `with_random_faults` must not generate `CutLink` with `from == to`
      (handle a 1-node cluster)
- [x] Test: a toy node loses an unsynced write after a crash; an invariant catches
      it; a seed in a bounded range fails and reproduces the same violation and a
      byte-identical trace, also from the scenario saved as JSON
- [x] Property test: trace to JSON lines and back

## M3: lock service (Nov 29-30) - branch `feat/m3-lock-service`
Requirements R3.1, design sections 11-12.
- [x] `core/src/app.rs`: `AppSpec`, `RunReport` (without `shrink`)
- [x] Coordinator, resource, locker; `buggy` and `fenced` variants
- [x] Invariant `no-stale-write`; `app()`
- [x] Test: `buggy` fails within seeds 0..1000; one failing seed is pinned as a
      regression test
- [x] Test: `fenced` passes seeds 0..1000
- [x] Test: the coordinator never reissues a token across crashes

## M5: shrink and CLI (Nov 30) - branch `feat/m5-shrink-cli`
Requirements R5.x, R6.1, design sections 11, 13 and 15.
- [x] `shrink.rs` (small-subset search, then ddmin); add `shrink` to `AppSpec`
- [x] Property tests: result still fails the same invariant, is never larger,
      and shrinking is deterministic; a removal that changes the failing
      invariant is rejected
- [x] `AppSpec.check`; `run` without a trace clone; `Trace::hash` streamed
      (same value as before)
- [x] CLI: list, run, hunt (parallel), replay, shrink; integration tests
- [x] Test: the pinned lock-service seed shrinks to exactly one fault, a pause; the
      lowest failing seed (11) shrinks to exactly three faults

## M6: web playground (Dec 1) - branch `feat/m6-web`
Requirements R6.2, design sections 14 and 16.
- [ ] `Event::State` snapshots and `describe()` for the lock service
- [ ] wasm wrapper and static UI
- [ ] GitHub Actions deploy to Pages; live URL works
- [ ] Verify browser and CLI trace hashes match for the same seed

## M4: Raft KV (Dec 2) - branch `feat/m4-raft-kv`
Requirements R4.1, design section 17.
- [ ] Election, replication, persistence
- [ ] KV `get/put/cas`, client workload, `describe()`
- [ ] Four safety invariants; `app()` added to CLI and web
- [ ] Hunt seeds 0..10000 clean (fix bugs until it is)

## Checker (Dec 3) - branch `feat/linearizability`
Requirements R4.2, design section 18.
- [ ] `lin.rs` + KV model
- [ ] Tests: accepts sequential and valid concurrent histories; rejects
      hand-built bad ones; handles pending operations
- [ ] Raft passes with the checker on

## Submit (Dec 3) - branch `feat/release`
- [ ] README: what, why, live URL, quickstart, architecture, determinism rules,
      known limitations
- [ ] `demo.sh`: hunt, shrink, replay
- [ ] Hunt farm on droplet (optional)
- [ ] Video recorded; submission sent

## Dec 4
- [ ] Emergency buffer only

## Kiro artifacts
- [x] `.kiro/steering/determinism.md`, `.kiro/steering/workflow.md`
- [ ] `.kiro/hooks/`: run `cargo test -p evocation-core` on save of core files
