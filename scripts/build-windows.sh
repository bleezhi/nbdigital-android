#!/usr/bin/env bash
# Cross-build the Windows executables from Linux/macOS with cargo-xwin.
# Prerequisites: rustup + MSVC target, cargo-xwin, clang/lld, zip.
#   rustup target add x86_64-pc-windows-msvc
#   cargo install cargo-xwin
#   scripts/build-windows.sh
set -euo pipefail
cd "$(dirname "$0")/.."

# rustup/cargo-xwin are usually installed here, even when the desktop PATH
# does not include ~/.cargo/bin.
export PATH="$HOME/.cargo/bin:$PATH"

TARGET=x86_64-pc-windows-msvc
# Statically link the MSVC runtime so the .exe files are portable.
export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }-C target-feature=+crt-static"
if ! command -v cargo-xwin >/dev/null 2>&1; then
  echo "error: cargo-xwin not found; run: cargo install cargo-xwin" >&2
  exit 1
fi
if command -v rustup >/dev/null 2>&1; then
  if ! rustup target list --installed | grep -qx "$TARGET"; then
    rustup target add "$TARGET"
  fi
else
  SYSROOT=$(rustc --print sysroot)
  if [[ ! -d "$SYSROOT/lib/rustlib/$TARGET/lib" ]]; then
    echo "error: Rust target $TARGET is not installed." >&2
    echo "Install rustup (https://rustup.rs), then run: rustup target add $TARGET" >&2
    exit 1
  fi
fi

if [[ "${1:-}" == "--test" ]]; then
  cargo xwin test --release --target "$TARGET" --no-run
fi
cargo xwin build --release --target "$TARGET" --bins

VERSION=$(sed -n 's/^version *= *"\([^"]*\)".*/\1/p' Cargo.toml | head -n1)
NAME="nbdigital-${VERSION}-windows-x64"
DIR="dist/${NAME}"
rm -rf "$DIR" "dist/${NAME}.zip"
mkdir -p "$DIR"
cp "target/${TARGET}/release/nbd-tx.exe" \
   "target/${TARGET}/release/nbd-rx.exe" \
   "target/${TARGET}/release/nbd-bridge.exe" \
   "$DIR/"
cp README.md "$DIR/"
if command -v zip >/dev/null 2>&1; then
  (cd dist && zip -qr "${NAME}.zip" "$NAME")
  echo "Windows package: dist/${NAME}.zip"
else
  echo "Built folder: ${DIR} (install zip to create dist/${NAME}.zip)"
fi
