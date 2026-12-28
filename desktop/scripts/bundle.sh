#!/bin/bash
# .app を作り、無料の署名（ad-hoc）を付ける。使い方: bundle.sh <slint|web> [置く場所]
set -euo pipefail
. "$(dirname "$0")/env.sh"
kind="$1"
to="${2:-$desktop/target/bundle}"
app="$to/EisdriveTrial-$kind.app"
cd "$desktop"
cargo build --release --quiet -p "eisdrive-$kind"
case "$app" in "$desktop"/target/* | "$trial"/*) rm -rf "$app" ;; *) echo "置けない場所" >&2; exit 1 ;; esac
mkdir -p "$app/Contents/MacOS"
cp "target/release/eisdrive-$kind" "$app/Contents/MacOS/eisdrive-trial"
cat > "$app/Contents/Info.plist" <<P
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>dev.eisdrive.trial.$kind</string>
<key>CFBundleName</key><string>eisdrive 試作（${kind}）</string>
<key>CFBundleExecutable</key><string>eisdrive-trial</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>0.0.1</string>
<key>CFBundleVersion</key><string>1</string>
<key>LSMinimumSystemVersion</key><string>13.0</string>
<key>LSUIElement</key><true/>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
P
codesign --force --sign - --identifier "dev.eisdrive.trial.$kind" "$app" 2>/dev/null
codesign -dvvv "$app" 2>&1 | grep -E '^(Identifier|CDHash|Signature)'
echo "$app"
