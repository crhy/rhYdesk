#!/usr/bin/env bash
# check-apk-abis.sh (task rd56): fail unless an APK carries, for every phone
# ABI, the three native libraries a person needs on a real phone.
#
# A phone APK is only installable-and-runnable when it carries, per ABI:
#   libflutter.so      the Flutter engine
#   libapp.so          the Dart application
#   librhydesk_ffi.so  the Rust bridge, staged by app/scripts/build-android-libs.sh
#   libtailscale.so    the embedded tsnet mesh client (task rd58b), also staged
#                      by app/scripts/build-android-libs.sh from the pinned
#                      libtailscale build: without it the app has no mesh to
#                      join, and the whole point of the phone app is that it
#                      joins the owner's Headscale itself (no Tailscale app).
# The ABIs are arm64-v8a, armeabi-v7a and x86_64 - the set
# app/scripts/build-android-libs.sh stages the bridge into. The failure
# names each missing lib/<abi>/<lib> entry so a partial build is never
# mistaken for the release (issue #21: an earlier test APK carried x86_64
# only and "silently crashed" on a real phone).
#
# An emulator-only build (`flutter build apk --release --target-platform
# android-x64`) legitimately carries x86_64 alone; it must be named
# *-emulator-x64.apk, and for that name only the x86_64 entries are
# required. The release workflow (.github/workflows/release.yml) and the
# installed-app acceptance script (scripts/installed-app-acceptance) both
# call this script, so one naming rule gates both.
#
# A per-ABI split APK carries one ABI only, so the ABIs to check can be named
# after the file (task rk6 step 7): every named ABI still needs all four
# libraries. Without them the rule above applies.
#
# Usage: scripts/check-apk-abis.sh <apk> [ABI ...]
set -euo pipefail

if [ "$#" -lt 1 ]; then
    echo "usage: scripts/check-apk-abis.sh <apk> [ABI ...]" >&2
    exit 2
fi
apk="$1"
shift
if [ ! -f "$apk" ]; then
    echo "error: $apk does not exist" >&2
    exit 2
fi

name="$(basename -- "$apk")"
libs=(libflutter.so libapp.so librhydesk_ffi.so libtailscale.so)
if [ "$#" -gt 0 ]; then
    abis=("$@")
elif [[ "$name" == *-emulator-x64.apk ]]; then
    # Emulator-only build: x86_64 alone, by the naming rule above.
    abis=(x86_64)
else
    abis=(arm64-v8a armeabi-v7a x86_64)
fi

if ! listing="$(unzip -l "$apk" 2>/dev/null)"; then
    echo "error: $apk is not a readable zip/APK" >&2
    exit 2
fi

missing=0
for abi in "${abis[@]}"; do
    for lib in "${libs[@]}"; do
        entry="lib/$abi/$lib"
        if ! awk '{print $NF}' <<<"$listing" | grep -qx "$entry"; then
            echo "error: $name is missing $entry" >&2
            missing=1
        fi
    done
done
if [ "$missing" -ne 0 ]; then
    echo "error: $apk does not carry every native library for ${abis[*]}" >&2
    exit 1
fi

echo "ok: $name carries libflutter.so, libapp.so, librhydesk_ffi.so and the tsnet mesh client libtailscale.so for ${abis[*]}"