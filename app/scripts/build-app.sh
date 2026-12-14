#!/usr/bin/env bash
# Build the rhYdesk desktop app with the Rust bridge bundled beside it.
#
# `flutter build linux` alone produces a bundle that cannot load the native
# bridge: librhydesk_ffi.so is a separate cdylib that cargo builds. This script
# builds both and copies the .so into the bundle's lib/ directory, which the
# executable's RUNPATH ($ORIGIN/lib) searches, so RustLib.init() finds it at
# startup. The FRB loader also honours FRB_DART_LOAD_EXTERNAL_LIBRARY_NATIVE_LIB_DIR.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
app_dir="$repo_root/app"
bundle="$app_dir/build/linux/x64/release/bundle"
flutter="${FLUTTER:-$HOME/flutter/bin/flutter}"

echo "== building the Rust bridge (release) =="
cargo build --release -p rhydesk-ffi

so="$repo_root/target/release/librhydesk_ffi.so"
if [[ ! -f "$so" ]]; then
  echo "error: $so not found after cargo build" >&2
  exit 1
fi

echo "== building the Flutter app (release) =="
( cd "$app_dir" && "$flutter" build linux )

echo "== bundling the bridge into $bundle/lib =="
mkdir -p "$bundle/lib"
cp -f "$so" "$bundle/lib/"

echo "done: $bundle/rhydesk can now load $bundle/lib/librhydesk_ffi.so"