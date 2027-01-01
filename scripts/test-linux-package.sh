#!/usr/bin/env bash
# test-linux-package.sh (task rk5 (c) and (d)): install the release .deb into
# an empty root with unshare -r dpkg - the way GitHub does it after the build -
# and prove what a daily computer gets:
#
#  - the Debian revision is higher than 11 (the installed 2026-12-17 build is
#    0.1.0-11; a filename alone does not order an APT upgrade);
#  - the administrator's own /etc/init.d/headscale and tailscaled stay byte for
#    byte the same on install, on upgrade from a package that owned them, and
#    on removal;
#  - rhydesk, rhydeskd, rhydesk-meshd, the app and the bridge find every
#    library they link (ldd: nothing "not found");
#  - the upgrade asks nothing (rhY's laptop, 23 December): a file whose md5 is
#    one an earlier package shipped is replaced silently with the new package's
#    copy; a file the administrator changed is kept.
#
# The "old" package is synthesised from the payload itself: version 0.1.0-10,
# owning /etc/init.d/headscale and tailscaled, and NOT tracking
# /etc/init.d/rhydeskd and /etc/xdg/autostart/rhydeskd.desktop - the state the
# plain 0.1.0-era builds on rhY's laptop left behind, which made dpkg ask about
# files nobody had changed.
#
# Usage: bash scripts/test-linux-package.sh [path-to.deb]
# Without an argument the newest build/release/rhydesk_0.1.0-*_amd64.deb is used.
set -eu

REPO_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$REPO_ROOT"

DEB="${1:-}"
if [ -z "$DEB" ]; then
    DEB=$(ls -t build/release/rhydesk_0.1.0-*_amd64.deb 2>/dev/null | head -1)
fi
if [ -z "$DEB" ] || [ ! -f "$DEB" ]; then
    echo "test-linux-package: no .deb given and none in build/release; run scripts/package-linux.sh first" >&2
    exit 1
fi

WORK="$REPO_ROOT/build/test-linux-package"
rm -rf "$WORK"
mkdir -p "$WORK/new" "$WORK/old-tree/usr/bin" "$WORK/old-tree/etc/init.d" \
    "$WORK/old-tree/etc/xdg/autostart" "$WORK/old-tree/DEBIAN"

# The revision must be higher than 11: the installed 2026-12-17 build is -11.
VERSION=$(dpkg-deb -f "$DEB" Version)
REVISION=${VERSION#*-}
case "$REVISION" in
    ''|*[!0-9]*) echo "test-linux-package: version $VERSION has no numeric revision" >&2; exit 1 ;;
esac
if [ "$REVISION" -le 11 ]; then
    echo "test-linux-package: revision $REVISION is not higher than 11 (the installed build)" >&2
    exit 1
fi
echo "== $DEB: version $VERSION, revision $REVISION > 11"

# The new payload's own bytes, for comparison after install.
dpkg-deb -x "$DEB" "$WORK/new"

# The old-era files the plain 0.1.0 build shipped (rd19, a95cdf1). Their md5
# must be the ones the package's preinst knows: 37bcf545... and 5b4da2e8...
cat > "$WORK/old-tree/etc/init.d/rhydeskd" <<'OLDINIT'
#!/bin/sh
### BEGIN INIT INFO
# Provides:          rhydeskd
# Required-Start:    $network $remote_fs $syslog
# Required-Stop:     $network $remote_fs $syslog
# Default-Start:     2 3 4 5
# Default-Stop:      0 1 6
# Short-Description: rhYdesk host daemon (consent, grants, live sessions)
# Description:       Optional headless service. Attended desktop operation is the
#                    XDG autostart entry (packaging/xdg-autostart), which runs
#                    rhydeskd as the logged-in user so capture, input and consent
#                    share that user's XDG identity and access store. This script
#                    is only for a system-wide headless boot; headless uses the
#                    stdio consent UI, and the GTK4 prompt appears when the daemon
#                    runs inside a desktop session.
### END INIT INFO

PATH=/sbin:/usr/sbin:/bin:/usr/bin
DAEMON=/usr/bin/rhydeskd
PIDFILE=${RHYDESKD_PIDFILE:-/run/rhydeskd.pid}
LOCKFILE=${RHYDESKD_LOCK:-/run/lock/rhydeskd.lock}
PORT=${RHYDESKD_PORT:-21001}
USER=${RHYDESKD_USER:-root}
DATA_DIR=${RHYDESKD_DATA_DIR:-/var/lib/rhydesk}

