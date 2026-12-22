#!/usr/bin/env bash
# Build the rhYdesk Android bridge for all three phone ABIs and stage it into jniLibs.
#
# The phone-side session decodes VP8/VP9 frames through rhydesk-session's libvpx
# FFI, so librhydesk_ffi.so links libvpx statically. This script builds static
# libvpx 1.17.0 (the version Debian ships) with the NDK clang for each ABI when
# it is not already cached, cargo-builds the bridge for each target, and copies
# the stripped .so into app/android/app/src/main/jniLibs/<abi>/.
#
# It also stages the embedded mesh client's libtailscale.so (task rd58b) into
# the same jniLibs directories: scripts/build-tsnet.sh builds it from the
# pinned libtailscale source first, and the phone's tsnet node loads it from
# the APK's own native lib directory - the app joins the owner's Headscale
# itself, with no Tailscale app and no VPN permission.
#
# Requirements: an Android SDK with an NDK (ANDROID_HOME or NDK_HOME), a rustup
# toolchain with aarch64-linux-android, armv7-linux-androideabi and
# x86_64-linux-android installed (RUSTUP_HOME and CARGO_HOME, or rustup on
# PATH), and nasm or yasm for the x86_64 ABI (fetched into the scratch
# directory when missing).
#
# Environment:
#   RHYDESK_ANDROID_SCRATCH  cache for libvpx sources and builds (default: repo build/android)
#   CARGO_TARGET_DIR         cargo output directory (default: repo target/)
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
scratch="${RHYDESK_ANDROID_SCRATCH:-$repo_root/build/android}"
target_dir="${CARGO_TARGET_DIR:-$repo_root/target}"
jni="$repo_root/app/android/app/src/main/jniLibs"
libvpx_version="1.17.0"

if [ -n "${RUSTUP_HOME:-}" ] && [ -n "${CARGO_HOME:-}" ]; then
    cargo="$CARGO_HOME/bin/cargo"
    rustup="$CARGO_HOME/bin/rustup"
elif command -v rustup >/dev/null 2>&1; then
    rustup="$(command -v rustup)"
    cargo="$(command -v cargo)"
else
    echo "error: no rustup toolchain found; set RUSTUP_HOME and CARGO_HOME" >&2
    exit 1
fi

sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}}"
if [ -n "${NDK_HOME:-}" ]; then
    ndk="$NDK_HOME"
else
    ndk="$(ls -d "$sdk"/ndk/* 2>/dev/null | sort -V | tail -1 || true)"
fi
if [ -z "$ndk" ] || [ ! -d "$ndk" ]; then
    echo "error: no NDK under $sdk/ndk; set NDK_HOME" >&2
    exit 1
fi
ndk_bin="$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin"

# flutter_rust_bridge pulls dart-sys, whose build script compiles a C file with
# cc-rs. cc-rs looks for the NDK toolchain under standalone-toolchain names, so
# stage wrapper shims for both ABIs (the NDK clang driver resolves its own
# directory from $0, so a symlink would break it) and point ANDROID_NDK_HOME
# at the NDK.
echo "== staging NDK clang shims for cc-rs =="
rm -rf "$scratch/ndk-shim"
mkdir -p "$scratch/ndk-shim"
make_shim() {
    printf '#!/bin/sh\nexec "%s" "$@"\n' "$2" > "$scratch/ndk-shim/$1"
    chmod +x "$scratch/ndk-shim/$1"
}
make_shim "aarch64-linux-android-clang" "$ndk_bin/aarch64-linux-android24-clang"
make_shim "aarch64-linux-android-clang++" "$ndk_bin/aarch64-linux-android24-clang++"
make_shim "aarch64-linux-android-ar" "$ndk_bin/llvm-ar"
make_shim "aarch64-linux-android-ranlib" "$ndk_bin/llvm-ranlib"
make_shim "x86_64-linux-android-clang" "$ndk_bin/x86_64-linux-android24-clang"
make_shim "x86_64-linux-android-clang++" "$ndk_bin/x86_64-linux-android24-clang++"
make_shim "x86_64-linux-android-ar" "$ndk_bin/llvm-ar"
make_shim "x86_64-linux-android-ranlib" "$ndk_bin/llvm-ranlib"
# cc-rs probes the armv7 target under the `arm-` standalone-toolchain name, not
# the `armv7-` one the NDK driver uses.
make_shim "arm-linux-androideabi-clang" "$ndk_bin/armv7a-linux-androideabi24-clang"
make_shim "arm-linux-androideabi-clang++" "$ndk_bin/armv7a-linux-androideabi24-clang++"
make_shim "arm-linux-androideabi-ar" "$ndk_bin/llvm-ar"
make_shim "arm-linux-androideabi-ranlib" "$ndk_bin/llvm-ranlib"
export PATH="$scratch/ndk-shim:$PATH"
export ANDROID_NDK_HOME="$ndk"
export ANDROID_NDK_ROOT="$ndk"

echo "== checking the cross targets are installed =="
installed="$("$rustup" target list --installed)"
for t in aarch64-linux-android armv7-linux-androideabi x86_64-linux-android; do
    if ! grep -qx "$t" <<<"$installed"; then
        echo "error: target $t is not installed; run rustup target add $t" >&2
        exit 1
    fi
    echo "  ok: $t"
done

# The embedded mesh client must be built before the bridge is staged: the APK
# carries libtailscale.so beside librhydesk_ffi.so (task rd58b), and a missing
# .so fails here with the fix, not minutes later at the APK ABI check.
echo "== checking the embedded mesh client is built =="
for t in aarch64-linux-android armv7-linux-androideabi x86_64-linux-android; do
    if [ ! -f "$repo_root/build/tsnet/$t/libtailscale.so" ]; then
        echo "error: build/tsnet/$t/libtailscale.so is missing; run bash scripts/build-tsnet.sh first" >&2
        exit 1
    fi
    echo "  ok: $t"
