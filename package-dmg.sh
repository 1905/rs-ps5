#!/bin/zsh
# Package a signed PS5Captures.app into a styled macOS DMG without opening Finder.
set -euo pipefail
cd "$(dirname "$0")"

if [[ $# -ne 2 ]]; then
  echo "Usage: ./package-dmg.sh <path/to/PS5Captures.app> <output.dmg>" >&2
  exit 1
fi

APP=${1:A}
OUT=${2:A}
[[ -d "$APP" ]] || { echo "Missing app bundle: $APP" >&2; exit 1 }
codesign --verify --deep --strict "$APP"

STAGE=$(mktemp -d "${TMPDIR:-/tmp}/ps5-dmg.XXXXXXXX")
trap 'rm -rf "$STAGE"' EXIT

# Build a HiDPI TIFF (800x500@72dpi + 1600x1000@144dpi) so Finder renders an exact 800x500pt background on Retina and standard displays.
cp Resources/dmg-background.png "$STAGE/bg@2x.png"
sips -s dpiWidth 144 -s dpiHeight 144 "$STAGE/bg@2x.png" >/dev/null
sips -z 500 800 -s dpiWidth 72 -s dpiHeight 72 "$STAGE/bg@2x.png" --out "$STAGE/bg.png" >/dev/null
tiffutil -cathidpicheck "$STAGE/bg.png" "$STAGE/bg@2x.png" -out "$STAGE/background.tiff" >/dev/null

cat > "$STAGE/settings.py" <<'EOF'
import os

format = "UDZO"
size = None
files = [os.environ["PS5_DMG_APP"]]
symlinks = {"Applications": "/Applications"}
icon_locations = {
    "PS5Captures.app": (200, 250),
    "Applications": (600, 250),
}
background = os.environ["PS5_DMG_BG"]
window_rect = ((200, 200), (800, 500))
default_view = "icon-view"
show_status_bar = False
show_tab_view = False
show_toolbar = False
show_pathbar = False
show_sidebar = False
icon_size = 128
text_size = 13
icon = os.environ["PS5_DMG_ICON"]
EOF

mkdir -p "$(dirname "$OUT")"
rm -f "$OUT"

if command -v dmgbuild >/dev/null 2>&1; then
  DMGBUILD=(dmgbuild)
elif command -v uvx >/dev/null 2>&1; then
  DMGBUILD=(uvx --from dmgbuild dmgbuild)
else
  echo "Install dmgbuild or uv (uvx) to build styled DMGs" >&2
  exit 1
fi

PS5_DMG_APP="$APP" \
PS5_DMG_BG="$STAGE/background.tiff" \
PS5_DMG_ICON="$PWD/Resources/AppIcon.icns" \
  "${DMGBUILD[@]}" -s "$STAGE/settings.py" "PS5 Captures" "$OUT"

hdiutil verify "$OUT"
echo "Created $OUT"
