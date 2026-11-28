#!/usr/bin/env sh
# Everything that must pass before a task counts as done.
set -eu
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
# The core and apps must also run in the browser.
cargo build --target wasm32-unknown-unknown -p evocation-core -p lock-service -p raft-kv