done

if ! command -v nasm >/dev/null 2>&1 && ! command -v yasm >/dev/null 2>&1; then
    echo "== fetching nasm into $scratch/tools =="
    mkdir -p "$scratch/tools"
    (cd "$scratch/tools" && apt-get download nasm)
    dpkg-deb -x "$scratch"/tools/nasm_*.deb "$scratch/tools/root"
    export PATH="$scratch/tools/root/usr/bin:$PATH"
fi

build_libvpx() {
    abi="$1"
    configure_target="$2"
    api="$3"
    out="$scratch/vpx-$abi/libvpx.a"
    if [ -f "$out" ]; then
        echo "== libvpx $abi: using cached $out =="
        return
    fi
    src="$scratch/libvpx-$libvpx_version.orig.tar.gz"
    if [ ! -f "$src" ]; then
        echo "== downloading libvpx $libvpx_version source =="
        curl -fL --max-time 300 -o "$src" \
            "http://deb.debian.org/debian/pool/main/libv/libvpx/libvpx_${libvpx_version}.orig.tar.gz"
    fi
    build="$scratch/build-libvpx-$abi"
    rm -rf "$build"
    mkdir -p "$build"
    tar xzf "$src" -C "$build" --strip-components=1
    (
        cd "$build"
        # The NDK dropped the standalone GNU assembler in r24, and the host
        # `as` is x86, so the arm .S files are assembled by clang's internal
        # assembler (libvpx's configure recognises a *clang AS). x86_64 keeps
        # the auto-detected nasm.
        case "$configure_target" in
            arm*) export AS="$ndk_bin/$api-clang" ;;
        esac
        CFLAGS="-fPIC -Wno-error=implicit-function-declaration -Wno-implicit-function-declaration" \
            CC="$ndk_bin/$api-clang" CXX="$ndk_bin/$api-clang++" LD="$ndk_bin/$api-clang" \
            AR="$ndk_bin/llvm-ar" RANLIB="$ndk_bin/llvm-ranlib" NM="$ndk_bin/llvm-nm" \
            STRIP="$ndk_bin/llvm-strip" \
            sh ./configure --target="$configure_target" --disable-unit-tests --disable-tools \
            --disable-examples --disable-webm-io --disable-libyuv
        make -j"$(nproc)"
    )
    mkdir -p "$(dirname "$out")"
    cp "$build/libvpx.a" "$out"
    echo "== libvpx $abi: built $out =="
}

build_bridge() {
    abi="$1"
    jni_abi="$2"
    rust_target="$3"
    api="$4"
    vpx_dir="$5"
    triple_var="$(tr 'a-z-' 'A-Z_' <<<"$rust_target")"
    echo "== building librhydesk_ffi.so for $jni_abi ($rust_target) =="
    export "CARGO_TARGET_${triple_var}_LINKER=$ndk_bin/$api-clang"
    env "RHYDESK_VPX_DIR=$vpx_dir" "CFLAGS_${triple_var}=-fPIC" "$cargo" build --release -p rhydesk-ffi --target "$rust_target"
    so="$target_dir/$rust_target/release/librhydesk_ffi.so"
    if [ ! -f "$so" ]; then
        echo "error: $so not found after cargo build" >&2
        exit 1
    fi
    mkdir -p "$jni/$jni_abi"
    cp -f "$so" "$jni/$jni_abi/librhydesk_ffi.so"
    if [ -x "$ndk_bin/llvm-strip" ]; then
        "$ndk_bin/llvm-strip" --strip-unneeded "$jni/$jni_abi/librhydesk_ffi.so"
    fi
    sha256sum "$jni/$jni_abi/librhydesk_ffi.so"
}

# Stage the embedded mesh client's libtailscale.so (built by
# scripts/build-tsnet.sh from the pinned libtailscale source, task rd58b) into
# jniLibs beside the bridge: the phone's tsnet node loads it from the APK's
# own native lib directory at runtime, so the app joins the owner's Headscale
# itself - no Tailscale app, no VPN permission (the owner's rule, 2026-12-21).
stage_tsnet() {
    rust_target="$1"
    jni_abi="$2"
    src="$repo_root/build/tsnet/$rust_target/libtailscale.so"
    mkdir -p "$jni/$jni_abi"
    cp -f "$src" "$jni/$jni_abi/libtailscale.so"
    sha256sum "$jni/$jni_abi/libtailscale.so"
}

build_libvpx arm64 arm64-android-gcc aarch64-linux-android24
build_bridge arm64 arm64-v8a aarch64-linux-android aarch64-linux-android24 "$scratch/vpx-arm64"
stage_tsnet aarch64-linux-android arm64-v8a
build_libvpx armv7 armv7-android-gcc armv7a-linux-androideabi24
build_bridge armv7 armeabi-v7a armv7-linux-androideabi armv7a-linux-androideabi24 "$scratch/vpx-armv7"
stage_tsnet armv7-linux-androideabi armeabi-v7a
build_libvpx x86_64 x86_64-android-gcc x86_64-linux-android24
build_bridge x86_64 x86_64 x86_64-linux-android x86_64-linux-android24 "$scratch/vpx-x86_64"
stage_tsnet x86_64-linux-android x86_64

echo "done: $jni/{arm64-v8a,armeabi-v7a,x86_64}/librhydesk_ffi.so and libtailscale.so are staged"