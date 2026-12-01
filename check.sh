#!/usr/bin/env sh
# Everything that must pass before a task counts as done.
set -eu
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
# The core, the apps and the web wrapper must also build for the browser.
cargo build --target wasm32-unknown-unknown -p evocation-core -p lock-service -p raft-kv -p evocation-web
# The playground's JavaScript tests (Node built-ins only, no packages).
node --test web/
