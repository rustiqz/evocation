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
- [x] `Event::State` snapshots (cleared by a crash) and `describe()` for all
      three lock-service roles
- [x] Tests: state events only on change, re-emitted after a restart, state
      rebuilt from the trace matches `describe()` at the end of a run; seed 11
      is still the lowest failing seed, seed 453 still shrinks to one pause and
      seed 11 to three faults
- [x] wasm wrapper: `list_apps`, `hunt`, `run`, `shrink`; native tests (results
      match `AppSpec`, bad input is an error)
- [x] Static UI in a Web Worker: hunt, run, shrink (faults before and after),
      replay the shrunk scenario, timeline, state panel, messages, hash
      (verified in headless Firefox: hunt, stop, run, shrink, replay, stepping,
      errors, 320-1280 px)
- [x] `web/compare.mjs`: wasm and CLI agree on seeds 0..200 plus 453 (outcome,
      trace hash) and on the shrunk scenarios for seeds 11 and 453
- [x] `check.sh` builds the web crate for wasm32
- [x] GitHub Actions: check, wasm build and compare on PRs; deploy to Pages on
      push to `main`; Pages source set to "GitHub Actions"
- [x] Live URL works: https://rustiqz.github.io/evocation/

## M4: Raft KV (Dec 2) - branch `feat/m4-raft-kv`
Requirements R4.1, design section 17.
- [x] Election, replication, persistence
- [x] KV `get/put/cas`, client workload, `describe()`
- [x] Four safety invariants; `app()` added to CLI and web
- [x] Hunt seeds 0..10000 clean (fix bugs until it is)
- [x] Liveness: after the faults end plus 4 s, one leader and identical,
      fully applied logs (200 seeds)
- [x] More deliberate bugs, each with a test: `forget_vote_on_restart`,
      `commit_unvouched`, `accept_stale_appended` (path reached, not caught
      by an invariant yet), `keep_vote_on_new_term`
- [x] Batches of 4 entries; `Cas` expects a recent value of its key

## Checker (Dec 3) - branch `feat/linearizability`
Requirements R4.2, design section 18.
- [x] `lin.rs` + KV model (per key; `NotLeader` left out; step budget gives
      `Unknown`, reported as `linearizability-unknown`, never a pass)
- [x] Tests: accepts sequential and valid concurrent histories; rejects
      hand-built bad ones (stale read, lost write, wrong `Cas`, real-time
      order); handles pending operations both ways; a hostile history hits
      the budget
- [x] Raft passes with the checker on (seeds 0..2000 in the tests, hunt
      0..10000 clean); `apply_uncommitted` fails it (first on seed 10);
      traces and hashes unchanged (`compare.mjs` agrees)

## Stale reads (Dec 3) - branch `feat/m5-stale-reads`
Requirements R4.2, design sections 17 and 18.
- [x] Prune pending operations that cannot change the verdict; same verdict
      on 100,000 random histories; max work on seeds 0..2000 falls from
      39,533 to 135
- [x] Bug flag `stale_reads`, shipped as variant `stale-reads` (`correct`
      stays the default); caught only by `linearizability` (first on seed
      53, which shrinks to 2 faults); correct servers still pass seeds
      0..2000; `correct` traces and hashes unchanged

## Amnesia (branch feat/amnesia)
Requirements R1.6 and R4.1, design sections 7, 8, 16 and 17.
- [x] `Fault::Amnesia{node, down_for}`: crash, wipe the whole disk
      (`Disk::wipe`), restart after `down_for`; ignored if the node is down;
      `Event::DiskWiped` after the crash's own events; never generated by
      `with_random_faults`; shown as "nN DISK WIPED" in the playground
- [x] Core tests: Amnesia erases durable data; Amnesia on a down node is
      ignored; a generated scenario never contains Amnesia
- [x] Raft KV variant `amnesia`: correct servers, normal scenario plus 6
      Amnesia faults from their own streams (key `(i, 3)`)
