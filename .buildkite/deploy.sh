#!/usr/bin/env bash
# Buildkite deploy step, run by the buildkite-agent user on joy. Hands the tarball built
# earlier in this build to /usr/local/sbin/ministodon-deploy (deploy/ministodon-deploy,
# installed on joy by hand), the one thing this user may run as root. That script only
# replaces the server binary, which runs as the unprivileged ministodon user.
set -euo pipefail
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

echo "--- :package: Downloading the build"
buildkite-agent artifact download 'dist/ministodon-*-linux-x86_64.tar.gz' "$WORK"
TARBALL=$(ls "$WORK"/dist/ministodon-*-linux-x86_64.tar.gz)
chmod 755 "$WORK" "$WORK/dist"
chmod 644 "$TARBALL"

echo "+++ :rocket: Installing ${BUILDKITE_COMMIT:0:12}"
sudo /usr/local/sbin/ministodon-deploy "$TARBALL"
