#!/usr/bin/env bash
# Builds a signed, notarized and stapled disk image for distribution:
# target/Parachute.dmg. The name stays the same across versions, so
# releases/latest/download/Parachute.dmg always points at the newest one.
#
#   PARACHUTE_SIGN_IDENTITY   a "Developer ID Application" identity (default: the first one found),
#                             or "-" to sign ad hoc, which macOS asks to open anyway the first time
#   PARACHUTE_NOTARY_PROFILE  a notarytool keychain profile, made once with
#                             xcrun notarytool store-credentials <profile> --apple-id ... --team-id ...
#                             Without it, the script stops after signing the image.
set -euo pipefail
cd "$(dirname "$0")/.."

IDENTITY="${PARACHUTE_SIGN_IDENTITY:-$(security find-identity -v -p codesigning | awk -F'"' '/Developer ID Application/ {print $2; exit}')}"
[ -n "$IDENTITY" ] || { echo "No Developer ID Application identity found; set PARACHUTE_SIGN_IDENTITY." >&2; exit 1; }

# Apple countersigns a real identity's signature; an ad hoc one has nothing to countersign.
STAMP="--timestamp"
[ "$IDENTITY" = "-" ] && STAMP="--timestamp=none"

scripts/build-app.sh "$IDENTITY" "$STAMP"
APP="target/Parachute.app"

DMG="target/Parachute.dmg"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
ditto "$APP" "$STAGE/Parachute.app"
ln -s /Applications "$STAGE/Applications"
rm -f "$DMG"
hdiutil create -quiet -volname Parachute -srcfolder "$STAGE" -fs HFS+ -format UDZO "$DMG"
codesign --force "$STAMP" --sign "$IDENTITY" "$DMG"
codesign --verify --strict "$DMG"

if [ -z "${PARACHUTE_NOTARY_PROFILE:-}" ]; then
  echo "Signed $DMG. Set PARACHUTE_NOTARY_PROFILE to notarize and staple it."
  exit 0
fi

xcrun notarytool submit "$DMG" --keychain-profile "$PARACHUTE_NOTARY_PROFILE" --wait
xcrun stapler staple "$DMG"
xcrun stapler validate "$DMG"
spctl --assess --type open --context context:primary-signature --verbose "$DMG"
shasum -a 256 "$DMG"
