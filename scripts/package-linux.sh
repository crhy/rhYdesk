#!/usr/bin/env bash
# package-linux.sh (task rd19): build the rhYdesk Linux release artefacts.
#
# Produces, in build/release/ (ignored by git):
#   rhydesk-<version>-linux-x86_64.tar.gz   the payload tree (usr/ + etc/) plus
#                                           an INSTALL note
#   rhydesk_<version>_amd64.deb             the same tree installed system-wide:
#                                           /usr/bin/rhydesk (CLI) and
#                                           /usr/bin/rhydeskd (daemon) on PATH,
#                                           the app under /usr/lib/rhydesk/, the
#                                           XDG autostart entry and the sysvinit
#                                           script; the service is NOT started
#                                           automatically (attended desktop use
#                                           goes through the autostart entry;
#                                           the init script is for a headless
#                                           boot and is enabled by hand)
# Both payloads bundle their own libvpx (usr/lib/rhydesk/lib/) and ship
# /usr/bin/rhydesk-meshd plus the headscale and tailscaled init scripts, so a
# fresh install carries the mesh owner setup (issue #30); the owner is off by
# default and nothing starts it automatically.
#   SHA256SUMS                              one line per artefact
#
# Why .deb + tar.gz and not Flatpak/AppImage: Spaced Linux is sysvinit-only and
# the release gate (scripts/vm/two-vm-gate.sh) exercises the bare rhydesk and
# rhydeskd binaries on Spaced outside any sandbox, in VMs with no internet - so
# the packaged artefacts must be exactly those binaries, and a sandboxed runtime
# (a Flatpak runtime download) cannot be fetched inside the isolated gate VMs.
# The repo already ships the proven sysvinit + XDG autostart packaging
# (packaging/sysvinit, packaging/xdg-autostart), which runs on Spaced/Devuan
# without systemd.
#
# The release workflow (.github/workflows/release.yml) runs this same script, so
# CI artefacts and local artefacts come from one build. Inputs: cargo (release
# binaries rhydesk, rhydeskd and the librhydesk_ffi.so cdylib) and flutter (the
# desktop bundle). Build output stays in target/ (ignored); the checkout's
# target/ may be a symlink to a bigger disk.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

if [ "$(uname -m)" != "x86_64" ]; then
    echo "error: 0.1.0 ships x86_64 only (uname -m = $(uname -m))" >&2
    exit 1
fi

version="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)"
if [ -z "$version" ]; then
    echo "error: no workspace version in Cargo.toml" >&2
    exit 1
fi
# The app shows its own version and the commit it was built from (task rk4):
# the pubspec version (0.1.0+2) for the app, the workspace version for the
# daemon (embedded in rhydeskd by its build.rs), and the short commit for both.
app_version="$(sed -n 's/^version: \([^[:space:]]*\).*/\1/p' app/pubspec.yaml | head -1)"
if [ -z "$app_version" ]; then
    echo "error: no version in app/pubspec.yaml" >&2
    exit 1
fi
commit="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"

# Increment the Debian revision when publishing another build of the same
# workspace version. A filename alone does not affect APT upgrade ordering.
revision=${RHYDESK_DEB_REVISION:-2}
if [[ ! "$revision" =~ ^[1-9][0-9]*$ ]]; then
    echo "error: RHYDESK_DEB_REVISION must be a positive integer" >&2
    exit 1
fi
deb_version="$version-$revision"

if [ -n "${FLUTTER:-}" ]; then
    flutter="$FLUTTER"
elif command -v flutter >/dev/null 2>&1; then
    flutter="$(command -v flutter)"
else
    flutter="$HOME/flutter/bin/flutter"
fi

out="build/release"
stage="$out/stage"
rm -rf "$out"
mkdir -p "$out"

echo "== building the Rust release binaries =="
# The payload bundles its own libvpx (below) and every binary carries an
# $ORIGIN rpath, so neither the archive nor the .deb depends on the builder's
# libvpx SONAME (issue #30): the payload's lib/ is searched before the system's.
rpath='-C link-arg=-Wl,-rpath,$ORIGIN -C link-arg=-Wl,-rpath,$ORIGIN/lib -C link-arg=-Wl,-rpath,$ORIGIN/../lib/rhydesk/lib'
RUSTFLAGS="$rpath" cargo build --release --bin rhydesk --bin rhydeskd --bin rhydesk-meshd
RUSTFLAGS="$rpath" cargo build --release -p rhydesk-ffi
for f in target/release/rhydesk target/release/rhydeskd target/release/rhydesk-meshd \
    target/release/librhydesk_ffi.so; do
    if [ ! -f "$f" ]; then
        echo "error: $f missing after cargo build" >&2
        exit 1
    fi
