#!/usr/bin/env bash
# Build Perch and install it for this user on Linux: the binary in
# ~/.local/bin, then the icon and launcher entry it carries. Run it again to
# replace the installed copy, even while Perch is open. Set PREFIX to
# install elsewhere.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
CUSTOM_PREFIX="${PREFIX:+1}"
PREFIX="${PREFIX:-$HOME/.local}"
BIN_DIR="$PREFIX/bin"

cargo build --release --locked -p perch-app
TARGET="$(cargo metadata --no-deps --format-version 1 \
  | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"

mkdir -p "$BIN_DIR"
# Copy beside the old binary, then rename over it: a running Perch keeps its
# open file, where writing into it would fail with "Text file busy".
install -m 755 "$TARGET/release/perch" "$BIN_DIR/.perch.new"
mv -f "$BIN_DIR/.perch.new" "$BIN_DIR/perch"
echo "Installed $BIN_DIR/perch"

if [ -n "$CUSTOM_PREFIX" ]; then
  "$BIN_DIR/perch" --install-desktop "$PREFIX/share"
else
  "$BIN_DIR/perch" --install-desktop
fi
