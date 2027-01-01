#!/bin/bash
# build-tsnet.sh (task rd58a, Windows in task rk3m): build the embedded mesh
# client's Tailscale backend - libtailscale, Tailscale's C library over tsnet -
# from the pinned commit recorded in crates/rhydesk-tsnet/libtailscale.pin, as
# a c-shared library for x86_64-linux, the three Android ABIs the phone ships
# (aarch64, armv7, x86_64) and Windows x64 (and x86 for a local proof). The
# libraries land in build/tsnet/<abi>/ so the gate can check them and the
# rhydesk-tsnet crate links the one for its target.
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
# The Android ABIs need the NDK clang; the Linux and Windows targets do not.
needs_ndk() {
    case "$1" in
        aarch64-linux-android | armv7-linux-androideabi | x86_64-linux-android) return 0 ;;
        *) return 1 ;;
    esac
}
want_abi=""
if [ "${1:-}" = "--only" ]; then
    want_abi="${2:-}"
fi
if [ -z "$want_abi" ] || needs_ndk "$want_abi"; then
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
# ABIs use the NDK clang wrapper for their API level; the Windows ABI uses the
# mingw-w64 gcc (the pinned source's tailscale.c includes <sys/socket.h>, which
# mingw does not ship, so the repo's one-line compatibility header stands in -
# nothing in it uses anything from that header).
build_target() {  # abi goos goarch cc library-name
    local abi="$1" goos="$2" goarch="$3" cc="$4" out="$5"
    local dest="$OUT/$abi"
    local lib="$dest/$out"
    if [ -f "$lib" ] && [ "${FORCE:-0}" != "1" ]; then
        echo "build-tsnet: $abi already built ($lib); --force to rebuild"
        return 0
    fi
    mkdir -p "$dest"
    echo "build-tsnet: building $abi ($goos/$goarch)"
    # The Windows build edits the pinned source (its Unix socketpair half does
    # not compile there), so it works on its own copy: the tree the other
    # targets build from stays exactly as the pin says.
    local src="$SRC"
    if [ "$goos" = "windows" ]; then
        src="$CACHE/src/win-$COMMIT"
        [ -d "$src" ] || cp -a "$SRC" "$src"
    fi
    (
        cd "$src"
        if [ "$goos" = "windows" ]; then
            # The Windows half of the client: libtailscale's Unix socketpair
            # hand-off does not compile for GOOS=windows, so its tailscale.go is
            # excluded there and the repo's own implementation is built instead
            # (same exports, connections handed back as Winsock sockets).
            cp "$REPO_ROOT/crates/rhydesk-tsnet/windows/tailscale_windows.go" "$src/"
            if [ -f "$src/tailscale.c" ]; then
                # The C wrapper only forwards to the Tsnet* symbols; the Windows
                # build provides its own set, so the wrapper is set aside (its
                # header stays for the cgo include).
                mv "$src/tailscale.c" "$src/tailscale.c.unix"
            fi
            if ! grep -q '^//go:build' "$src/tailscale.go"; then
                { echo '//go:build !windows'; echo; cat "$src/tailscale.go"; } > "$src/tailscale.go.new"
                mv "$src/tailscale.go.new" "$src/tailscale.go"
            fi
            # fd_other.go's socketpair dance is Unix-only too; the Windows build
            # never calls it (tailscale_windows.go has its own hand-off).
            if grep -q '^//go:build !linux$' "$src/fd_other.go"; then
                sed -i 's|^//go:build !linux$|//go:build !linux \&\& !windows|' "$src/fd_other.go"
            fi
            mkdir -p "$CACHE/wincompat/sys"
            cp "$REPO_ROOT/crates/rhydesk-tsnet/windows/wincompat/sys/socket.h" \
                "$CACHE/wincompat/sys/"
        fi
        # GOARM only matters for GOARCH=arm; 7 is the app's ABI (armeabi-v7a).
        if [ "$goarch" = "arm" ]; then export GOARM=7; fi
        # The Windows compat include (the one-line sys/socket.h stub) shadows
        # glibc's on every target that gets it, so it rides on the Windows
        # build alone - the Unix targets compile against the real headers.
        local cflags=""
        if [ "$goos" = "windows" ]; then cflags="-I$CACHE/wincompat"; fi
        env CGO_ENABLED=1 GOOS="$goos" GOARCH="$goarch" CC="$cc" \
            CGO_CFLAGS="$cflags" \
            "$GO" build -buildmode=c-shared -ldflags="-w -s" -o "$lib.part"
        mv "$lib.part" "$lib"
    )
    # The c-shared build also emits a header; keep it beside the library so the
    # ABI is self-describing.
    [ -f "$src/tailscale.h" ] && cp "$src/tailscale.h" "$dest/" 2>/dev/null || true
    if [ "$goos" = "windows" ]; then
        win_import_lib "$cc" "$lib" "$dest"
    fi
    echo "build-tsnet: $abi -> $lib ($(stat -c%s "$lib") bytes)"
}

