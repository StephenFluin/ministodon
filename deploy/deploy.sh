#!/usr/bin/env bash
# For developing: builds here and installs on a server of yours over SSH (the server needs
# sudo without a password prompt). Most installs should use a release instead; see
# docs/install.md.
#   deploy/deploy.sh <ssh host> [domain]     the domain is only needed for the first install
# MINISTODON_DATA_DIR, if set, is passed to the first install.
set -euo pipefail
cd "$(dirname "$0")/.."
HOST=${1:?usage: deploy/deploy.sh <ssh host> [domain]}
TARBALL=$(deploy/package.sh | tail -1)
NAME=$(basename "$TARBALL" .tar.gz)
scp -q "$TARBALL" "$HOST:/tmp/$NAME.tar.gz"
ssh "$HOST" "rm -rf /tmp/$NAME && tar -xzf /tmp/$NAME.tar.gz -C /tmp && sudo -n MINISTODON_DATA_DIR='${MINISTODON_DATA_DIR:-}' /tmp/$NAME/install.sh ${2:-}; rm -rf /tmp/$NAME /tmp/$NAME.tar.gz"
