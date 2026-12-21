#!/bin/zsh
set -euo pipefail
cd "$(dirname "$0")"
BIN="$PWD/build/rust/ps5ctl"
[[ -x "$BIN" ]] || { echo "Run ./build.sh first" >&2; exit 1; }
if [[ -w /usr/local/bin ]]; then
  DEST=/usr/local/bin
elif sudo -n true 2>/dev/null; then
  DEST=/usr/local/bin
  sudo -n mkdir -p "$DEST"
  sudo -n ln -sfn "$BIN" "$DEST/ps5ctl"
  echo "Installed $DEST/ps5ctl"
  exit 0
else
  DEST="$HOME/.local/bin"
  mkdir -p "$DEST"
fi
ln -sfn "$BIN" "$DEST/ps5ctl"
echo "Installed $DEST/ps5ctl"
