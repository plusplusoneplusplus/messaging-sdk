#!/usr/bin/env bash
# The CI gate for this crate: formatting, clippy, and tests for each feature
# set (default, none, cli only, graph only). Run it from the repo root.
set -euo pipefail

step() { echo "::endgroup::"; echo "::group::$*"; }
echo "::group::Check formatting"
cargo fmt --all -- --check

step "Lint"
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo clippy --locked --all-targets --no-default-features -- -D warnings

step "Tests for each feature set"
cargo test --locked
cargo test --locked --no-default-features
cargo test --locked --no-default-features --features cli
cargo test --locked --no-default-features --features graph
echo "::endgroup::"