[ -x "$DAEMON" ] || exit 0

rhydeskd_running() {
    if [ -s "$PIDFILE" ]; then
        pid=$(cat "$PIDFILE" 2>/dev/null)
        if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
            return 0
        fi
    fi
    return 1
}

case "${1:-}" in
    start)
        # Serialise callers on a lock and skip when a daemon is already up, so
        # two starts cannot race and leave two daemons on the port.
        lock_dir=$(dirname "$LOCKFILE")
        [ -d "$lock_dir" ] || mkdir -p "$lock_dir"
        exec 8>"$LOCKFILE" || exit 1
        flock -w 30 8 || exit 1
        if rhydeskd_running; then
            exit 0
        fi
        # The identity vault lives under DATA_DIR; make sure it exists and is
        # owned by the account that runs the daemon.
        mkdir -p "$DATA_DIR"
        chown "$USER" "$DATA_DIR" 2>/dev/null || true
        # 8>&- keeps the daemon from inheriting the lock descriptor, which
        # would lock out every later start for the daemon's whole life.
        start-stop-daemon --start --quiet --oknodo --background --make-pidfile \
            --pidfile "$PIDFILE" --chuid "$USER" --exec "$DAEMON" \
            -- --port "$PORT" --data-dir "$DATA_DIR" 8>&- || exit 1
        ;;
    stop)
        start-stop-daemon --stop --quiet --oknodo --retry TERM/5/KILL/2 --pidfile "$PIDFILE" || exit 1
        rm -f "$PIDFILE"
        ;;
    restart|force-reload)
        "$0" stop
        "$0" start
        ;;
    status)
        if start-stop-daemon --status --pidfile "$PIDFILE"; then
            echo "rhydeskd is running."
        else
            echo "rhydeskd is not running."
            exit 3
        fi
        ;;
    *)
        echo "Usage: $0 {start|stop|restart|force-reload|status}" >&2
        exit 2
        ;;
esac
exit 0
OLDINIT
cat > "$WORK/old-tree/etc/xdg/autostart/rhydeskd.desktop" <<'OLDAUTOSTART'
[Desktop Entry]
Type=Application
Name=rhYdesk host
Comment=Let authorised peers view and control this machine
Exec=/usr/bin/rhydeskd
Terminal=false
Categories=Utility;
OLDAUTOSTART
# The old-era files the preinst knows carry no trailing newline; the heredoc
# adds one, so strip the last byte of each to reproduce the shipped bytes.
truncate -s -1 "$WORK/old-tree/etc/init.d/rhydeskd" \
    "$WORK/old-tree/etc/xdg/autostart/rhydeskd.desktop"
INIT_MD5=$(md5sum "$WORK/old-tree/etc/init.d/rhydeskd" | cut -d' ' -f1)
AUTO_MD5=$(md5sum "$WORK/old-tree/etc/xdg/autostart/rhydeskd.desktop" | cut -d' ' -f1)
if [ "$INIT_MD5" != "37bcf545c99e8ecea08634df09570d78" ] || [ "$AUTO_MD5" != "5b4da2e8f4b297b6952e67796e72ef59" ]; then
    echo "test-linux-package: the old-era files do not have the checksums the preinst knows ($INIT_MD5 / $AUTO_MD5)" >&2
    exit 1
fi

# The old package: owns the two mesh scripts in /etc/init.d (the test builds up
# to 0.1.0-10 did), carries the old-era daemon script and autostart entry as
# plain files it does not track in md5sums - the state that made dpkg ask.
cp "$WORK/new/usr/bin/rhydesk" "$WORK/new/usr/bin/rhydeskd" "$WORK/old-tree/usr/bin/"
cp packaging/sysvinit/headscale packaging/sysvinit/tailscaled "$WORK/old-tree/etc/init.d/"
cat > "$WORK/old-tree/DEBIAN/control" <<EOF
Package: rhydesk
Version: 0.1.0-10
Architecture: amd64
Maintainer: rhYdesk <crhy@users.noreply.github.com>
Section: utils
Priority: optional
Description: Old test build, for the upgrade test
EOF
( cd "$WORK/old-tree" && find usr etc -type f -print0 | sort -z | xargs -0 -r md5sum ) \
    > "$WORK/old-tree/DEBIAN/md5sums"
