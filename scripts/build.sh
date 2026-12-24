#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --release --locked
bundle="$PWD/build/Local.noindex/dspatch.app"
bin="$bundle/Contents/MacOS"
mkdir -p "$bin" "$bundle/Contents/Resources" build/AppIcon.iconset
xcrun swift scripts/Icon.swift build/AppIcon.iconset
iconutil -c icns build/AppIcon.iconset -o "$bundle/Contents/Resources/AppIcon.icns"
cp macos/Info.plist "$bundle/Contents/Info.plist"
cp target/release/dspatch "$bin/dspatch-cli"
xcrun swiftc -swift-version 6 -parse-as-library -O -whole-module-optimization \
    -target "$(uname -m)-apple-macos26.0" macos/*.swift -o "$bin/Dspatch"
codesign --force --sign - "$bin/dspatch-cli"
codesign --force --sign - "$bundle"
codesign --verify --deep --strict "$bundle"
echo "Built $bundle"
