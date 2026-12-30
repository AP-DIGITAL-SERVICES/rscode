#!/usr/bin/env bash
# Build the cef-spike binary and wrap it in a minimal .app bundle so CEF's
# LibraryLoader can resolve the framework at Contents/Frameworks/.
# Usage: ./bundle.sh
set -euo pipefail

cd "$(dirname "$0")"
cargo build

FRAMEWORK_SRC=$(find target/debug/build -maxdepth 8 -name 'Chromium Embedded Framework.framework' -type d | head -n 1)
if [ -z "$FRAMEWORK_SRC" ]; then
    echo "error: CEF framework not found under target/debug/build" >&2
    exit 1
fi

APP="target/debug/cef-spike.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Frameworks"
cp target/debug/cef-spike "$APP/Contents/MacOS/cef-spike"
cp -R "$FRAMEWORK_SRC" "$APP/Contents/Frameworks/"

cat > "$APP/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key><string>cef-spike</string>
    <key>CFBundleIdentifier</key><string>dev.rscode.cef-spike</string>
    <key>CFBundleName</key><string>cef-spike</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
</dict>
</plist>
PLIST

echo "Built $APP"
echo "Run: open $APP"
echo "DevTools: http://127.0.0.1:9222/json/version"
