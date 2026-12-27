#!/usr/bin/env bash
# Builds the web app, tests the server, and packs static Linux release tarballs into dist/.
# Every build packs x86-64, which is what gets deployed. Version tags also pack ARM64.
set -euo pipefail

echo "--- :angular: Building the web app"
(cd web && npm ci --no-audit --no-fund && npx ng build)

echo "+++ :rust: Testing the server"
(cd server && cargo test --locked)

if [[ -n "${BUILDKITE_TAG:-}" ]]; then
    VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' server/Cargo.toml | head -1)
    if [[ "v$VERSION" != "$BUILDKITE_TAG" ]]; then
        echo "Tag $BUILDKITE_TAG does not match version $VERSION in server/Cargo.toml" >&2
        exit 1
    fi
fi

echo "--- :package: Packing x86-64"
SKIP_WEB=1 deploy/package.sh x86_64-unknown-linux-musl
if [[ -n "${BUILDKITE_TAG:-}" || -n "${BUILD_ALL_TARGETS:-}" ]]; then
    echo "--- :package: Packing ARM64"
    SKIP_WEB=1 deploy/package.sh aarch64-unknown-linux-musl
fi

echo "--- :mag: Checking the binary"
dist/ministodon-*-linux-x86_64/ministodon version
ls -l dist/*.tar.gz