# The two conffile candidates are left out of md5sums on purpose.
grep -v -e 'etc/init.d/rhydeskd' -e 'etc/xdg/autostart/rhydeskd.desktop' \
    "$WORK/old-tree/DEBIAN/md5sums" > "$WORK/old-tree/DEBIAN/md5sums.tmp"
mv "$WORK/old-tree/DEBIAN/md5sums.tmp" "$WORK/old-tree/DEBIAN/md5sums"
dpkg-deb --build --root-owner-group "$WORK/old-tree" "$WORK/old.deb"

# Every phase runs in its own mount namespace with the scratch root's /etc
# bound over the real one: postrm's /etc/init.d/rhydeskd stop and update-rc.d
# then act on the scratch copy, never on rhY's real system.
install_into() {
    local root="$1" deb="$2"
    mkdir -p "$root/etc"
    # --force-confold keeps a conffile the administrator changed (phase C) and
    # never prompts: the run has no tty, and dpkg's conffile question would hit
    # end of file. Phase B's old-era file is removed by the preinst before dpkg
    # runs, so the new conffile installs fresh there regardless.
    DEBIAN_FRONTEND=noninteractive PATH=/usr/local/sbin:/usr/sbin:/sbin:/usr/bin:/bin \
        unshare -rm bash -c "mount --bind '$root/etc' /etc && \
            dpkg --root='$root' --force-depends --force-confold --force-script-chrootless -i '$deb'"
}

remove_from() {
    local root="$1"
    DEBIAN_FRONTEND=noninteractive PATH=/usr/local/sbin:/usr/sbin:/sbin:/usr/bin:/bin \
        unshare -rm bash -c "mount --bind '$root/etc' /etc && \
            dpkg --root='$root' --force-depends --force-script-chrootless -P rhydesk"
}

check_admin_scripts() {
    local root="$1" label="$2" headscale_expected="$3" tailscaled_expected="$4"
    cmp -s "$root/etc/init.d/headscale" "$headscale_expected" \
        || { echo "test-linux-package: $label: the administrator's headscale changed" >&2; exit 1; }
    cmp -s "$root/etc/init.d/tailscaled" "$tailscaled_expected" \
        || { echo "test-linux-package: $label: the administrator's tailscaled changed" >&2; exit 1; }
}

check_libraries() {
    local root="$1"
    local bin
    for bin in "$root/usr/bin/rhydesk" "$root/usr/bin/rhydeskd" "$root/usr/bin/rhydesk-meshd" \
        "$root/usr/lib/rhydesk/rhydesk" "$root/usr/lib/rhydesk/lib/librhydesk_ffi.so" \
        "$root"/usr/lib/rhydesk/lib/libvpx.so* "$root"/usr/lib/rhydesk/lib/libtailscale.so; do
        [ -e "$bin" ] || { echo "test-linux-package: $bin missing from the payload" >&2; exit 1; }
        if ldd "$bin" 2>/dev/null | grep -q "not found"; then
            echo "test-linux-package: $bin has a library that is not found:" >&2
            ldd "$bin" | grep "not found" >&2
            exit 1
        fi
    done
}

# The administrator's own scripts: unique bytes, seeded before any package.
printf '#!/bin/sh\n# the administrator'\''s own headscale\nexec /usr/bin/headscale "$@"\n' > "$WORK/admin-headscale"
printf '#!/bin/sh\n# the administrator'\''s own tailscaled\nexec /usr/bin/tailscaled "$@"\n' > "$WORK/admin-tailscaled"

echo "== phase A: fresh install into an empty root"
ROOT="$WORK/a"
mkdir -p "$ROOT/etc/init.d" "$ROOT/etc/xdg/autostart"
cp "$WORK/admin-headscale" "$ROOT/etc/init.d/headscale"
cp "$WORK/admin-tailscaled" "$ROOT/etc/init.d/tailscaled"
install_into "$ROOT" "$DEB"
check_admin_scripts "$ROOT" "install" "$WORK/admin-headscale" "$WORK/admin-tailscaled"
cmp -s "$ROOT/etc/init.d/rhydeskd" "$WORK/new/etc/init.d/rhydeskd" \
    || { echo "test-linux-package: install: the daemon script is not the new package's" >&2; exit 1; }