done

echo "== building the Flutter desktop bundle =="
( cd app && "$flutter" build linux \
    --dart-define=RHYDESK_VERSION="$app_version" \
    --dart-define=RHYDESK_COMMIT="$commit" )
bundle="app/build/linux/x64/release/bundle"
if [ ! -x "$bundle/rhydesk" ]; then
    echo "error: $bundle/rhydesk missing after flutter build" >&2
    exit 1
fi
# The bridge sits beside the executable, which the bundle's RUNPATH
# ($ORIGIN/lib) searches; build-app.sh does the same for a dev bundle.
mkdir -p "$bundle/lib"
cp -f target/release/librhydesk_ffi.so "$bundle/lib/"

echo "== assembling the payload =="
rm -rf "$stage"
mkdir -p "$stage/usr/bin" "$stage/usr/lib/rhydesk" "$stage/usr/share/applications" \
    "$stage/etc/init.d" "$stage/etc/xdg/autostart"
install -m 0755 target/release/rhydesk "$stage/usr/bin/rhydesk"
install -m 0755 target/release/rhydeskd "$stage/usr/bin/rhydeskd"
install -m 0755 target/release/rhydesk-meshd "$stage/usr/bin/rhydesk-meshd"
# The mesh owner service scripts (issue #30): the owner PC runs the pinned
# Headscale through rhydesk-meshd, and its own client stays enrolled across
# reboots. Both are opt-in and ship as examples, never in /etc/init.d: a
# computer with its own Headscale or Tailscale has scripts under those very
# names, and the package would replace them and cut it off at the next boot.
install -D -m 0755 packaging/sysvinit/headscale "$stage/usr/share/rhydesk/init.d/headscale"
install -D -m 0755 packaging/sysvinit/tailscaled "$stage/usr/share/rhydesk/init.d/tailscaled"
install -m 0755 "$bundle/rhydesk" "$stage/usr/lib/rhydesk/rhydesk"
# The payload carries the libvpx the binaries actually link, beside them in
# lib/ (issue #30): the builder's SONAME is no longer a hard dependency.
vpx_lib="$(ldd target/release/rhydeskd | awk '/libvpx\.so/ {print $3; exit}')"
if [ -z "$vpx_lib" ] || [ ! -f "$vpx_lib" ]; then
    echo "error: cannot resolve the libvpx the daemon links" >&2
    exit 1
fi
install -m 0644 "$vpx_lib" "$bundle/lib/"
# The embedded mesh client (task rk3m): rhydeskd, the CLI and the app's bridge
# link libtailscale.so, so the payload carries it beside them. The /usr/bin
# binaries find it through their $ORIGIN/../lib/rhydesk/lib rpath and the app
# through $ORIGIN/lib; both land in the one lib/ directory copied below.
tsnet_so="build/tsnet/x86_64-linux/libtailscale.so"
if [ ! -f "$tsnet_so" ]; then
    echo "error: $tsnet_so missing; run scripts/build-tsnet.sh --only x86_64-linux first" >&2
    exit 1
fi
install -m 0644 "$tsnet_so" "$bundle/lib/"
cp -r "$bundle/lib" "$stage/usr/lib/rhydesk/lib"
if [ -d "$bundle/data" ]; then
    cp -r "$bundle/data" "$stage/usr/lib/rhydesk/data"
fi
install -m 0644 packaging/desktop/rhydesk.desktop \
    "$stage/usr/share/applications/rhydesk.desktop"
install -m 0644 packaging/xdg-autostart/rhydeskd.desktop \
    "$stage/etc/xdg/autostart/rhydeskd.desktop"