- [x] Tests: 14 of seeds 0..500 fail (13 `leader-completeness`, seed 394
      `state-machine-safety`), first seed 17; seed 17 shrinks to 7 faults
      (4 Amnesia) and still fails `leader-completeness`
- [x] `compare.mjs` runs `amnesia` and shrinks seed 17; CLI outcomes and
      trace hashes of every existing variant unchanged on seeds 0..200 plus 453

## Lying fsync (branch feat/lying-fsync)
Requirements R1.6 and R4.1, design sections 7, 8 and 17.
- [x] `Fault::LyingDisk{node, duration}`: `fsync` returns but saves nothing
      for that long; a crash loses the writes (or keeps a torn prefix); the
      next honest `fsync` saves them; ignored if the node is down; never
      generated by `with_random_faults`
- [x] Trace events `LyingDiskStart`, `FsyncLied{unsaved}`, `LyingDiskEnd`,
      shown in the playground
- [x] Core tests: a lying fsync saves nothing and a crash loses the writes;
      an honest fsync after the window saves them; LyingDisk on a down node
      is ignored; generated scenarios never contain it
- [x] Raft KV variant `lying-fsync`: correct servers, normal scenario plus 8
      windows, each with a crash of its node inside it (key `(i, 4)`)
- [x] Tests: 7 of seeds 0..500 fail, all `leader-completeness`, first seed
      0; seed 0 shrinks to 12 faults (one LyingDisk), still fails
      `leader-completeness` and passes without the LyingDisk
- [x] `compare.mjs` runs `lying-fsync` and shrinks seed 0; CLI outcomes and
      trace hashes of every existing variant unchanged on seeds 0..200 plus 453
- [x] R1.6 lists the lying disk

## Rare scenarios (branch feat/rare-scenarios)
Requirements R4.1 and R4.2, design section 17.
- [x] Bug flag `commit_old_terms_by_count` (advance_commit drops the
      current-term check), shipped as variant `figure-8`
- [x] `scenarios/figure-8.json`: the paper's Figure 8 by hand; `figure-8`
      fails `leader-completeness`, `correct` passes; hunt over seeds 0..10000
      finds nothing
- [x] `scenarios/stale-appended.json` (`accept_stale_appended`,
      `leader-completeness`) and `scenarios/commit-unvouched.json`
      (`commit_unvouched`, `state-machine-safety`); both pass on `correct`
- [x] Tests: each file loads, fails with its bug on the expected invariant
      and passes on `correct`; step-by-step `comment` field in each file
      and a README
- [x] `compare.mjs` runs `figure-8`; CLI outcomes and trace hashes of every
      existing variant unchanged on seeds 0..200 plus 453

## Swarm (branch feat/swarm)
Requirements R6.1 and R1.6, design sections 8 and 15.
- [x] `Scenario::with_swarm_faults` and `Swarm::of`: a non-empty subset of
      the six random kinds and a count from {6, 12, 24, 48}, from the new
      domain `Domain::Swarm`; `with_random_faults` unchanged
- [x] `AppSpec.generate_swarm` in both apps; faults a variant adds on purpose
      stay
- [x] CLI `--swarm` on `run`, `hunt` and `shrink` (`--seed` only); hunt's
      `replay:` and `shrink:` hints keep `--swarm`; help text
- [x] Tests: a swarm scenario is deterministic and uses only its kinds;
      variant faults and ops are kept; `hunt --swarm` failure reproduces
      with `run --swarm` and `shrink --swarm` keeps the invariant;
      `--swarm --file` exits 2
- [x] Table over seeds 0..3000, normal against swarm (in the PR); outputs
      without `--swarm` unchanged on seeds 0..200 plus 453

## Rollback (branch feat/rollback)
Requirements R1.6 and R4.1, design sections 7, 8 and 17.
- [x] `Fault::DiskSnapshot{node}` (copies the durable state only) and
      `Fault::Rollback{node, down_for}` (crash, restore the snapshot,
      restart; ignored without a snapshot or if the node is down); trace
      events `DiskSnapshot` and `DiskRolledBack`, shown in the playground;
      never generated by `with_random_faults` or `with_swarm_faults`
