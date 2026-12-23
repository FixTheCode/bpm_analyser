#!/bin/bash
# builds "BPM Analyser.app" on a Mac. run it with: bash build-mac.sh
#
# the app goes in target/release. it only runs on the type of Mac that built it, Apple silicon or Intel.
set -euo pipefail

if [ "$(uname)" != "Darwin" ]; then
    echo "This script only works on a Mac." >&2
    exit 1
fi

if ! command -v cargo >/dev/null; then
    echo "Rust is not installed. Get it from https://www.rust-lang.org/tools/install" >&2
    exit 1
fi

cd "$(dirname "$0")"

# check for the icons now, not after a long build
for ICON in assets/bpm-analyser.png assets/bpm-analyser.icns; do
    if [ ! -f "$ICON" ]; then
        echo "$ICON is missing. Copy it into $PWD/assets and run this again." >&2
        exit 1
    fi
done

# the name of the folder is given here in case the computer is set up to use another one
cargo build --release --target-dir target

APP="target/release/BPM Analyser.app"
VERSION=$(sed -n 's/^version = "\(.*\)".*/\1/p' Cargo.toml | head -n 1)

# start again each time, because macOS can refuse to open an app that was changed after it was signed
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/bpm-analyser "$APP/Contents/MacOS/"
cp assets/bpm-analyser.icns "$APP/Contents/Resources/"

cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>BPM Analyser</string>
    <key>CFBundleIdentifier</key>
    <string>com.fixthecode.bpm-analyser</string>
    <key>CFBundleExecutable</key>
    <string>bpm-analyser</string>
    <key>CFBundleIconFile</key>
    <string>bpm-analyser</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>$VERSION</string>
    <key>CFBundleVersion</key>
    <string>$VERSION</string>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
EOF

# signing can fail if a file still carries the marks of a download
xattr -cr "$APP"

# "-" signs the app for this Mac only, without an Apple Developer account
codesign --force --sign - "$APP"
codesign --verify --strict "$APP"

echo
echo "Built $PWD/$APP"
echo "Drag it into Applications, or start it with: open \"$PWD/$APP\""
