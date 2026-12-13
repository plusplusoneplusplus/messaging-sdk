#!/usr/bin/env bash
# The CI gate for this workspace: formatting, clippy and tests for every
# crate, plus the teams crate's feature sets (default, none, cli only,
# graph only), both client adapters and the N-API bindings' Rust tests
# (node/). The bindings' Node tests run in scripts/ci-node.sh. Run it from the
# repo root.
set -euo pipefail

step() { echo "::endgroup::"; echo "::group::$*"; }
echo "::group::Check formatting"
cargo fmt --all -- --check

step "Lint"
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p teams --all-targets --all-features -- -D warnings
cargo clippy --locked -p teams --all-targets --no-default-features -- -D warnings
cargo clippy --locked -p messaging-connector --all-targets --features napi -- -D warnings
cargo clippy --locked -p whatsapp --all-targets --all-features -- -D warnings

step "Tests"
cargo test --locked --workspace
cargo test --locked -p teams --no-default-features
cargo test --locked -p teams --no-default-features --features cli
cargo test --locked -p teams --no-default-features --features graph
cargo test --locked -p teams --features client
cargo test --locked -p whatsapp --features client
# SQLCipher builds OpenSSL from source: Linux only, to keep CI time down.
if [ "$(uname -s)" = Linux ]; then
    cargo test --locked -p messaging-store --features sqlcipher --test sqlite
fi
echo "::endgroup::"
