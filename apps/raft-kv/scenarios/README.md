# Hand-built Raft KV scenarios

Some bugs need an order of events so precise that random seeds never find it.
These files write such schedules down. A written schedule replays exactly. Each
file's `comment` field explains its steps. The simulator ignores that field.
Every message takes exactly 10 ms in these files, so the times in the comments
can be checked against the trace.

- `figure-8.json`: Figure 8 of the Raft paper. It fails variant `figure-8`
  (`leader-completeness`) and passes `correct`:
  `evocation replay --app raft-kv --variant figure-8 --file apps/raft-kv/scenarios/figure-8.json`
- `stale-appended.json`: fails with the test-only bug flag
  `accept_stale_appended` (`leader-completeness`) and passes `correct`.
- `commit-unvouched.json`: fails with the test-only bug flag `commit_unvouched`
  (`state-machine-safety`) and passes `correct`.

The tests in `src/tests.rs` check all three. A schedule is valid for one build:
a change to timing or message handling can shift it.
