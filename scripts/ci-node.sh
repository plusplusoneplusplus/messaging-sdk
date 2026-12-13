#!/usr/bin/env bash
# The Node half of the CI gate: build the messaging-node addon, check that the
# committed TypeScript bindings match it, then typecheck and test the wrapper.
# Run it from the repo root.
set -euo pipefail

if [ "${RUNNER_OS:-}" = Windows ] && [ -x /c/Strawberry/perl/bin/perl.exe ]; then
    export PATH="/c/Strawberry/perl/bin:$PATH"
fi

cd node
npm ci --no-audit --no-fund
MESSAGING_NODE_PROFILE=debug npm run build:native
git diff --exit-code -- src/native-bindings.ts || {
    echo "::error::src/native-bindings.ts is out of date. Run npm run build:native in node/ and commit it."
    exit 1
}
npm run typecheck
npm test
