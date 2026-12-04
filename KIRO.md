# How Kiro was used

Evocation was built spec-first. Kiro implemented the milestones from the spec in `.kiro/specs/evocation/`, one branch and one pull request each, under two steering files. Claude (Anthropic's model, used as a separate reviewer) reviewed every PR and wrote the prompts.

## Spec-driven development

The spec lives in three files:

- [`requirements.md`](.kiro/specs/evocation/requirements.md): numbered requirements. R1 simulator, R2 invariants and replay, R3 lock service, R4 Raft KV and linearizability, R5 shrinking, R6 CLI, web and docs, R7 playground v2, R8 hunt farm, R9 real runtime, R21 MCP server; R10 to R20 are the roadmap after the hackathon.
- [`design.md`](.kiro/specs/evocation/design.md): 28 numbered sections (1 to 27, and 33 for the MCP server), from the event queue and random streams to each app, each fault, the web playground, the hunt farm and the real runtime. Each section records the decisions, the limits and the measured results.
- [`tasks.md`](.kiro/specs/evocation/tasks.md): one section per milestone or feature, each naming its branch, requirements and design sections, with checkboxes ticked only when done.

**One PR per milestone.** Each prompt named a milestone, its requirements and its design sections. Kiro created the branch from an up-to-date `main`, read those sections, implemented and tested, ran `./check.sh`, committed in small steps and opened the PR with `gh`. It merged only after the review passed, with a merge commit. Thirty-six PRs were merged this way:

| PR | Milestone or change |
|---|---|
| #1 | M2: invariants and replay |
| #2 | M3: lock service |
| #3 | M5: shrinker and CLI |
| #4 | M6: web playground, CI and Pages |
| #5 | M4: Raft KV with the four safety invariants |
| #6 | Linearizability checker |
| #7 | Pruning of pending operations; `stale-reads` variant |
| #8 | Amnesia fault; `amnesia` variant |
| #9 | LyingDisk fault; `lying-fsync` variant |
| #10 | Hand-built rare scenarios (Figure 8 and two test-only flags) |
| #11 | Swarm mode |
| #12 | DiskSnapshot and Rollback faults; `rollback` variant |
| #13 | Web Scenarios gallery |
| #14 | SlowNode fault |
| #15 | Lease reads; `lease-reads` variant |
| #16 | Release docs: README, KIRO.md, `demo.sh`, GitHub About |
| #17 | Kiro hooks: core tests, determinism guard, spec consistency, story checker, pre-PR check |
| #18 | Terminal viewer (`evocation tui`) |
| #19 | Spec: roadmap (drafted by Claude, applied by Kiro) |
| #20 | M7: cluster view and playback |
| #21 | M21: MCP server |
| #22 | M8: hunt farm (`hunt --all --json`, droplet scripts, systemd timer, publishing) |
| #23 | M8: hardened systemd service for the farm |
| #24 | M8: swarm mode in the playground and the farm panel |
| #25 | M7: linked panes, guided tour and shareable links |
| #26 | M7: fault editing in the playground |
| #27 | KIRO.md: the MCP debugging session below |
| #28 | M9: lock-service on a real cluster (processes, TCP, fsynced disk files, pause and crash) |
| #29 | M9: raft-kv on a real cluster with a client process; partitions and netem through `sudo -n` |
| #30 | M7: side by side (one scenario on two variants, first difference marked) |
| #31 | M7: polish of the web playground and the terminal viewer |
| #32 | M9: real-cluster memory fix (events streamed to a file, compact record) |
| #33 | Release docs: KIRO.md to #32, Hunt farm, droplet results, Related work |
| #35 | Playground redesigned as a responsive workbench |
| #36 | Brand assets: logo, favicon, README lockup |
| #37 | Demo video link and doc fixes |

#34 (a Halloween theme for the playground) was closed without merging.

**When the spec or the prompt was wrong, Kiro said so before coding.** The workflow steering requires it to stop and ask, and to update the spec in the same branch once the change is agreed. Examples:

- **Stream key (PR #8).** The prompt asked for the Amnesia faults to use random stream key `(i, 2)`. Kiro found that key already used by the Cas look-back, so the faults would have shared a stream with client operations. It proposed `(i, 3)`. The full key list now sits in `generate_scenario` and design section 17.
- **Event order (PR #8).** The prompt put `DiskWiped` right after `Crash`, which would have placed it before the crash's own `CrashLost` event. Kiro proposed logging it after all of the crash's events. The order is recorded in design section 8.
- **Pass rule (PR #13).** The prompt required every gallery file to pass on the app's default variant. Kiro pointed out that this is impossible for `amnesia`, `lying-fsync` and `rollback`, because they run the correct servers. The agreed rule: those files fail `correct` the same way, and pass once their own environment faults are removed. It is written in design section 16, next to the gallery. The same PR corrected a requirement number (the web is R6.2, not R5).
- **An unreachable target (PR #15).** The prompt required random seeds to break lease reads. Kiro measured none failing in 10,000 seeds (and none in 3,000 swarm seeds), explained why rate skew alone cannot break the lease, and asked how to proceed. The answer was a hand-built schedule, like Figure 8, and the spec records both the numbers and the reason.
- **Stale spec text.** Design section 16 listed only two shrink seeds after more had been added. This was fixed on the next branch.

## Steering

- [`determinism.md`](.kiro/steering/determinism.md), always included. It holds the project's core promise (same scenario plus same build gives a byte-identical trace) and the rules that keep it: no wall clock, no ambient randomness, no threads or real I/O in a simulation, no `HashMap`, no global state, no floating point in decisions, and a build for `wasm32-unknown-unknown`. `clippy.toml` enforces part of it.
  - Every PR that added something checked it the same way: it compared CLI outcomes and trace hashes of every existing variant with `main` (seeds 0..200 plus 453, later also with `--swarm`; up to 3,636 runs). They had to be byte-identical.
- [`workflow.md`](.kiro/steering/workflow.md): one milestone at a time, branch and PR rules, merge commits, no attribution lines, never committing tool-specific files, and "done means" (`./check.sh` passes, new behaviour has tests, new dependencies only as the design names them).
- **A rule added after a mistake.** In PR #12, the description told the story of seed 195 from the trace of its *shrunk* run, under the full seed's name. The two runs fail differently: the shrunk run's two leaders are n0 and n4, the full run's are n1 and n4. The reviewer caught it by reading the full trace. Kiro corrected the story event by event, and `workflow.md` gained a section "Stories":
  > Every step-by-step story (PR descriptions, scenario comments, README, write-up) is checked against the trace of exactly the run it describes, event by event, with times, before it is written. Never tell a shrunk run's story under the original seed's name.

  Every gallery story since then was written that way, and the web gallery test checks each story's form: timed steps, in order, ending at the violation.

## Property-based testing

The core uses `proptest`. Each property runs on random inputs, and failures are shrunk to a minimal counterexample:

| Property | File | What it checks |
|---|---|---|
| `pops_in_time_then_push_order` | `core/src/queue.rs` | The event queue pops the earliest time first, and equal times in push order (the tie-break determinism relies on). |
| `crash_returns_to_last_fsync` | `core/src/disk.rs` | After a crash that keeps nothing, the disk equals its state at the last `fsync`, whatever mix of writes, appends and deletes came before. |
| `same_seed_same_trace` | `core/tests/determinism.rs` | Running the same random seed twice gives the same outcome and byte-identical JSON-lines traces. |
| `saved_scenario_replays_identically` | `core/tests/determinism.rs` | A scenario saved as JSON and loaded again replays with the same trace hash. |
| `hash_matches_its_original_definition` | `core/tests/determinism.rs` | The streamed trace hash equals the FNV-1a hash of the full JSON-lines text. |
| `trace_survives_json_lines` | `core/tests/invariants.rs` | Writing a trace as JSON lines and reading it back loses nothing, including a final `Violation` entry. |
| `shrinking_keeps_the_failure_never_grows_and_is_deterministic` | `core/tests/shrink.rs` | A shrunk scenario still fails the same invariant, only deletes faults and operations (never adds or changes them), never raises the deadline, and comes out the same when shrunk again. |

Besides these, there are seeded random checks that are not proptest:
- The linearizability pruning test compares verdicts before and after pruning on 100,000 random histories.
- Every app test that runs hundreds of generated seeds works the same way: the seed is the random input, and a failure prints the seed that reproduces it.

## Hooks

Five hooks live in [`.kiro/hooks/`](.kiro/hooks/). Four are agent hooks on `PostFileSave`. The fifth is a `PreToolUse` command hook. The results below come from the session that committed them, with throwaway edits made on purpose to set each hook off.

- **Core tests on save** (`core-tests-on-save.json`). Saving any Rust file under `core/src` makes Kiro run `cargo test -p evocation-core` and report failing tests, or say they pass. The core is what every app and front end relies on, so a break there should show up at once, not at the end of a milestone. Saving a throwaway `core/src/hook_probe.rs` fired it, and the core tests passed: the file was not in the module tree.
- **Determinism guard** (`determinism-guard.json`). Saving a Rust file under `core/` or `apps/` makes Kiro review the change against `.kiro/steering/determinism.md`. It looks for a wall clock, ambient randomness, threads or real I/O, `HashMap`/`HashSet`, global state and floating point in decisions. `clippy.toml` catches some of these only when `./check.sh` runs; the hook also catches the ones clippy cannot see, as soon as the file is saved. On the same throwaway file, it reported the `HashMap` import and both uses (lines 2, 4 and 5).
- **Spec consistency** (`spec-consistency.json`). Saving a file in `.kiro/specs/evocation/` makes Kiro check the three spec files against each other and the code:
  - every requirement id cited in `tasks.md` and `design.md` exists in `requirements.md`;
  - every ticked task's design section exists;
  - every variant named in the spec exists in the code.

  The spec is the source of truth for every prompt, and it had drifted once already (design section 16's shrink-seed list). A temporary task line citing `R99` was the only mismatch reported, and removing it made the check clean.
- **Story checker** (`story-checker.json`). Saving a scenario file under `apps/*/scenarios/` makes Kiro check its story against the run it describes. It exists because of the seed 195 mistake (PR #12): a story was told from the trace of the shrunk run under the full seed's name.
  - **Gallery files:** Kiro replays the file with the app and variant from the gallery manifest and checks every timed step, and the expected outcome on line 2, against the trace. Saving `figure-8.json` unchanged replayed it: every step matched its trace events, the violation came at 1.149 s, and `correct` passed.
  - **Test-only files:** `stale-appended.json` and `commit-unvouched.json` cannot be replayed from the CLI, because their bug flags are not variants. Kiro runs the Rust tests that load them instead, and says the story was not trace-checked. For `stale-appended.json` the test passed (`leader-completeness` with the flag, `correct` passes). Its story and the 2.115 s on line 2 were not trace-checked.
- **Pre-PR check** (`pre-pr-check.json`, `pre-pr-check.sh`). A `PreToolUse` command hook on shell commands, because Kiro hooks have no manual trigger. It does nothing unless the command contains `gh pr create`. Then it runs three checks, and if any fails it exits with code 2, which blocks the command and shows the reason to Kiro:
  - `./check.sh` passes;
  - no commit on `main..HEAD`, nor the PR title or body, contains an attribution line;
  - `web/compare.mjs` lists every variant `evocation list` reports.

  On a throwaway branch with one empty commit carrying an attribution line, `gh pr create --fill --dry-run` was blocked with:
  ```
  Pre-PR check failed; `gh pr create` was blocked:
  - '…' or '…' found in a commit on main..HEAD or in the PR title/body
  ```
  (The two strings are elided here so that this file's own PR passes the check.) Run by hand with a variant removed from `compare.mjs`, the script also printed `- web/compare.mjs does not list raft-kv variant 'lease-reads'` and exited 2.

  The first attempt did not fire. The matcher was the regex `execute_bash|shell|bash`, and `timeout` sat inside `action`, where the hook schema does not put it. With the matcher set to the `shell` tag and `timeout` moved to the hook, it fired.

## What worked and what did not

**Worked**
- **The spec as the source of truth.** Every prompt pointed at requirement and design section numbers, so each change had a written place and a written reason. When numbers changed (detection counts, pinned seeds, measured speed-ups), the spec was updated in the same PR.
- **Pushback before code.** The stream key, the event order, the pass rule and the lease-reads target above were all errors in the prompts. Kiro found each one by reading the existing code and spec, and asked instead of guessing.
- **Byte-identical guarantees as a habit.** Because of the determinism steering, every new fault and variant was built so that existing traces could not move. Examples: new random domains and stream keys, and optional message fields left out of the JSON. Each PR proved it by comparison with `main`.
- **Honest reports.** When a bug flag could not be caught (`accept_stale_appended` reached but never caught by generated seeds), Kiro reported it and weakened no test. The flag is now caught by a hand-built scenario.

**Did not work, or needed a reviewer**
- **The first planted lock-service bug failed for the wrong reason.** Some seeds failed with no faults at all, because a release could overtake its own write. A test passing on "a seed fails" was not proof that the intended bug was found. The reviewer found this by reading why each seed failed. The design (section 12) was changed to the textbook stale lock holder with a grace period.
- **"Nothing more can be removed" is not "smallest".** The first shrinker (ddmin) left 3.58 faults on average over 277 failing seeds. An exhaustive comparison by the reviewer showed that much smaller results existed. A subset search before ddmin brought it to 2.43.
- **Tests that pass while the code is wrong.** The reviewer broke the code on purpose ("sabotage"), and some breaks survived the tests. For example, a resource that never fsynced passed, because the invariant only read what was left on disk. Each case led to a test or to an accepted, documented gap.
- **The wrong story** (PR #12, above): fixed by the new steering rule.
- **Time lost on a headless-browser crash** (M6): over an hour spent on a Chromium "Target crashed" that was most likely memory pressure from old build folders in `/tmp`, not a code problem.

## MCP: Kiro debugging through Evocation

**Setup.** `.kiro/settings/mcp.json` starts the server with `cargo run --release -q -p evocation-cli -- mcp`. The tools `list_apps`, `run`, `replay`, `hunt`, `shrink` and `trace_window` are in `autoApprove`. Kiro used only these tools for the investigation and read the source after it had an explanation.

**Calls, in order**
1. `list_apps`: `raft-kv` has the variants correct, stale-reads, amnesia, lying-fsync, figure-8, rollback, lease-reads.
2. `hunt` (`app` raft-kv, `variant` amnesia, `seeds` 0..1000): `failing_seed` 17, 8 jobs. Violation of `leader-completeness` at 5.063034 s, trace entry 2383.
3. `run` (seed 17): 2384 entries, `trace_hash` `a0da79f3b363a668`.
4. `shrink` (seed 17): faults 18 to 7, ops 100 to 6, deadline 10000000 to 5063034 µs. The violation moved to entry 2200, same time and message.
5. `replay` (the shrunk scenario passed as `scenario`): 2201 entries, hash `7f8058ee258f066e`. It differs from step 3 because it is a different run.
6. `trace_window`, `around` violation, `radius` 30: entries 2170 to 2200. Then `around` 1500 with `radius` 100 (too big, see below), then `around` 1900, 1960, 1982 and 1994 with small radii. These found the disk wipes at entries 1964 and 1997.

**What happened** (shrunk run only)
- Node 3 crashed at 2388200 µs for 780938 µs. While it was down, the others committed index 6 (term 2). After it came back its log had 5 entries, last term 1.
- Node 4 lost its disk at 3075720 µs, node 0 at 3840224 µs (entry 1964) and node 2 at 3915641 µs (entry 1997, `Crash` then `DiskWiped`).
- At 5.063 s node 0 was still down, node 1 had the full log (7 entries) and refused its vote. Nodes 2 and 4 were up with `log: 0`.
- Node 3 sent `RequestVote` for term 15 with `last_index` 5, `last_term` 1. Nodes 4 (entry 2188, 5054959 µs) and 2 (entry 2189, 5063034 µs) granted it. With its own vote that is 3 of 5. Node 3 became leader with no index 6, and the invariant failed in the same microsecond.

**Explanation.** Raft makes a committed entry safe by quorum overlap: any new leader needs votes from a majority, and one voter in that majority must hold the entry and refuse a candidate whose log is behind. Here nodes 0, 2 and 4 lost their disks, and at 5.063 s two of them were up with empty logs, so no voter that held index 6 was left to refuse. An empty log has last term 0, so `up_to_date` in `apps/raft-kv/src/node.rs` is true for any candidate and they voted yes. The servers are correct. The `amnesia` variant breaks the assumption that a node keeps what it acknowledged.

**G8.** `evocation run --app raft-kv --variant amnesia --seed 17` in the shell printed 2384 entries and hash `a0da79f3b363a668`, the same as the MCP `run`.

**What worked**
- The hunt, run and shrink results carry the exact CLI command to repeat them, and the hashes matched across MCP and CLI.
- The shrink cut 18 faults to 7 and 100 ops to 6, so the window was small enough to read.
- `trace_window` returns each node's state at the end of the window, which showed the empty logs without reading entries.

**What was awkward**
- `trace_window` has no filter. Finding the wipes took five calls at guessed indices. The first one (`around` 1500, `radius` 100) returned more than 30000 characters and was cut off, so I retried with small radii.
- Passing the shrunk scenario to `replay` and `trace_window` means pasting the whole JSON each time. The `file` argument would avoid that, but I found no tool that saves the shrunk scenario to a file.
- The shrunk run still has 7 faults, and the shrink does not say which of them cause the violation. I judged that from the trace.

## How this was built

- **The first core commits were not written by Kiro.** These were M0 and M1 on Nov 28 (the workspace and simulator core, commit `f4d1e32`). They were written with Claude Code, before the rule that all implementation goes through Kiro. Claude also edited the `.kiro/` spec and steering that day.
- **Every PR since was implemented by Kiro from the specs:** #1 to #37 (#34 was closed without merging).
- **Two pieces of spec text came from Claude.** The roadmap in #19 (requirements R7 to R20, design sections 21 to 32) was applied from a draft Claude wrote on Dec 1. The "Follow-ups found during the build" list in tasks.md, committed in #29, was Claude's patch. Kiro applied both, and corrected two mistakes in the #19 draft: the buggify probability became an integer in parts per million, as the determinism rules require (design section 27, R13.1), and guided-tour stops became the comment steps that start with a time, the format the gallery test enforces (design section 21).
- **Claude reviewed each PR and wrote the prompts.** It read the diff, ran `./check.sh`, wrote throwaway hostile tests and sabotage experiments on scratch copies, and checked the stories against the traces. It then handed back one prompt per round.