- [x] Interaction with `Amnesia`, `LyingDisk` and torn writes in section 7
- [x] Core tests: a rollback restores the snapshot exactly; a rollback
      without a snapshot (or on a down node) is ignored; a snapshot ignores
      pending writes, also in a lying window; neither generator produces
      these faults
- [x] Raft KV variant `rollback`: correct servers, normal scenario plus 12
      snapshot-and-rollback pairs 1 to 5 s apart (key `(i, 5)`), also in
      `generate_swarm`
- [x] Tests: 27 of seeds 0..500 fail (24 `leader-completeness`, 1
      `election-safety`, 2 `state-machine-safety`), first seed 19; seed 19
      shrinks to 9 faults, keeps a rollback, still fails
      `leader-completeness` and passes without the rollbacks
- [x] `compare.mjs` runs `rollback` and shrinks seed 19; outputs of every
      existing variant unchanged on seeds 0..200 plus 453, with and without
      `--swarm`
- [x] R1.6 lists snapshot and rollback

## Web scenarios (branch feat/web-scenarios)
Requirement R6.2 (web playground), design sections 16 and 17.
- [x] Gallery files: `figure-8.json` (comment rewritten, steps start with
      their times) plus the shrunk scenarios of lock-service buggy 453 and
      raft-kv stale-reads 53, amnesia 17, lying-fsync 0 and rollback 19, each
      with a story checked against its own trace
- [x] Manifest in `web/src/lib.rs` (`include_str!`), export `list_scenarios`
- [x] Scenarios picker and story panel (click a step to jump; CLI replay
      line); works at 360 px (checked in headless Chromium)
- [x] Tests: each file fails its variant on the stated invariant and time,
      steps are timed and in order, correct servers pass (or pass without the
      environment faults); compare.mjs replays the gallery in wasm and CLI
- [x] Steering: stories checked against exactly the run they describe
- [x] Outputs of every variant unchanged on seeds 0..200 plus 453, with and
      without `--swarm`

## SlowNode (branch feat/slow-node)
Requirements R1.6, R3 and R6.2, design sections 6, 8, 12 and 16.
- [x] `Fault::SlowNode{node, duration, factor}`: delays already drawn are
      multiplied (no extra draws) for messages to or from the node; largest
      factor of overlapping windows applies; `SlowStart` and `SlowEnd` events,
      shown in the playground; never generated by either generator
- [x] Core tests: both directions slowed only in the window; overlapping
      windows; missing node and factor 0 ignored; generators never produce it
- [x] Lock service: slow-only scenarios (stream `(i, 1)`): 151 of 500 buggy
      seeds fail `no-stale-write`, first 3; fenced passes all; seed 3 shrunk
      to 2 slow windows, in the gallery as `slow-node.json` with a story
      checked against its trace, passes on fenced
- [x] Raft KV: correct servers plus 4 slow windows pass seeds 0..500; answer
      times reported with and without
- [x] Gallery test and compare.mjs cover `slow-node.json`; empty favicon in
      `index.html`
- [x] R1.6 lists the slow node; outputs of every variant unchanged on seeds
      0..200 plus 453, with and without `--swarm`

## Lease reads (branch feat/lease-reads)
Requirements R4.1 and R4.2, design sections 16 and 17.
- [x] Flag `lease_reads`, shipped as variant `lease-reads`: heartbeat rounds
      timed on the leader's clock, lease until start + 150 ms / 1.01 after a
      majority answers, Gets from the applied map while it holds and an entry
      of the leader's term is committed
- [x] With `lease_reads` only: RequestVote ignored while leading, for 150 ms
      after hearing from the leader, and for 150 ms after a restart
      (dissertation 4.2.3); safety argument in section 17
