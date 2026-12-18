#!/usr/bin/env bash
# Builds, signs and installs Parachute.app to /Applications.
#
# Permissions (Screen Recording, Accessibility, Input Monitoring, Microphone)
# are granted to a signed app's designated requirement, so signing with a real
# identity is what lets them survive rebuilds.
set -euo pipefail
cd "$(dirname "$0")/.."

IDENTITY="${PARACHUTE_SIGN_IDENTITY:-$(security find-identity -v -p codesigning | awk -F'"' '/Developer ID Application|Apple Development/ {print $2; exit}')}"
[ -n "$IDENTITY" ] || { echo "No code-signing identity found; set PARACHUTE_SIGN_IDENTITY (\"-\" signs ad hoc)." >&2; exit 1; }

scripts/build-app.sh "$IDENTITY"
APP="target/Parachute.app"

if pgrep -x parachute >/dev/null; then
  pkill -x parachute || true
  for _ in $(seq 1 50); do pgrep -x parachute >/dev/null || break; sleep 0.1; done
fi

DEST="/Applications/Parachute.app"
rm -rf "$DEST"
ditto "$APP" "$DEST"
codesign --verify --strict "$DEST"

# The app was called Updraft before; an old copy would still sit in the menu
# bar and Launchpad.
if [ -d /Applications/Updraft.app ]; then
  pkill -x updraft 2>/dev/null || true
  rm -rf /Applications/Updraft.app
  echo "Removed the old /Applications/Updraft.app."
fi
echo "Installed $DEST (signed by $IDENTITY)."
echo "Run from a terminal:  $DEST/Contents/MacOS/parachute"
echo "Or launch the app:    open $DEST   (logs: ~/Library/Logs/Parachute/parachute.log)"
