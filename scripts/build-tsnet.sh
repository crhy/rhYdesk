#!/bin/bash
# build-tsnet.sh (task rd58a): build the embedded mesh client's Tailscale
# backend - libtailscale, Tailscale's C library over tsnet - from the pinned
# commit recorded in crates/rhydesk-tsnet/libtailscale.pin, as a c-shared
# library for x86_64-linux and the three Android ABIs the phone ships
# (aarch64, armv7, x86_64). The .so files land in build/tsnet/<abi>/ so the
# gate can check them and the rhydesk-tsnet crate links the host one.
#
# Everything is pinned: the Go toolchain (RHYDESK_GO, sha256 recorded in
# docs/design/embedded-mesh.md), the libtailscale source (sha256 verified
# against the pin file before a single object is compiled) and the NDK clang
# used for the Android ABIs. No system-wide install, no network at test time.
#
# Usage:
#   bash scripts/build-tsnet.sh              # build all four targets
#   bash scripts/build-tsnet.sh --only <abi> # build one target (e.g. aarch64-linux-android)
#   bash scripts/build-tsnet.sh --force      # rebuild even if the .so exists
set -eu

REPO_ROOT=$(cd "$(dirname "$0")/.." && pwd)
PIN="$REPO_ROOT/crates/rhydesk-tsnet/libtailscale.pin"
OUT="$REPO_ROOT/build/tsnet"
CACHE="${RHYDESK_TSNET_CACHE:-/media/rhy/data/rhYdesk-tsnet}"

pin() { grep "^$1 = " "$PIN" | head -1 | sed "s/^$1 = //"; }

COMMIT=$(pin commit)
SHA256=$(pin sha256)
ASSET=$(pin asset)
URL=$(pin url)
TS_VERSION=$(pin tailscale)

[ -n "$COMMIT" ] && [ -n "$SHA256" ] && [ -n "$ASSET" ] && [ -n "$URL" ] || {
    echo "build-tsnet: the pin file is incomplete ($PIN)" >&2
    exit 1
}

# ---------------------------------------------------------------- toolchains
# The Go toolchain is installed per task under /media/rhy/data (never
# system-wide); RHYDESK_GO overrides it. Its sha256 is recorded in
# docs/design/embedded-mesh.md.
GO="${RHYDESK_GO:-/media/rhy/data/go-1.27.5/bin/go}"
[ -x "$GO" ] || {
    echo "build-tsnet: no Go toolchain at $GO (set RHYDESK_GO to the pinned go binary)" >&2
    exit 1
}