- [x] Tests: without ClockSkew, seeds 0..500 pass (no Unknown); normal
      scenarios 0 of 500 fail (pinned); hand-built `lease-reads.json` fails on
      linearizability, passes on correct and without its ClockSkew
- [x] Speed-up measured: 2,473 Gets from the lease against 194 through the
      log; mean Get answer 41.8 ms against 63.0 ms on correct
- [x] Gallery and `compare.mjs` include `lease-reads.json` and the variant;
      existing outputs unchanged on seeds 0..200 plus 453, with and without
      `--swarm`

## Terminal viewer (branch feat/m6-tui)
Requirement R6.5, design sections 15 and 20.
- [x] Spec: R6.5 added, the TUI moved out of "Out of scope", design section 20
- [x] `evocation tui` (seed or file, `--swarm` with a seed): one run through
      `AppSpec.run`, then stepping over the trace; ratatui and crossterm in
      `cli/` only
- [x] Layout: header with a red/green banner, timeline with the cursor, node
      table rebuilt from the trace, key help line
- [x] Keys: up/down j/k, PgUp/PgDn, Home/End, v, t (time in ms), q
- [x] Terminal restored on quit and on panic; exits 2 without a terminal
- [x] Tests with `TestBackend`: banner for lock-service buggy seed 11, v to
      the violation, t to a time, "passed" for raft-kv correct seed 1
- [x] README section "Terminal viewer"

## M7: Playground v2 (Dec 1-2)
Requirements R7.x, design section 21. Four branches.
- [x] `feat/m7-cluster-view`: cluster view, playback, timeline markers (R7.1, R7.2)
- [x] `feat/m7-linked`: linked panes, guided tour, shareable links (R7.3, R7.5, R7.6)
- [x] `feat/m7-fault-editing`: fault editing in the playground (R7.8); swarm (R7.9)
      comes with `feat/m8-panel`
