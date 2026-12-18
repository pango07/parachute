#!/usr/bin/env bash
# Builds target/Parachute.app and signs it with the hardened runtime.
#
#   scripts/build-app.sh <identity> [--timestamp]
#
# <identity> is a code-signing identity name or hash, or "-" to sign ad hoc.
# --timestamp has Apple countersign the signature, which notarization needs.
set -euo pipefail
cd "$(dirname "$0")/.."

IDENTITY="${1:?usage: scripts/build-app.sh <identity> [--timestamp]}"
TIMESTAMP="--timestamp=none"
[ "${2:-}" = "--timestamp" ] && TIMESTAMP="--timestamp"

cargo build --release

APP="target/Parachute.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp packaging/Info.plist "$APP/Contents/Info.plist"
cp target/release/parachute "$APP/Contents/MacOS/parachute"
cp brand/Parachute.icns "$APP/Contents/Resources/Parachute.icns"

codesign --force --options runtime "$TIMESTAMP" \
  --entitlements packaging/entitlements.plist --sign "$IDENTITY" "$APP"
codesign --verify --strict "$APP"