# Go's c-shared build on Windows emits the DLL and nothing else; the MSVC link
# in package-windows.ps1 needs an import library (-l dylib=tailscale resolves to
# tailscale.lib). One is generated from the DLL's own export table, so the names
# can never drift from what the DLL really exports.
win_import_lib() {  # cc dll dest
    local cc="$1" lib="$2" dest="$3"
    local dlltool="${cc%gcc}dlltool"
    command -v "$dlltool" >/dev/null 2>&1 || {
        echo "build-tsnet: no $dlltool - the Windows ABI ships without an import library" >&2
        return 0
    }
    command -v objdump >/dev/null 2>&1 || {
        echo "build-tsnet: no objdump - the Windows ABI ships without an import library" >&2
        return 0
    }
    local def="$dest/tailscale.def"
    {
        echo "LIBRARY $(basename "$lib")"
        echo "EXPORTS"
        objdump -p "$lib" \
            | awk '/Ordinal\/Name/{f=1;next} f && $1 ~ /^\[/{print $NF}' \
            | sort -u
    } > "$def"
    if [ ! -s "$def" ]; then
        echo "build-tsnet: no exports found in $lib - no import library" >&2
        rm -f "$def"
        return 0
    fi
    "$dlltool" -D "$(basename "$lib")" -d "$def" -l "$dest/tailscale.lib" --output-lib "$dest/tailscale.lib"
    rm -f "$def"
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

# The Windows ABI is built with mingw-w64 (task rk3m): on a Windows runner that
# is the gcc in PATH, on Linux the cross compiler. RHYDESK_WIN_CC and
# RHYDESK_WIN_CC_X86 override them.
case "$(uname -s)" in
    MINGW* | MSYS*) WIN_CC="${RHYDESK_WIN_CC:-gcc}" ;;
    *) WIN_CC="${RHYDESK_WIN_CC:-x86_64-w64-mingw32-gcc}" ;;
esac

if want x86_64-linux; then
    build_target x86_64-linux linux amd64 cc libtailscale.so
fi
if want aarch64-linux-android; then
    build_target aarch64-linux-android android arm64 "$NDK_BIN/aarch64-linux-android24-clang" libtailscale.so
fi
if want armv7-linux-androideabi; then
    build_target armv7-linux-androideabi android arm "$NDK_BIN/armv7a-linux-androideabi24-clang" libtailscale.so
fi
if want x86_64-linux-android; then
    build_target x86_64-linux-android android amd64 "$NDK_BIN/x86_64-linux-android24-clang" libtailscale.so
fi
if want x86_64-windows; then
    command -v "$WIN_CC" >/dev/null 2>&1 || {
        echo "build-tsnet: no mingw-w64 cc for the Windows ABI ($WIN_CC); set RHYDESK_WIN_CC" >&2
        exit 1
    }
    build_target x86_64-windows windows amd64 "$WIN_CC" tailscale.dll
fi
if want i686-windows; then
    WIN_CC_X86="${RHYDESK_WIN_CC_X86:-i686-w64-mingw32-gcc}"
    command -v "$WIN_CC_X86" >/dev/null 2>&1 || {
        echo "build-tsnet: no 32-bit mingw-w64 cc ($WIN_CC_X86); set RHYDESK_WIN_CC_X86" >&2
        exit 1
    }
    build_target i686-windows windows 386 "$WIN_CC_X86" tailscale.dll
fi

echo "build-tsnet: done (libtailscale $TS_VERSION from commit $COMMIT)"