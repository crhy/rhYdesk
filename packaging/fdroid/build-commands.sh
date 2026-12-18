#!/bin/sh
# build-commands.sh (task rd43): the exact commands F-Droid runs to produce the
# unsigned rhYdesk Wallet release APK from source. The fdroiddata recipe
# (packaging/fdroid/dev.rhydesk.wallet.yml) uses these verbatim, so a change
# here is a change to what F-Droid will run.
#
# The build is fully from source: no prebuilt .so, no prebuilt APK, no gradle
# cache and no pub cache are carried in the repository. Every toolchain is
# installed fresh by the recipe (rustup with the three Android targets, the
# Flutter 3.50.1 srclib, NDK r28, a JDK); this script only drives the builds.
#
# Inputs the recipe provides in the environment:
#   RUSTUP_HOME / CARGO_HOME   the rustup toolchain with the three Android
#                              targets installed (aarch64-linux-android,
#                              armv7-linux-androideabi, x86_64-linux-android)
#   CARGO_TARGET_DIR           cargo output directory
#   RHYDESK_ANDROID_SCRATCH    cache for the libvpx sources and builds
#   ANDROID_HOME               the Android SDK (with NDK r28 under ndk/)
#   FLUTTER                    the Flutter 3.50.1 checkout (fdroiddata srclib
#                              flutter@3.50.1, referenced as $$FLUTTER$$)
#   JAVA_HOME                  a JDK (AGP 9.3's lint needs JDK 21; see notes)
#   PUB_CACHE                  a fresh pub cache
#   GRADLE_USER_HOME           a fresh gradle home
#
# The script is run from the repository root, which fdroiddata has checked out
# at the v0.1.0 tag. It is idempotent: a cached libvpx is reused, so a re-run
# only pays for what changed.
set -eu

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$repo_root"

# 1. The Rust bridge and its static libvpx, for all three phone ABIs. This
#    stages app/android/app/src/main/jniLibs/<abi>/librhydesk_ffi.so. The F-Droid
#    recipe installs rustup and the three Android targets before this runs.
RUSTUP_HOME="${RUSTUP_HOME:?set RUSTUP_HOME to the rustup toolchain}" \
CARGO_HOME="${CARGO_HOME:?set CARGO_HOME to the cargo home}" \
CARGO_TARGET_DIR="${CARGO_TARGET_DIR:?set CARGO_TARGET_DIR}" \
RHYDESK_ANDROID_SCRATCH="${RHYDESK_ANDROID_SCRATCH:?set RHYDESK_ANDROID_SCRATCH}" \
ANDROID_HOME="${ANDROID_HOME:?set ANDROID_HOME to the Android SDK}" \
    bash app/scripts/build-android-libs.sh

# 2. The unsigned release APK for all three ABIs. F-Droid signs it with the
#    F-Droid key afterwards, so no keystore is read here and key.properties is
#    absent. The pub and gradle caches are fresh, so nothing is carried in.
cd app
PUB_CACHE="${PUB_CACHE:?set PUB_CACHE to a fresh pub cache}" \
GRADLE_USER_HOME="${GRADLE_USER_HOME:?set GRADLE_USER_HOME to a fresh gradle home}" \
JAVA_HOME="${JAVA_HOME:?set JAVA_HOME to a JDK (AGP 9.3 lint needs JDK 21)}" \
ANDROID_HOME="$ANDROID_HOME" \
    "$FLUTTER/bin/flutter" build apk --release

# The result lands in app/build/app/outputs/flutter-apk/app-release.apk. The
# recipe's `output` names that path so F-Droid picks it up.