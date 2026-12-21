#!/bin/zsh
# Build from source on a macOS build worker, or package already-built Mac binaries.
set -euo pipefail
cd "$(dirname "$0")"
if [[ "${1:-}" == --package && $# == 2 ]]; then
  BIN=${2:A}
elif [[ $# == 0 ]]; then
  export MACOSX_DEPLOYMENT_TARGET=14.0
  cargo build --locked --release --bins
  BIN="${CARGO_TARGET_DIR:-target}/release"
else
  echo 'Usage: ./build.sh [--package DIR]' >&2
  exit 1
fi

for name in PS5Captures ps5ctl; do
  [[ -x "$BIN/$name" ]] || { echo "Missing executable $BIN/$name" >&2; exit 1; }
  file "$BIN/$name" | grep -q 'Mach-O' || { echo "Expected a macOS executable for $name" >&2; exit 1; }
done
mkdir -p build
STAGE=$(mktemp -d "$PWD/build/.package.XXXXXXXX")
trap 'rm -rf "$STAGE"' EXIT
APP="$STAGE/PS5Captures.app"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN/PS5Captures" "$APP/Contents/MacOS/"
cp "$BIN/ps5ctl" "$APP/Contents/MacOS/"
cp "$BIN/ps5ctl" "$STAGE/ps5ctl"
cp Resources/AppIcon.icns "$APP/Contents/Resources/AppIcon.icns"
VERSION=$(awk -F '"' '/^version = /{print $2; exit}' Cargo.toml)
cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleName</key><string>PS5 Captures</string>
<key>CFBundleIdentifier</key><string>local.ps5-captures</string>
<key>CFBundleExecutable</key><string>PS5Captures</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleIconFile</key><string>AppIcon</string>
<key>CFBundleShortVersionString</key><string>$VERSION</string>
<key>CFBundleVersion</key><string>$VERSION</string>
<key>LSMinimumSystemVersion</key><string>14.0</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
EOF
plutil -lint "$APP/Contents/Info.plist"
codesign --force --sign "${PS5CTL_SIGN_IDENTITY:--}" --identifier local.ps5ctl "$APP/Contents/MacOS/ps5ctl"
codesign --force --sign "${PS5_SIGN_IDENTITY:--}" "$APP"
codesign --force --sign "${PS5CTL_SIGN_IDENTITY:--}" --identifier local.ps5ctl "$STAGE/ps5ctl"
codesign --verify --deep --strict "$APP"
codesign --verify --strict "$STAGE/ps5ctl"
mkdir -p build/rust
if [[ -d build/rust/PS5Captures.app ]]; then
  mv build/rust/PS5Captures.app "$STAGE/previous.app"
fi
mv "$APP" build/rust/ || { mv "$STAGE/previous.app" build/rust/PS5Captures.app; exit 1; }
mv -f "$STAGE/ps5ctl" build/rust/
echo "Packaged $PWD/build/rust/PS5Captures.app and ps5ctl"
