---
inclusion: always
---
# Workflow rules

## Starting a task
- Work on one milestone from `.kiro/specs/evocation/tasks.md` at a time.
- Read its requirements and the matching design sections first.
- Change only what the milestone needs. Tick tasks only when they are done.
- If the spec is wrong or ambiguous, say so and ask before diverging from it.
  When a change is agreed, update the spec in the same branch.

## Git
- `git checkout main && git pull --ff-only`, then create the milestone's branch.
- Never commit directly to `main`. Commit in small logical steps.
- Push the branch and open a PR to `main` with `gh`, describing what changed and
  how it was tested.
- Do not merge until the user says the review passed. Then merge with a merge
  commit (not squash) and delete the branch.
- Review fixes go to the same branch.
- No `Co-Authored-By`, "Generated with" or other attribution lines in commits or PRs.
- Never commit `CLAUDE.md`, `AGENTS.md` or other tool-specific folders.
  `.kiro/` is committed.

## Stories
- Every step-by-step story (PR descriptions, scenario comments, README,
  write-up) is checked against the trace of exactly the run it describes, event
  by event, with times, before it is written. Never tell a shrunk run's story
  under the original seed's name.

## Done means
- `./check.sh` passes, and new behaviour has tests.
- New dependencies are only those named in the design.
- You can explain each new component in plain language in your summary: the user
  is new to deterministic simulation testing and distributed algorithms.
