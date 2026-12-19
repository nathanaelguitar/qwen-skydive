#!/usr/bin/env bash
# Builds "Qwen Skydive.app": release build, icon, Info.plist, code signature.
#
#   scripts/make_app.sh              build into ./dist
#   scripts/make_app.sh --install    also copy to ~/Applications
#
# Signing: uses $SIGN_ID if set, else the first "Apple Development" identity in
# the keychain, else an ad-hoc signature. A stable signing identity matters:
# macOS ties Screen Recording / Accessibility grants to it, so an ad-hoc build
# has to be re-approved after every rebuild.
set -euo pipefail
cd "$(dirname "$0")/.."

# SwiftUI macros need full Xcode, not just the Command Line Tools.
if [ -z "${DEVELOPER_DIR:-}" ] && [ -d /Applications/Xcode.app ]; then
  export DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer
fi

APP="dist/Qwen Skydive.app"
swift build -c release
BIN="$(swift build -c release --show-bin-path)/qwen-skydive"

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/qwen-skydive"
cp Resources/Info.plist "$APP/Contents/Info.plist"

# Icon: draw the 1024px master, then every size macOS wants.
ICONSET="$(mktemp -d)/AppIcon.iconset"
mkdir -p "$ICONSET"
swift scripts/make_icon.swift "$ICONSET/master.png"
for s in 16 32 128 256 512; do
  sips -z $s $s "$ICONSET/master.png" --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
  sips -z $((s*2)) $((s*2)) "$ICONSET/master.png" --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
rm "$ICONSET/master.png"
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns"
rm -rf "$(dirname "$ICONSET")"

ID="${SIGN_ID:-$(security find-identity -v -p codesigning | sed -n 's/.*"\(Apple Development:[^"]*\)".*/\1/p' | head -1)}"
if [ -n "$ID" ]; then
  echo "signing with: $ID"
  codesign --force --deep --sign "$ID" --identifier ai.canopy.qwen-skydive "$APP"
else
  echo "no signing identity found; using an ad-hoc signature (permissions reset on rebuild)"
  codesign --force --deep --sign - --identifier ai.canopy.qwen-skydive "$APP"
fi
if ! codesign --verify --deep --strict "$APP"; then
  echo "error: signature verification failed; not installing." >&2
  exit 1
fi
echo "built: $APP"

if [ "${1:-}" = "--install" ]; then
  mkdir -p "$HOME/Applications"
  rm -rf "$HOME/Applications/Qwen Skydive.app"
  cp -R "$APP" "$HOME/Applications/"
  echo "installed: $HOME/Applications/Qwen Skydive.app"
fi
