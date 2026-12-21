#!/bin/zsh
# Install the signed background updater at login and every three hours.
set -euo pipefail
cd "$(dirname "$0")"
BIN="$PWD/build/rust/PS5Captures.app/Contents/MacOS/PS5Captures"
[[ -x "$BIN" ]] || { echo "Run ./build.sh first" >&2; exit 1; }
LABEL=local.ps5captures.sync
DOMAIN="gui/$(id -u)"
PLIST="$HOME/Library/LaunchAgents/$LABEL.plist"
LOG="$HOME/Library/Logs/PS5Captures.log"
mkdir -p "$HOME/Library/LaunchAgents" "$HOME/Library/Logs"
TEMP=$(mktemp "$PLIST.XXXXXXXX")
trap 'rm -f "$TEMP"' EXIT
plutil -create xml1 "$TEMP"
plutil -insert Label -string "$LABEL" "$TEMP"
plutil -insert ProgramArguments -array "$TEMP"
plutil -insert ProgramArguments.0 -string "$BIN" "$TEMP"
plutil -insert ProgramArguments.1 -string "--sync" "$TEMP"
plutil -insert StartInterval -integer 10800 "$TEMP"
plutil -insert RunAtLoad -bool true "$TEMP"
plutil -insert StandardOutPath -string "$LOG" "$TEMP"
plutil -insert StandardErrorPath -string "$LOG" "$TEMP"
plutil -lint "$TEMP"
mv "$TEMP" "$PLIST"
launchctl bootout "$DOMAIN/$LABEL" 2>/dev/null || true
for attempt in {1..10}; do
  if launchctl bootstrap "$DOMAIN" "$PLIST"; then
    break
  fi
  if (( attempt == 10 )); then
    echo "Could not load $LABEL from $PLIST" >&2
    exit 1
  fi
  sleep 1
done
echo "Installed $LABEL. Log is $LOG"
