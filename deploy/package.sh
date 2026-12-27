#!/usr/bin/env bash
# Builds the web app and the server and packs a release folder and tarball into dist/.
#   deploy/package.sh [rust target]     e.g. x86_64-unknown-linux-musl; default: this machine
set -euo pipefail
cd "$(dirname "$0")/.."
TARGET=${1:-}
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' server/Cargo.toml | head -1)
ARCH=${TARGET%%-*}
ARCH=${ARCH:-$(uname -m)}
NAME="ministodon-$VERSION-linux-$ARCH"
# The web app is compiled into the binary, so it is built first. SKIP_WEB=1 reuses the one
# already in web/dist (a second target in the same build).
[ -n "${SKIP_WEB:-}" ] || (cd web && npm ci --silent --no-audit --no-fund && npx ng build)
if [ -n "$TARGET" ]; then
  # With cargo-zigbuild installed, Zig is the C compiler and linker, which builds any target
  # from any machine. Without it the target's own toolchain (e.g. musl-gcc) must be present.
  BUILD=build
  if command -v cargo-zigbuild >/dev/null 2>&1; then BUILD=zigbuild; fi
  (cd server && cargo "$BUILD" --release --locked --target "$TARGET")
  BIN="server/target/$TARGET/release/ministodon"
else
  (cd server && cargo build --release --locked)
  BIN=server/target/release/ministodon
fi
rm -rf "dist/$NAME" && mkdir -p "dist/$NAME"
cp "$BIN" "dist/$NAME/ministodon"
cp deploy/install.sh deploy/ministodon-ctl deploy/ministodon-backup deploy/ministodon-update deploy/*.service deploy/*.timer LICENSE README.md "dist/$NAME/"
cp -r deploy/proxy docs "dist/$NAME/"
chmod 0755 "dist/$NAME/ministodon" "dist/$NAME/install.sh" "dist/$NAME/ministodon-ctl" "dist/$NAME/ministodon-backup" "dist/$NAME/ministodon-update"
tar -czf "dist/$NAME.tar.gz" -C dist "$NAME"
echo "dist/$NAME.tar.gz"
