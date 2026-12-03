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
# The farm smoke test runs the release binary.
cargo build --release -p evocation-cli
# The JavaScript tests (Node built-ins only, no packages): the playground's
# model and the farm smoke test.
node --test web/ ops/
