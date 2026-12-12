#!/usr/bin/env bash
# The CI gate for this workspace: formatting, clippy and tests for both
# crates. Run it from the repo root.
set -euo pipefail

step() { echo "::endgroup::"; echo "::group::$*"; }
echo "::group::Check formatting"
cargo fmt --all -- --check

step "Lint"
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p messaging-connector --all-targets --features napi -- -D warnings

step "Tests"
cargo test --locked --workspace
echo "::endgroup::"
