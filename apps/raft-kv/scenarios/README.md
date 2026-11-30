# Raft KV scenarios

Some bugs need an order of events so precise that random seeds never find it.
These files write such schedules down. A written schedule replays exactly. Each
file's `comment` field is its title, its expected outcome, and its story step
by step, each step starting with its time (floored to the millisecond). The
simulator ignores that field. Every story is checked against the trace of
exactly that file, event by event.

**Hand-built.** Every message takes exactly 10 ms in these files, so their
timing is easy to follow.

- `figure-8.json`: Figure 8 of the Raft paper. It fails variant `figure-8`
  (`leader-completeness`) and passes `correct`:
  `evocation replay --app raft-kv --variant figure-8 --file apps/raft-kv/scenarios/figure-8.json`
- `stale-appended.json`: fails with the test-only bug flag
  `accept_stale_appended` (`leader-completeness`) and passes `correct`.
- `commit-unvouched.json`: fails with the test-only bug flag `commit_unvouched`
  (`state-machine-safety`) and passes `correct`.

The tests in `src/tests.rs` check all three. A schedule is valid for one build:
a change to timing or message handling can shift it.

**Shrunk.** The shrunk scenario of the seed each shipped failing variant pins
in `web/compare.mjs`, with its story added:
- `stale-reads.json` (seed 53): fails `stale-reads` (`linearizability`) and
  passes `correct`.
- `amnesia.json` (seed 17), `lying-fsync.json` (seed 0) and `rollback.json`
  (seed 19): each fails its variant (`leader-completeness`). These variants
  run the correct servers, so `correct` fails the same files. Each passes once
  its Amnesia, LyingDisk or Rollback faults are removed.

**Gallery.** `figure-8.json` and the four shrunk files are built into the web
playground's Scenarios picker (the manifest is in `web/src/lib.rs`), along
with `apps/lock-service/scenarios/stale-write.json`. The two test-only files
stay out. Replay any of them with
`evocation replay --app raft-kv --variant V --file apps/raft-kv/scenarios/F.json`.
