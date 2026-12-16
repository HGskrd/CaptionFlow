#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export DEVELOPER_DIR="${XCODE_DEVELOPER:-/Applications/Xcode.app/Contents/Developer}"
SDKROOT="$(xcrun --sdk macosx --show-sdk-path)"
export SDKROOT
unset SWIFT_EXEC
scratch="${SWIFT_TEST_BUILD_DIR:-$PWD/.build/native-tests}"
log="$(mktemp)"
trap 'rm -f "$log"' EXIT
xcrun swift build --build-tests --disable-sandbox --scratch-path "$scratch"
bundles=("$scratch"/debug/CaptionFlow*.xctest)
if [[ ${#bundles[@]} != 1 || ! -d "${bundles[0]}" ]]; then
    echo "Expected exactly one CaptionFlow test bundle in $scratch/debug" >&2
    exit 1
fi
xcrun xctest "${bundles[0]}" 2>&1 | tee "$log"
grep -Eq 'Executed [1-9][0-9]* tests?,' "$log" || { echo "No XCTest cases ran" >&2; exit 1; }
