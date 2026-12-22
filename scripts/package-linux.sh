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
cargo build --release --bin rhydesk --bin rhydeskd
cargo build --release -p rhydesk-ffi
for f in target/release/rhydesk target/release/rhydeskd target/release/librhydesk_ffi.so; do
    if [ ! -f "$f" ]; then
        echo "error: $f missing after cargo build" >&2
        exit 1
    fi
done

echo "== building the Flutter desktop bundle =="
( cd app && "$flutter" build linux )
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
install -m 0755 "$bundle/rhydesk" "$stage/usr/lib/rhydesk/rhydesk"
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

echo "== building the .deb =="
mkdir -p "$stage/DEBIAN"
# The libvpx package is whichever one provides the soname the daemon actually
# links: libvpx12 on Spaced/Devuan, libvpx9 on Linux Mint 22 / Ubuntu 24.04.
# A hard-coded name made the .deb uninstallable on one of them.
vpx_so="$(ldd target/release/rhydeskd | awk '/libvpx\.so/ {print $3; exit}')"
if [ -z "$vpx_so" ]; then
    echo "error: target/release/rhydeskd does not link libvpx" >&2
    exit 1
fi
vpx_pkg="$(dpkg-query -S "$(readlink -f "$vpx_so")" | head -1 | cut -d: -f1)"
if [ -z "$vpx_pkg" ]; then
    echo "error: no installed package provides $vpx_so" >&2
    exit 1
fi
cat > "$stage/DEBIAN/control" <<EOF
Package: rhydesk
Version: $deb_version
Architecture: amd64
Maintainer: rhYdesk <crhy@users.noreply.github.com>
Section: utils
Priority: optional
Depends: libc6, libgcc-s1, libstdc++6, libgtk-3-0t64, $vpx_pkg, libx11-6, libxext6, libxtst6
Recommends: zenity
Description: Remote desktop between your own computers, with no servers
 rhYdesk pairs your own machines with a single-use QR code or twelve words,
 the host approves every device, and sessions run direct over TCP with no
 relay, no directory and no telemetry. The daemon starts from the XDG
 autostart entry inside a desktop session, or from /etc/init.d/rhydeskd for
 a headless boot. Spaced Linux is sysvinit-only; nothing here needs systemd.
EOF
cat > "$stage/DEBIAN/postinst" <<'EOF'
#!/bin/sh
# Attended desktop use runs the daemon from the XDG autostart entry (installed
# with the package), as the logged-in user. The sysvinit script is for a
# headless boot and is deliberately NOT enabled automatically: two daemons on
# port 21001 would conflict. Enable it by hand when wanted:
#   update-rc.d rhydeskd defaults && /etc/init.d/rhydeskd start
echo "rhydesk installed."
echo "  Desktop session: the host daemon starts from the XDG autostart entry."
echo "  Headless boot (not enabled automatically):"
echo "    update-rc.d rhydeskd defaults && /etc/init.d/rhydeskd start"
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

Prefer the .deb:

    sudo apt install ./rhydesk_${deb_version}_amd64.deb

Or install this tree by hand:

    cp -a usr /
    install -m 0644 etc/xdg/autostart/rhydeskd.desktop /etc/xdg/autostart/
    install -m 0755 etc/init.d/rhydeskd /etc/init.d/rhydeskd   # headless only

Then:
  - the app: /usr/lib/rhydesk/rhydesk (menu entry "rhYdesk"),
  - the CLI: rhydesk (on PATH; the app finds it there or via RHYDESK_BIN_DIR),
  - the daemon: rhydeskd (on PATH; starts from the autostart entry, or
    /etc/init.d/rhydeskd start for a headless boot).

Running straight from the unpacked tree (no install):

    RHYDESK_BIN_DIR=\$PWD/usr/bin usr/lib/rhydesk/rhydesk

The bridge librhydesk_ffi.so sits beside the app in lib/, which the
executable's RUNPATH (\$ORIGIN/lib) searches.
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