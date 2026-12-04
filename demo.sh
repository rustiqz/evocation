#!/usr/bin/env sh
# Evocation in about a minute: hunt, shrink and replay a lock-service bug, then
# the Figure 8 contrast (random seeds never fail, a written schedule always does).
#
# Run from the repository root after `cargo build --release`.
set -eu

EVO=target/release/evocation
if [ ! -x "$EVO" ]; then
  echo "error: $EVO not found. Run 'cargo build --release' first." >&2
  exit 2
fi

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

# Show a step, then run it. Exit code 1 means "a failure was found", which is
# what most steps here expect; 2 is a real error and stops the demo.
step() {
  printf '\n== %s\n$ %s\n' "$1" "$2"
}
run() {
  "$@" || [ $? -eq 1 ]
}

echo "Evocation demo. Every run below is deterministic: same seed, same build,"
echo "same trace hash."

step "1. Hunt: check lock-service seeds 0..1000 (variant buggy, the default) and report the lowest failing seed" \
  "$EVO hunt --app lock-service --seeds 0..1000"
run "$EVO" hunt --app lock-service --seeds 0..1000
echo "-> Seed 11 breaks no-stale-write: the resource accepted an older fencing token after a newer one."

step "2. Shrink seed 453: delete faults until nothing more can go and the same invariant still fails" \
  "$EVO shrink --app lock-service --seed 453 --out min.json"
run "$EVO" shrink --app lock-service --seed 453 --out "$WORK/min.json" | grep -v '^scenario:'
echo "-> 12 faults become 1: a single pause of locker n2. It holds the lock with token 1,"
echo "   is paused past its lease, and writes after tokens 2 and 3 were accepted."

step "3. Replay the shrunk scenario twice and compare the two outputs (the first is shown below)" \
  "$EVO replay --app lock-service --file min.json"
run "$EVO" replay --app lock-service --file "$WORK/min.json" > "$WORK/a.txt"
run "$EVO" replay --app lock-service --file "$WORK/min.json" > "$WORK/b.txt"
cat "$WORK/a.txt"
if cmp -s "$WORK/a.txt" "$WORK/b.txt"; then
  echo "-> Both replays print the same outcome and trace hash: the failure reproduces exactly."
else
  echo "-> UNEXPECTED: the two replays differ." >&2
  exit 1
fi

step "4. The same scenario with fencing (variant fenced)" \
  "$EVO replay --app lock-service --variant fenced --file min.json"
run "$EVO" replay --app lock-service --variant fenced --file "$WORK/min.json"
echo "-> The fenced resource rejects the stale token, so the same schedule passes."

step "5. Figure 8 of the Raft paper: hunt 1000 random seeds of variant figure-8" \
  "$EVO hunt --app raft-kv --variant figure-8 --seeds 0..1000"
run "$EVO" hunt --app raft-kv --variant figure-8 --seeds 0..1000
echo "-> No random seed finds it (none in 0..10000 either): it needs a precise order of events."

step "6. Replay the hand-built Figure 8 schedule" \
  "$EVO replay --app raft-kv --variant figure-8 --file apps/raft-kv/scenarios/figure-8.json"
run "$EVO" replay --app raft-kv --variant figure-8 --file apps/raft-kv/scenarios/figure-8.json
echo "-> Written down, the schedule fails every time: a new leader lacks entries"
echo "   the buggy leader had committed by counting copies."

step "7. The same schedule on correct Raft" \
  "$EVO replay --app raft-kv --variant correct --file apps/raft-kv/scenarios/figure-8.json"
run "$EVO" replay --app raft-kv --variant correct --file apps/raft-kv/scenarios/figure-8.json
echo "-> Correct servers only commit entries of their own term by counting, so they pass."

echo
echo "Done. Step through any of these in the browser: https://rustiqz.github.io/evocation/"
