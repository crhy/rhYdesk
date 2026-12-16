#!/usr/bin/env bash
# check-platforms.sh (task rd26): compile-check the workspace for Android arm64
# and Windows so the portable session core is proven to build on both targets.
#
# Why rhydesk-ffi is excluded from the cross check: its dart-sys dependency needs
# the Dart SDK and a platform C toolchain (the Android NDK clang for arm64, or
# mingw-w64 gcc for Windows) to cross-compile, which a bare cargo cross check does
# not provide. The bridge is proven instead by a Flutter build for each platform
# with the real SDKs and C toolchains. What this script compiles for both targets
# is the pure-Rust workspace: the session core, the transport, the platform
# adapters, directory, identity, invite, wallet and mesh.
#
# Requirements: a rustup toolchain with the cross targets installed:
#   rustup target add aarch64-linux-android x86_64-pc-windows-gnu
# Point RUSTUP_HOME and CARGO_HOME at the toolchain, or put rustup on PATH.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

targets=(aarch64-linux-android x86_64-pc-windows-gnu)

# Locate rustup and cargo: prefer an explicit RUSTUP_HOME/CARGO_HOME, then rustup
# on PATH.
if [ -n "${RUSTUP_HOME:-}" ] && [ -n "${CARGO_HOME:-}" ]; then
    cargo="$CARGO_HOME/bin/cargo"
    rustup="$CARGO_HOME/bin/rustup"
elif command -v rustup >/dev/null 2>&1; then
    rustup="$(command -v rustup)"
    cargo="$(command -v cargo)"
else
    echo "error: no rustup toolchain found." >&2
    echo "Set RUSTUP_HOME and CARGO_HOME to a rustup toolchain, or install rustup," >&2
    echo "then run: rustup target add ${targets[*]}" >&2
    exit 1
fi

if [ ! -x "$cargo" ]; then
    echo "error: cargo not found at $cargo" >&2
    exit 1
fi

echo "== checking the cross targets are installed =="
installed="$("$rustup" target list --installed)"
for t in "${targets[@]}"; do
    if ! grep -qx "$t" <<<"$installed"; then
        echo "error: target $t is not installed." >&2
        echo "Run: rustup target add $t" >&2
        exit 1
    fi
    echo "  ok: $t"
done

echo "== android arm64 (aarch64-linux-android) =="
"$cargo" check --workspace --exclude rhydesk-ffi --target aarch64-linux-android --keep-going

echo "== windows (x86_64-pc-windows-gnu) =="
"$cargo" check --workspace --exclude rhydesk-ffi --target x86_64-pc-windows-gnu --keep-going

echo
echo "note: rhydesk-ffi is excluded from the cross check; it needs the Dart SDK and"
echo "a platform C toolchain (Android NDK clang / mingw-w64 gcc). Prove the bridge"
echo "with a Flutter build for each platform using the real SDKs."
echo "done: the pure-Rust workspace compiles for Android arm64 and Windows."