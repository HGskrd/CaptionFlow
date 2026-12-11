#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
RELEASE_DIR="${RELEASE_DIR:-$PWD/dist/macos-release}"
PACKAGING_PYTHON="${PACKAGING_PYTHON:-python3}"
ART="$PWD/.build/macos-art"
mkdir -p "$RELEASE_DIR"
"$PACKAGING_PYTHON" scripts/macos-art.py "$ART"
for ARCH in arm64 x86_64; do
    RUNTIME="$PWD/.build/bundled-python/$ARCH"
    "$PACKAGING_PYTHON" scripts/bundle-python.py --arch "$ARCH" --output "$RUNTIME"
    "$PACKAGING_PYTHON" scripts/sign-app.py --runtime-only "$RUNTIME"
    ARCH="$ARCH" BUNDLED_PYTHON="$RUNTIME" APP_ICON="$ART/CaptionFlow.icns" OUTPUT_DIR="$RELEASE_DIR/$ARCH" ./scripts/build-app.sh
    APP="$RELEASE_DIR/$ARCH/CaptionFlow.app"
    VERSION=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$APP/Contents/Info.plist")
    "$PACKAGING_PYTHON" scripts/build-dmg.py --app "$APP" --arch "$ARCH" --art "$ART" --output "$RELEASE_DIR/CaptionFlow-macOS-$ARCH.dmg"
    ARCH="$ARCH" CAPTIONFLOW_OFFLINE=1 APP_ICON="$ART/CaptionFlow.icns" OUTPUT_DIR="$RELEASE_DIR/$ARCH" ./scripts/build-app.sh
    "$PACKAGING_PYTHON" scripts/build-dmg.py --app "$RELEASE_DIR/$ARCH/CaptionFlow Offline.app" --arch "$ARCH" --art "$ART" \
        --output "$RELEASE_DIR/CaptionFlow-macOS-$ARCH-Offline.dmg"
    if [[ -n "${CAPTIONFLOW_NOTARY_PROFILE:-}" ]]; then
        for DMG in "$RELEASE_DIR/CaptionFlow-macOS-$ARCH"{,-Offline}.dmg; do
            codesign --force --timestamp --sign "$CAPTIONFLOW_SIGNING_IDENTITY" "$DMG"
            xcrun notarytool submit "$DMG" --keychain-profile "$CAPTIONFLOW_NOTARY_PROFILE" --wait
            xcrun stapler staple "$DMG"
            xcrun stapler validate "$DMG"
            spctl --assess --type open --context context:primary-signature --verbose "$DMG"
        done
    fi
    "$PACKAGING_PYTHON" scripts/check-macos-dmg.py "$RELEASE_DIR/CaptionFlow-macOS-$ARCH-Offline.dmg" \
        --arch "$ARCH" --offline --output "$RELEASE_DIR/macos-$ARCH-offline-verification.json"
done
cd "$RELEASE_DIR"
shasum -a 256 CaptionFlow-macOS-{arm64,x86_64}{,-Offline}.dmg > SHA256SUMS-macOS.txt
cat SHA256SUMS-macOS.txt