- [x] `feat/m7-side-by-side`: side by side (R7.4)
- [x] `feat/m7-polish`: polish (R7.7)
- [x] `feat/m7-workbench`: responsive workbench layout (#35)
- [x] `feat/brand`: logo, favicon and README lockup (#36)

## M8: Hunt farm (Dec 1-2)
Requirements R8.x, design section 22. Droplet `evocation-sfo2-01` ($4), data
repository `rustiqz/evocation-data` (public). Two branches.
- [x] `feat/m8-farm`: `hunt --all --json`; CI publishes the binary to
      `farm-latest`; `ops/install.sh`, `ops/farm.sh`, systemd unit and timer;
      local farm smoke test in `check.sh` (R8.1, R8.2, R8.4)
- [x] Deploy (user): install on the droplet, add the deploy key to the data
      repository, start the timer; first `farm.json` published
- [x] `feat/m8-panel`: swarm in the playground's `hunt` and `run` (R7.9);
      farm panel with age, totals, recent finds, click to replay; bundled
      `farm-snapshot.json` (R8.3)

## M21: MCP server (Dec 1-2) - branch `feat/m21-mcp`
Requirements R21.x, design section 33. Built before M9; dropped ahead of M9 if time runs short.
- [x] `evocation mcp`: stdio JSON-RPC, lifecycle, the six tools (R21.1-R21.4)
- [x] `cli/tests/mcp.rs` as listed in design section 33
- [x] `.kiro/settings/mcp.json`; README section "MCP server" (R21.5)
- [x] KIRO.md: a real session where Kiro hunts, shrinks and explains a bug
      through the server (written after use, not before)

## M9: Real runtime (Dec 2-3)
Requirements R9.x, design section 23.
- [x] `feat/m9-real-lock`: core `host` module, `real/` crate, transport, disk,
      nemesis (pause and crash/restart; no root), run records; lock-service
      buggy shows a real stale write, fenced does not (R9.1-R9.6); simulator
      outputs, `hunt --all --json` and compare.mjs unchanged
- [x] `feat/m9-real-raft`: raft-kv on the real cluster with a client process
      and the linearizability verdict; nemesis partitions (iptables) and
      delay/loss (tc netem) through `sudo -n`, `ops/real-sudoers`; nodes
      die with the driver (`setpriv --pdeathsig`), run directory removed
      on every handled exit (R9.3-R9.6); simulator outputs unchanged
- [x] `feat/m9-real-memory`: node events streamed to a file, a compact
      record, faults still on ended and logged at the end of a run
- [ ] `feat/m9-real-publish` (follow-up): publish real-run records like farm
      results and show them in the playground (R9.5)

## Submit (Dec 3) - branch `feat/release`
- [x] README: what, why, live URL, quickstart, architecture, determinism rules,
      known limitations; the two apps and their variants, the fault model,
      the gallery and the real incidents behind it
- [x] `KIRO.md`: how Kiro was used (spec, steering, property tests, what
      worked and what did not, how this was built)
- [x] `demo.sh`: hunt, shrink, replay, then the Figure 8 contrast
- [x] GitHub About: description, homepage, topics
- [x] Fresh-clone test: README quickstart and `demo.sh` from a new clone
- [x] Hunt farm on droplet (optional)
- [x] Video recorded and uploaded: https://youtu.be/3uiOH_eYcIQ
- [ ] Submission sent

## Dec 4
- [ ] Emergency buffer only

## Kiro artifacts
- [x] `.kiro/steering/determinism.md`, `.kiro/steering/workflow.md`
- [x] `.kiro/hooks/`: run `cargo test -p evocation-core` on save of core files;
      also a determinism guard, a spec consistency check, a story checker for
      scenario files, and a pre-PR check that blocks `gh pr create` on failure

## Roadmap (after the hackathon)
Not part of the submission. Order of priority.
- [ ] M10 Library use and testing: CLI as a library, `evocation-test`,
      regression seeds (R10.x, section 24)
- [ ] M11 Viewer for any trace: trace header, file loading in web and TUI
      (R11.x, section 25)
- [ ] M12 Publishing and onboarding: crates.io, template, tutorial, limits
      page (R12.x, section 26)
- [ ] M13 Fault points and coverage: `buggify`, `sometimes` (R13.x, section 27)
- [ ] M18 Nodes in any language: process adapter, TypeScript and Python
      examples (R18.x)
- [ ] M14 Checkers: more models, liveness (R14.x)
- [ ] M15 Smarter search (R15.x)
- [ ] M16 CI: GitHub Action, generalised farm (R16.x)
- [ ] M17 Async handlers (R17.x)
- [ ] M19 Fault model: partial partitions, disk latency and errors, clock
      drift (R19.x)
- [ ] M20 Trust: guarantees, golden hashes, fuzzing (R20.x)

### Follow-ups found during the build (Dec 3 reviews)
Smaller than a milestone. Each is a known gap, not a bug that breaks a release.
- [ ] MCP (M21), from the real Kiro session in KIRO.md:
      a filter for `trace_window` (by event kind, node or text), so finding
      a fault takes one call, not guesses at indexes; a way to save a shrunk
      scenario to a file, so later calls can pass `file` instead of the
      whole JSON; and after a shrink, a report of which faults the violation
      needs (dropping any one of them makes the run pass)
- [ ] Real runtime (M9): publish run records to the data repository and
      show them in a playground panel, as the farm does (R9.5)
- [ ] Real runtime: an `isolate-leader` nemesis (cut the current leader off past an election), so stale-reads shows a real stale read
- [ ] Hunt farm (M8): the state check accepts a finds file holding two JSON
      values (the variant then appears twice in farm.json) and a cursor of
      20 or more digits (bash arithmetic overflows); both need a hand edit
      to happen. farm.json's `build` names the first commit that built the
      binary, since an unchanged binary is not reinstalled.
- [ ] Playground (M7): a shareable link whose run fails applies its `t` to
      the run already on show; if the browser kills the worker without an
      event, the job waits until Stop.
