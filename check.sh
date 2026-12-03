#!/usr/bin/env sh
# Everything that must pass before a task counts as done.
set -eu
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
# The core, the apps and the web wrapper must also build for the browser.
cargo build --target wasm32-unknown-unknown -p evocation-core -p lock-service -p raft-kv -p evocation-web
# The hunt farm's scripts: syntax, and shellcheck where it is installed.
for script in ops/*.sh; do bash -n "$script"; done
if command -v shellcheck > /dev/null; then shellcheck ops/*.sh; fi
# The real cluster's sudoers entry must parse (design 23). No root needed.
if [ "${EVOCATION_REAL_ROOT:-}" != 1 ]; then
  echo "check.sh: real-cluster partition and netem faults skipped (they need sudo; set EVOCATION_REAL_ROOT=1, see ops/README.md)"
fi
if command -v visudo > /dev/null; then
  visudo -c -f ops/real-sudoers
else
  echo "check.sh: visudo not found; skipping the ops/real-sudoers syntax check"
fi
# The farm's systemd units: valid, and the service hardened (design 22). The
# service's ExecStart only exists once installed, so verify a copy that runs
# /bin/true instead.
if command -v systemd-analyze > /dev/null; then
  units=$(mktemp -d)
  sed 's|^ExecStart=.*|ExecStart=/bin/true|' ops/evocation-farm.service > "$units/evocation-farm.service"
  cp ops/evocation-farm.timer "$units/"
  systemd-analyze verify "$units/evocation-farm.service" "$units/evocation-farm.timer"
  rm -r "$units"
  # Exposure score from 0 (locked down) to 10; fail above 3. --threshold
  # counts in tenths (systemd's 0-100 scale), so 30. Captured first:
  # a pipe into tail would hide the exit code.
  if ! score=$(systemd-analyze security --offline=true --threshold=30 ops/evocation-farm.service); then
    echo "$score" | tail -n 30
    echo "check.sh: evocation-farm.service scores above 3; harden it again"
    exit 1
  fi
  echo "$score" | tail -n 1
else
  echo "check.sh: systemd-analyze not found; skipping the systemd unit checks"
fi
# The farm smoke test runs the release binary.
cargo build --release -p evocation-cli
# The JavaScript tests (Node built-ins only, no packages): the playground's
# model and the farm smoke test.
node --test web/ ops/