# The NDK clang for the Android ABIs. NDK_ROOT overrides the search.
find_ndk() {
    if [ -n "${NDK_ROOT:-}" ] && [ -d "$NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/bin" ]; then
        echo "$NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/bin"
        return 0
    fi
    local sdk="${ANDROID_NDK_ROOT:-/media/rhy/data/android-sdk}"
    local d
    for d in "$sdk/ndk"/*/toolchains/llvm/prebuilt/linux-x86_64/bin; do
        [ -d "$d" ] && { echo "$d"; return 0; }
    done
    return 1
}
# The native Headscale integration test builds only the Linux library.
if [ "${1:-}" != "--only" ] || [ "${2:-}" != "x86_64-linux" ]; then
    NDK_BIN=$(find_ndk) || {
        echo "build-tsnet: no Android NDK clang found (set NDK_ROOT or ANDROID_NDK_ROOT)" >&2
        exit 1
    }
fi

# ---------------------------------------------------------------- the source
mkdir -p "$CACHE/src" "$OUT"
TARBALL="$CACHE/src/$ASSET"
if [ ! -f "$TARBALL" ]; then
    echo "build-tsnet: downloading $URL"
    curl -fL --retry 3 -o "$TARBALL.part" "$URL"
    mv "$TARBALL.part" "$TARBALL"
fi
# The pin is verified before anything is compiled: a tarball that is not the
# pinned commit is refused, exactly like the Headscale binary in
# scripts/fetch-headscale.sh.
echo "$SHA256  $TARBALL" | sha256sum -c - >/dev/null 2>&1 || {
    echo "build-tsnet: sha256 mismatch - $ASSET is not the pinned libtailscale source" >&2
    exit 1
}
SRC="$CACHE/src/$COMMIT"
if [ ! -d "$SRC" ]; then
    rm -rf "$CACHE/src/extract"
    mkdir -p "$CACHE/src/extract"
    tar -xzf "$TARBALL" -C "$CACHE/src/extract"
    mv "$CACHE/src/extract/"*/ "$SRC"
    rmdir "$CACHE/src/extract" 2>/dev/null || true
fi
[ -f "$SRC/tailscale.go" ] && [ -f "$SRC/go.mod" ] || {
    echo "build-tsnet: the extracted source is incomplete ($SRC)" >&2
    exit 1
}

# The build cache keeps the Go dependency tree and compiled objects between
# targets and between runs; it lives outside the repo and outside /tmp.
export GOTOOLCHAIN=local
export GOPATH="$CACHE/gopath"
export GOMODCACHE="$CACHE/gomodcache"
export GOCACHE="$CACHE/gocache"
mkdir -p "$GOPATH" "$GOMODCACHE" "$GOCACHE"

# ---------------------------------------------------------------- the build
# The Android API level is 24, the Flutter app's minSdkVersion, so the .so
# loads on every phone the app ships to. The host compiler is cc; the Android
# ABIs use the NDK clang wrapper for their API level.
build_target() {  # abi goos goarch cc
    local abi="$1" goos="$2" goarch="$3" cc="$4"
    local dest="$OUT/$abi"
    local so="$dest/libtailscale.so"
    if [ -f "$so" ] && [ "${FORCE:-0}" != "1" ]; then
        echo "build-tsnet: $abi already built ($so); --force to rebuild"
        return 0
    fi
    mkdir -p "$dest"
    echo "build-tsnet: building $abi ($goos/$goarch)"
    (
        cd "$SRC"
        # GOARM only matters for GOARCH=arm; 7 is the app's ABI (armeabi-v7a).
        if [ "$goarch" = "arm" ]; then export GOARM=7; fi
        env CGO_ENABLED=1 GOOS="$goos" GOARCH="$goarch" CC="$cc" \
            "$GO" build -buildmode=c-shared -ldflags="-w -s" -o "$so.part"
        mv "$so.part" "$so"
    )
    # The c-shared build also emits a header; keep it beside the .so so the
    # ABI is self-describing.
    [ -f "$SRC/tailscale.h" ] && cp "$SRC/tailscale.h" "$dest/" 2>/dev/null || true
    echo "build-tsnet: $abi -> $so ($(stat -c%s "$so") bytes)"
}

FORCE="${FORCE:-0}"
ONLY=""
if [ "${1:-}" = "--only" ]; then
    ONLY="${2:?--only needs an ABI name}"
    shift 2
fi
if [ "${1:-}" = "--force" ]; then
    FORCE=1
    shift
fi

want() { [ -z "$ONLY" ] || [ "$ONLY" = "$1" ]; }

if want x86_64-linux; then
    build_target x86_64-linux linux amd64 cc
fi
if want aarch64-linux-android; then
    build_target aarch64-linux-android android arm64 "$NDK_BIN/aarch64-linux-android24-clang"
fi
if want armv7-linux-androideabi; then
    build_target armv7-linux-androideabi android arm "$NDK_BIN/armv7a-linux-androideabi24-clang"
fi
if want x86_64-linux-android; then
    build_target x86_64-linux-android android amd64 "$NDK_BIN/x86_64-linux-android24-clang"
fi

echo "build-tsnet: done (libtailscale $TS_VERSION from commit $COMMIT)"