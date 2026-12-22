#!/usr/bin/env bash
# Proves the crates that carry Verus proofs. The Verus release is the one whose
# date matches the crate's vstd pin, so bump both together. Uses $VERUS when it
# names a verus binary, else downloads the release (needs gh and rustup).
set -euo pipefail
cd "$(dirname "$0")/.."
crates=(crates/messaging-rules)

if [ -z "${VERUS:-}" ]; then
    date=$(sed -nE 's/^vstd = "=0\.0\.0-([0-9]{4})-([0-9]{2})-([0-9]{2})-.*/\1.\2.\3/p' "${crates[0]}/Cargo.toml")
    tags=$(gh api 'repos/verus-lang/verus/releases?per_page=100' --jq '.[].tag_name')
    tag=$(grep -F ".$date." <<<"$tags" | head -1 || true)
    [ -n "$tag" ] || { echo "no Verus release for $date (the vstd pin)"; exit 1; }
    dir=$(mktemp -d)
    gh release download "$tag" -R verus-lang/verus -p '*x86-linux*.zip' -D "$dir"
    unzip -q "$dir"/*.zip -d "$dir"
    VERUS=$(find "$dir" -type f -name verus -perm -u+x | head -1)
    # Verus runs on one pinned toolchain and names it when it is missing.
    toolchain=$("$VERUS" --version 2>&1 | grep -oP 'rustup (toolchain )?install \K[0-9A-Za-z._-]+' | head -1 || true)
    [ -z "$toolchain" ] || rustup toolchain install "$toolchain" --profile minimal
    "$VERUS" --version
fi

for crate in "${crates[@]}"; do
    echo "$crate"
    "$VERUS" "$crate/src/lib.rs" --crate-type=lib --triggers-mode silent
done