cmp -s "$ROOT/etc/xdg/autostart/rhydeskd.desktop" "$WORK/new/etc/xdg/autostart/rhydeskd.desktop" \
    || { echo "test-linux-package: install: the autostart entry is not the new package's" >&2; exit 1; }
check_libraries "$ROOT"
echo "phase A ok: admin scripts untouched, new files installed, all libraries found"

echo "== phase B: upgrade from the old package that owned the mesh scripts"
ROOT="$WORK/b"
mkdir -p "$ROOT/etc/init.d" "$ROOT/etc/xdg/autostart"
cp "$WORK/admin-headscale" "$ROOT/etc/init.d/headscale"
cp "$WORK/admin-tailscaled" "$ROOT/etc/init.d/tailscaled"
install_into "$ROOT" "$WORK/old.deb"
# The old package stamped its own copies over the admin's; the admin edits
# headscale afterwards (rhY's mesh script, his own lines). tailscaled keeps the
# old package's copy.
cp "$ROOT/etc/init.d/tailscaled" "$WORK/old-tailscaled"
printf '# the administrator edited this\n' >> "$ROOT/etc/init.d/headscale"
cp "$ROOT/etc/init.d/headscale" "$WORK/admin-headscale-edited"
install_into "$ROOT" "$DEB"
cmp -s "$ROOT/etc/init.d/headscale" "$WORK/admin-headscale-edited" \
    || { echo "test-linux-package: upgrade: the administrator's headscale did not survive" >&2; exit 1; }
cmp -s "$ROOT/etc/init.d/tailscaled" "$WORK/old-tailscaled" \
    || { echo "test-linux-package: upgrade: the old package's tailscaled copy did not survive" >&2; exit 1; }
cmp -s "$ROOT/etc/init.d/rhydeskd" "$WORK/new/etc/init.d/rhydeskd" \
    || { echo "test-linux-package: upgrade: the untracked old-era daemon script was not replaced silently with the new one (dpkg would have kept it and asked)" >&2; exit 1; }
cmp -s "$ROOT/etc/xdg/autostart/rhydeskd.desktop" "$WORK/new/etc/xdg/autostart/rhydeskd.desktop" \
    || { echo "test-linux-package: upgrade: the untracked old-era autostart entry was not replaced silently" >&2; exit 1; }
echo "phase B ok: admin scripts survived the upgrade, untracked old-era files replaced silently"
remove_from "$ROOT"
check_admin_scripts "$ROOT" "removal" "$WORK/admin-headscale-edited" "$WORK/old-tailscaled"
[ ! -e "$ROOT/etc/init.d/rhydeskd" ] || { echo "test-linux-package: removal: the daemon script is still there" >&2; exit 1; }
echo "phase B removal ok: admin scripts byte for byte the same, rhydeskd gone"

echo "== phase C: a file the administrator changed is kept"
ROOT="$WORK/c"
mkdir -p "$ROOT/etc/init.d" "$ROOT/etc/xdg/autostart"
cp "$WORK/admin-headscale" "$ROOT/etc/init.d/headscale"
cp "$WORK/admin-tailscaled" "$ROOT/etc/init.d/tailscaled"
install_into "$ROOT" "$WORK/old.deb"
printf '# the administrator rewrote this\n' >> "$ROOT/etc/init.d/rhydeskd"
cp "$ROOT/etc/init.d/rhydeskd" "$WORK/admin-modified-init"
install_into "$ROOT" "$DEB"
cmp -s "$ROOT/etc/init.d/rhydeskd" "$WORK/admin-modified-init" \
    || { echo "test-linux-package: upgrade: the administrator's changed daemon script was replaced" >&2; exit 1; }
cmp -s "$ROOT/etc/xdg/autostart/rhydeskd.desktop" "$WORK/new/etc/xdg/autostart/rhydeskd.desktop" \
    || { echo "test-linux-package: upgrade: the unchanged autostart entry was not replaced" >&2; exit 1; }
echo "phase C ok: the administrator's changed file kept, the unchanged one replaced"

echo "test-linux-package: all phases passed"