install -m 0755 packaging/sysvinit/rhydeskd "$stage/etc/init.d/rhydeskd"
# The application icon (rd45): the hicolor set from packaging/icons, so the
# .desktop Icon= line resolves under every icon theme that follows hicolor.
for icon in packaging/icons/hicolor/*/apps/*; do
    install -D -m 0644 "$icon" \
        "$stage/usr/share/icons/hicolor/${icon#packaging/icons/hicolor/}"
done
# The red warning's place (issue #40 step 3): the pinned DB-IP Country Lite
# database, fetched and sha256-verified here at build time and installed
# system-wide, where the daemon finds it offline. The repository carries no
# database file, and the daemon never asks a website at run time.
bash scripts/fetch-geolite.sh "build/geolite/dbip-country-lite.mmdb"
mkdir -p "$stage/usr/share/rhydesk"
install -m 0644 build/geolite/dbip-country-lite.mmdb \
    "$stage/usr/share/rhydesk/dbip-country-lite.mmdb"

echo "== building the .deb =="
mkdir -p "$stage/DEBIAN"
# libvpx is bundled in the payload (above), so the .deb does not depend on the
# builder's libvpx package: libvpx12 on Spaced/Devuan, libvpx9 on Mint/Ubuntu.
# GTK3 and the X11 libraries still come from the system; their package names
# differ per distribution (libgtk-3-0t64 on Spaced, libgtk-3-0 on Mint 22 /
# Ubuntu 22.04), which the per-distribution builds (issue #30) address.
cat > "$stage/DEBIAN/control" <<EOF
Package: rhydesk
Version: $deb_version
Architecture: amd64
Maintainer: rhYdesk <crhy@users.noreply.github.com>
Section: utils
Priority: optional
License: LicenseRef-rhY-1.0 OR GPL-3.0-or-later
Depends: libc6, libgcc-s1, libstdc++6, libgtk-3-0t64, libx11-6, libxext6, libxtst6, libxdamage1
Recommends: zenity
Description: Remote desktop between your own computers, with no servers
 rhYdesk pairs your own machines with a single-use QR code or twelve words,
 the host approves every device, and sessions run direct over TCP with no
 relay, no directory and no telemetry. The daemon starts from the XDG
 autostart entry inside a desktop session, or from /etc/init.d/rhydeskd for
 a headless boot. Spaced Linux is sysvinit-only; nothing here needs systemd.
EOF
# Files under /etc belong to the administrator: dpkg keeps their changes.
printf '%s\n' /etc/init.d/rhydeskd /etc/xdg/autostart/rhydeskd.desktop \
    > "$stage/DEBIAN/conffiles"
# Test builds up to 0.1.0-10 owned the two mesh scripts in /etc/init.d. dpkg
# deletes them on the upgrade that drops them, so they are put aside and back:
# a computer that starts its mesh with them must still start it.
#
# The plain 0.1.0 and the test builds shipped /etc/init.d/rhydeskd and
# /etc/xdg/autostart/rhydeskd.desktop without declaring them as conffiles
# (or not at all), so upgrading to a package that does declare them makes
# dpkg ask about files nobody changed (rhY's laptop, 23 December). When the
# file on disk has the checksum of one an earlier package shipped, it is
# removed silently and the new package installs its own copy; a file the
# administrator changed matches none of them and dpkg asks as usual.
# The two checksum pairs are the pre- and post-supervise (b84e387) versions
# of the two files, which is every version any earlier package shipped.
cat > "$stage/DEBIAN/preinst" <<'EOF'
#!/bin/sh
silent_replace() {
    file="$1"
    shift
    [ -f "$file" ] || return 0
    disk=$(md5sum "$file" | cut -d' ' -f1)
    for known in "$@"; do
        if [ "$disk" = "$known" ]; then
            rm -f "$file"
            return 0
        fi
    done
    return 0
}
if [ "$1" = upgrade ]; then
    for name in headscale tailscaled; do
        script="${DPKG_ROOT:-}/etc/init.d/$name"
        [ ! -f "$script" ] || cp -p "$script" "$script.rhydesk-keep"
    done
    root="${DPKG_ROOT:-}"
    silent_replace "$root/etc/init.d/rhydeskd" \
        37bcf545c99e8ecea08634df09570d78 \
        61c18f2044ca19729915cfd023c60b5d
    silent_replace "$root/etc/xdg/autostart/rhydeskd.desktop" \
        5b4da2e8f4b297b6952e67796e72ef59 \
        0606f32be8fa845ee9016118ed06206e
fi
exit 0
EOF
chmod 0755 "$stage/DEBIAN/preinst"
cat > "$stage/DEBIAN/postinst" <<'EOF'
#!/bin/sh
for name in headscale tailscaled; do
    script="${DPKG_ROOT:-}/etc/init.d/$name"
    [ -f "$script.rhydesk-keep" ] || continue
    [ -e "$script" ] || cp -p "$script.rhydesk-keep" "$script"
    rm -f "$script.rhydesk-keep"
done
# Attended desktop use runs the daemon from the XDG autostart entry (installed
# with the package), as the logged-in user. The sysvinit script is for a
# headless boot and is deliberately NOT enabled automatically: two daemons on
# port 21001 would conflict. Enable it by hand when wanted:
#   update-rc.d rhydeskd defaults && /etc/init.d/rhydeskd start
echo "rhydesk installed."
echo "  Desktop session: the host daemon starts from the XDG autostart entry."
echo "  Headless boot (not enabled automatically):"
echo "    update-rc.d rhydeskd defaults && /etc/init.d/rhydeskd start"
echo "  Mesh owner (optional, off by default): rhydesk-meshd check lists the"
echo "    prerequisites; /usr/share/rhydesk/init.d/ has the boot scripts."
exit 0
EOF
chmod 0755 "$stage/DEBIAN/postinst"
cat > "$stage/DEBIAN/postrm" <<'EOF'
#!/bin/sh
case "$1" in
    remove|purge|failed-upgrade)
        if [ -x /etc/init.d/rhydeskd ]; then
            /etc/init.d/rhydeskd stop >/dev/null 2>&1 || true
            update-rc.d -f rhydeskd remove >/dev/null 2>&1 || true
        fi
        ;;
esac
exit 0
EOF
chmod 0755 "$stage/DEBIAN/postrm"
( cd "$stage" && find usr etc -type f -print0 | sort -z | xargs -0 -r md5sum ) \
    > "$stage/DEBIAN/md5sums"
dpkg-deb --build --root-owner-group "$stage" "$out/rhydesk_${deb_version}_amd64.deb"

echo "== building the tar.gz =="
cat > "$out/INSTALL" <<EOF
rhYdesk $version - Linux x86_64

This tree is exactly what rhydesk_${deb_version}_amd64.deb installs.
It bundles its own libvpx and the embedded mesh client libtailscale.so
(usr/lib/rhydesk/lib/), so it depends on neither the system's libvpx SONAME
nor a separate Tailscale install; GTK3 and the X11 libraries still come from
the system. If a library is missing, install it: on Spaced/Devuan

    apt install libgtk-3-0t64 libx11-6 libxext6 libxtst6 libxdamage1

on Mint/Ubuntu the GTK3 package is libgtk-3-0. The package and this tree are
x86-64 only; on another architecture dpkg reports the architecture mismatch.

Prefer the .deb:

    sudo apt install ./rhydesk_${deb_version}_amd64.deb

Or install this tree by hand:

    cp -a usr /
    install -m 0644 etc/xdg/autostart/rhydeskd.desktop /etc/xdg/autostart/
    install -m 0755 etc/init.d/rhydeskd /etc/init.d/rhydeskd   # headless only
    install -m 0755 usr/share/rhydesk/init.d/headscale /etc/init.d/headscale   # mesh owner only

Then:
  - the app: /usr/lib/rhydesk/rhydesk (menu entry "rhYdesk"),
  - the CLI: rhydesk (on PATH; the app finds it there or via RHYDESK_BIN_DIR),
  - the daemon: rhydeskd (on PATH; starts from the autostart entry, or
    /etc/init.d/rhydeskd start for a headless boot).
  - the mesh owner (optional, off by default): rhydesk-meshd (on PATH).
    rhydesk-meshd check lists its prerequisites with their fixes; the owner
    setup and the create-vs-join distinction are in docs/MESH.md.
  - joining a mesh (optional): the daemon and app carry the mesh client, so a
    member needs no Tailscale install - rhydesk mesh join <server> <key> with
    the owner's single-use invite enrols this machine (docs/MESH.md).

Running straight from the unpacked tree (no install):

    RHYDESK_BIN_DIR=\$PWD/usr/bin usr/lib/rhydesk/rhydesk

The bridge librhydesk_ffi.so and the bundled libvpx sit beside the app in
lib/, which the executable's RUNPATH (\$ORIGIN/lib) searches; the CLI and the
daemon find them through their \$ORIGIN rpaths.
EOF
tarball_dir="$out/rhydesk-${version}-linux-x86_64"
rm -rf "$tarball_dir"
mkdir -p "$tarball_dir"
cp -a "$stage/usr" "$stage/etc" "$tarball_dir/"
cp "$out/INSTALL" "$tarball_dir/INSTALL"
tar -czf "$out/rhydesk-${version}-linux-x86_64.tar.gz" -C "$out" "rhydesk-${version}-linux-x86_64"
rm -rf "$tarball_dir" "$stage"

echo "== writing SHA256SUMS =="
( cd "$out" && sha256sum \
    "rhydesk-${version}-linux-x86_64.tar.gz" \
    "rhydesk_${deb_version}_amd64.deb" > SHA256SUMS )

echo "done: $out"
ls -l "$out"