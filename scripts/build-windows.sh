#!/usr/bin/env bash
# Cross-builds the Windows app on this Mac and packages it as
# target/Parachute-windows.zip: parachute.exe, any DLLs the build put beside
# it, the installer and the Windows notes. On the PC, unzip it and run
# install-windows.ps1 from the folder (see docs/windows.md).
#
#   scripts/build-windows.sh
#
# Needs cargo-xwin (cargo install --locked cargo-xwin), the Windows target
# (rustup target add x86_64-pc-windows-msvc) and LLVM (brew install llvm).
# The first build downloads the Windows SDK and CRT, and libwebrtc.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:/opt/homebrew/opt/llvm/bin:$PATH"

TARGET="x86_64-pc-windows-msvc"
command -v cargo-xwin >/dev/null || { echo "cargo-xwin is missing: cargo install --locked cargo-xwin" >&2; exit 1; }
command -v llvm-readobj >/dev/null || { echo "LLVM is missing: brew install llvm" >&2; exit 1; }
rustup target list --installed | grep -qx "$TARGET" || { echo "The Windows target is missing: rustup target add $TARGET" >&2; exit 1; }

cargo xwin build --release --locked --target "$TARGET"

OUT="target/$TARGET/release"
EXE="$OUT/parachute.exe"

# libwebrtc links statically and .cargo/config.toml links the C runtime
# statically, so the exe should need only DLLs that ship with Windows. A
# Visual C++ runtime import means that went wrong, and a PC without the
# redistributable could not start it.
imports="$(llvm-readobj --coff-imports "$EXE" | awk '/Name: .*\.dll/ {print $2}' | sort -uf)"
if grep -iqE '^(vcruntime|msvcp|ucrtbase|api-ms-win-crt-)' <<<"$imports"; then
  echo "parachute.exe imports the Visual C++ runtime; it should link it statically:" >&2
  echo "$imports" >&2
  exit 1
fi

STAGE="target/Parachute-windows"
ZIP="target/Parachute-windows.zip"
rm -rf "$STAGE" "$ZIP"
mkdir -p "$STAGE"
cp "$EXE" "$STAGE/"
# A crate's build script may leave a DLL it needs at run time beside the exe.
find "$OUT" -maxdepth 1 -iname '*.dll' -exec cp {} "$STAGE/" \;
cp scripts/install-windows.ps1 "$STAGE/"
cp docs/windows.md "$STAGE/WINDOWS.md"
cp LICENSE "$STAGE/LICENSE.txt"
(cd target && zip -qrX "$(basename "$ZIP")" "$(basename "$STAGE")")

echo "Built $ZIP:"
ls -1 "$STAGE" | sed 's/^/  /'
echo "parachute.exe imports these DLLs:"
echo "$imports" | sed 's/^/  /'
