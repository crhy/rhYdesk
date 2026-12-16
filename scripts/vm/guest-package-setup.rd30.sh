#!/bin/bash
# guest-package-setup.rd30.sh: prepare one Spaced 12.26.1 VM for the
# installed-package acceptance (task rd30, installed-app-acceptance runner;
# extended for rd31b).
#
# Runs on the guest as root (the runner reaches it over SSH). Arguments:
#   $1  the LAN address for this VM's second NIC, or "none" for the single-NIC
#       android host — then the invitation hint goes on a dummy interface as
#       127.0.0.1 and the runner reverses the phone's loopback desk ports to
#       this machine's loopback, where it forwards them to the guest. The guest
#       must not own the slirp gateway 10.0.2.2: doing so makes it deliver its
#       own replies locally and the host loses it entirely.
#   $2  the payload produced by scripts/package-linux.sh: either the .deb
#       (installed with dpkg -i) or the .tar.gz (installed by hand the way
#       its INSTALL note says, so the acceptance covers both release forms).
#
# Installs the produced payload, hashes every file it places, stops avahi,
# removes the WAN default route (the guest must not phone home), creates this
# install's identity, proves the sysvinit service (start, port, stop) and the
# session autostart entry (a lightdm session restart brings the daemon up as
# the logged-in user), then starts the daemon with its consent on a FIFO (the
# runner answers each prompt by writing one line to /tmp/rd30-consent-in) and
# opens a maximized focused terminal for the typing proof. The daemon, the
# FIFO writer and the terminal are setsid-detached so they outlive this SSH
# session. Exit 0 when ready, nonzero on any failure.
set -u

LAN_IP=${1:?usage: guest-package-setup.rd30.sh LAN_IP|none PAYLOAD}
PAYLOAD=${2:?usage: guest-package-setup.rd30.sh LAN_IP|none PAYLOAD}

export DISPLAY=:0
export XAUTHORITY=/home/user/.Xauthority
export XDG_RUNTIME_DIR=/run/user/1000

# Every line also goes to the serial console: the runner boots the guest with
# console=ttyS0, so progress survives the SSH session and the runner can follow
# this script from its serial log even when the connection is gone.
log() {
    echo "[guest-package-setup] $*"
    echo "[guest-package-setup] $*" >>/dev/ttyS0 2>/dev/null || true
}
die() { log "FATAL: $*"; exit 1; }

# Port liveness on the guest: python3 is present (the runner's xwin-list.py
# needs it) and its socket connect needs no extra package, unlike a /dev/tcp
# probe whose availability depends on how bash was compiled.
port_open() {
    python3 -c "import socket, sys
s = socket.socket(); s.settimeout(1)
sys.exit(0 if s.connect_ex(('127.0.0.1', $1)) == 0 else 1)" 2>/dev/null
}

# 1. Install the produced payload: the .deb with dpkg, or the .tar.gz by hand
#    exactly the way its INSTALL note says (cp -a usr / plus the two /etc
#    files), so the acceptance drives the same tree the release ships.
case "$PAYLOAD" in
    *.tar.gz)
        [ -f "$PAYLOAD" ] || die "$PAYLOAD missing (the runner must copy it first)"
        VERSION=$(basename "$PAYLOAD" .tar.gz | sed 's/^rhydesk-//; s/-linux-x86_64$//')
        [ -n "$VERSION" ] || die "cannot read the version from $PAYLOAD"
        SCRATCH=/tmp/rhydesk-payload-$$
        rm -rf "$SCRATCH"; mkdir -p "$SCRATCH"
        tar -xzf "$PAYLOAD" -C "$SCRATCH" || { rm -rf "$SCRATCH"; die "tar -xzf $PAYLOAD failed"; }
        TOP=$(ls -d "$SCRATCH"/rhydesk-*-linux-x86_64 2>/dev/null | head -1)
        [ -n "$TOP" ] || { rm -rf "$SCRATCH"; die "no rhydesk-* tree after extraction"; }
        cp -a "$TOP/usr" / || { rm -rf "$SCRATCH"; die "cp -a usr / failed"; }
        install -m 0644 "$TOP/etc/xdg/autostart/rhydeskd.desktop" /etc/xdg/autostart/rhydeskd.desktop ||
            { rm -rf "$SCRATCH"; die "installing the autostart entry failed"; }
        install -m 0755 "$TOP/etc/init.d/rhydeskd" /etc/init.d/rhydeskd ||
            { rm -rf "$SCRATCH"; die "installing the sysvinit script failed"; }
        rm -rf "$SCRATCH"
        log "tar.gz payload installed by hand: version $VERSION"
        ;;
    *.deb)
        [ -f "$PAYLOAD" ] || die "$PAYLOAD missing (the runner must copy it first)"
        dpkg -i "$PAYLOAD" >/tmp/rd30-dpkg.log 2>&1 || { tail -5 /tmp/rd30-dpkg.log; die "dpkg -i failed"; }
        VERSION=$(dpkg -s rhydesk | sed -n 's/^Version: //p')
        [ -n "$VERSION" ] || die "rhydesk is not installed after dpkg"
        log "package installed: version $VERSION"
        ;;
    *)
        die "$PAYLOAD is neither a .deb nor a .tar.gz"
        ;;
esac

# 2. Placement: hash every file the package puts on the system so the runner
#    can prove the installed bits are exactly the built bits.
PLACEMENT='/usr/bin/rhydesk /usr/bin/rhydeskd /usr/lib/rhydesk/rhydesk /usr/lib/rhydesk/lib/librhydesk_ffi.so /usr/share/applications/rhydesk.desktop /etc/xdg/autostart/rhydeskd.desktop /etc/init.d/rhydeskd'
: >/tmp/placement-hashes.log
for f in $PLACEMENT; do
    [ -e "$f" ] || die "$f missing after install"
    sha256sum "$f" >>/tmp/placement-hashes.log
done
command -v rhydesk >/dev/null || die "rhydesk is not on PATH"
command -v rhydeskd >/dev/null || die "rhydeskd is not on PATH"
[ -x /etc/init.d/rhydeskd ] || die "/etc/init.d/rhydeskd is not executable"
LINES=$(wc -l </tmp/placement-hashes.log)
[ "$LINES" -eq 7 ] || die "placement hash count $LINES, expected 7"
log "placement ok: $LINES files hashed"

# 3. Stop avahi so no mDNS traffic appears on the wire.
if ! /etc/init.d/avahi-daemon stop >/dev/null 2>&1 && ! service avahi-daemon stop >/dev/null 2>&1; then
    pkill -x avahi-daemon 2>/dev/null || true
fi
sleep 1
if pgrep -x avahi-daemon >/dev/null 2>&1; then
    die "avahi-daemon is still running"
fi
log "avahi stopped"

# 4. Interfaces. NetworkManager's first desktop activation can deactivate and
#    reapply the WAN connection seconds after login (observed on the first
#    android run: the deactivation window broke the live SSH session and
#    flushed an address added outside NM), so wait until its state holds for
#    six consecutive seconds before touching anything. 90 s cap, then proceed.
last="" stable=0
for _ in $(seq 1 90); do
    cur=$(nmcli -t -f STATE general 2>/dev/null | head -1)
    if [ "$cur" = "$last" ]; then
        stable=$((stable + 1))
    else
        stable=0
    fi
    last=$cur
    [ "$stable" -ge 6 ] && break
    sleep 1
done
log "NM settled: ${last:-unknown}"

WAN_IF=$(ip -4 route show default 2>/dev/null | awk '{print $5; exit}')
[ -n "$WAN_IF" ] || WAN_IF=eth0
printf '%s\n' "$WAN_IF" >/tmp/rd30-wan-if
log "WAN_IF=$WAN_IF"

if [ "$LAN_IP" = none ]; then
    # Single-NIC android host. The guest must NEVER own the slirp gateway
    # address: owning 10.0.2.2 makes the guest deliver its own replies to slirp
    # locally instead of sending them out, so the host's port forwards stop
    # reaching it. Measured on this guest: SSH dies while eth0 carries
    # 10.0.2.2/32 and comes back the moment the address is removed, with sshd
    # alive and 10.0.2.15/24 still present the whole time. So the invitation
    # hint the phone dials goes on a dummy interface as 127.0.0.1: it is still a
    # concrete hint (the interface is up and is not a loopback interface), and
    # the runner reverses the phone's loopback desk ports to this machine's
    # loopback, where it forwards them to the guest. eth0 keeps its DHCP
    # address, so nothing this script does can drop the session it runs on.
    SLIRP_IP=$(ip -4 -br addr show "$WAN_IF" 2>/dev/null | awk '{print $3}' | cut -d/ -f1 | head -1)
    case "$SLIRP_IP" in 10.0.2.*) ;; *) SLIRP_IP=10.0.2.15 ;; esac
    if command -v nmcli >/dev/null 2>&1; then
        CONN=$(nmcli -t -f NAME,DEVICE connection show 2>/dev/null \
            | awk -F: -v dev="$WAN_IF" '$2 == dev {print $1; exit}')
        if [ -n "$CONN" ]; then
            # Never-default and no DHCP DNS keep NM from putting the internet
            # path back on a later reactivation.
            nmcli connection modify "$CONN" \
                ipv4.never-default yes ipv4.ignore-auto-dns yes ipv4.dns "" >/dev/null 2>&1 || true
        fi
    fi
    ip link add rhy0 type dummy 2>/dev/null || true
    ip link set rhy0 up
    ip addr add 127.0.0.1/8 dev rhy0 2>/dev/null || true
    ip addr show dev rhy0 2>/dev/null | grep -q '127.0.0.1' ||
        die "the hint interface rhy0 is not up with 127.0.0.1"
    ip addr show dev "$WAN_IF" 2>/dev/null | grep -q "$SLIRP_IP/" ||
        die "$WAN_IF lost its $SLIRP_IP address"
    for _ in 1 2 3; do ip route del default 2>/dev/null || break; done
    sleep 2
    ip -4 route show default 2>/dev/null | grep -q . && die "default route still present on $WAN_IF"
    log "$WAN_IF kept $SLIRP_IP/24, hint 127.0.0.1 on rhy0, no default route"
else
    LAN_IF=$(ls /sys/class/net/ | grep -vx lo | grep -vx "$WAN_IF" | head -1)
    [ -n "$LAN_IF" ] || die "no LAN interface found (WAN_IF=$WAN_IF)"
    # NetworkManager keeps a DHCP profile on this NIC and can re-apply it once
    # the desktop settles, which drops the address and the route to the peer;
    # take the NIC out of NM's hands first so the static address stays.
    if command -v nmcli >/dev/null 2>&1; then
        LAN_CONN=$(nmcli -t -f NAME,DEVICE connection show 2>/dev/null \
            | awk -F: -v dev="$LAN_IF" '$2 == dev {print $1; exit}')
        if [ -n "$LAN_CONN" ]; then
            nmcli connection down "$LAN_CONN" >/dev/null 2>&1 || true
            nmcli connection modify "$LAN_CONN" connection.autoconnect no >/dev/null 2>&1 || true
        fi
        nmcli device set "$LAN_IF" managed no >/dev/null 2>&1 || true
    fi
    ip addr flush dev "$LAN_IF" 2>/dev/null || true
    ip link set "$LAN_IF" up
    ip addr add "$LAN_IP/24" dev "$LAN_IF"
    log "$LAN_IF addressed $LAN_IP/24"

    # Cut the WAN's internet path: the guest must not reach the internet or
    # resolve names. NetworkManager owns this connection and puts the route and
    # the DHCP DNS back, so tell it the connection never wants a default route
    # and ignores the DHCP DNS, then delete the live route.
    if command -v nmcli >/dev/null 2>&1; then
        CONN=$(nmcli -t -f NAME,DEVICE connection show 2>/dev/null \
            | awk -F: -v dev="$WAN_IF" '$2 == dev {print $1; exit}')
        if [ -n "$CONN" ]; then
            nmcli connection modify "$CONN" ipv4.never-default yes ipv4.ignore-auto-dns yes ipv4.dns "" >/dev/null 2>&1 || true
            nmcli connection up "$CONN" >/dev/null 2>&1 || true
        fi
    fi
    for _ in 1 2 3; do
        ip route del default 2>/dev/null || break
    done
    ip -4 route show default 2>/dev/null | grep -q . && die "default route still present"
    sleep 5
    ip -4 route show default 2>/dev/null | grep -q . && die "default route came back"
    log "default route removed"
fi

# 5. Create this install's identity in the default data dir.
rhydesk init >/tmp/rhydesk-init.log 2>&1 || { cat /tmp/rhydesk-init.log; die "rhydesk init failed"; }
log "identity created"

# 6. Prove the sysvinit service the tar/.deb both install: start it with a
#    private pidfile/lock and root's vault as the data dir, confirm the daemon
#    listens on 21001, then stop it and confirm the port is closed and the
#    pidfile is gone. Headless by design: no DISPLAY is needed (the stdio
#    consent UI is the headless path) and no session is started here, so no
#    prompt appears.
export RHYDESKD_DATA_DIR=/root/.local/share/rhydesk
export RHYDESKD_PIDFILE=/tmp/rhydeskd-sysvinit.pid
export RHYDESKD_LOCK=/tmp/rhydeskd-sysvinit.lock
rm -f "$RHYDESKD_PIDFILE" "$RHYDESKD_LOCK"
/etc/init.d/rhydeskd start || die "/etc/init.d/rhydeskd start failed"
SYSVINIT_UP=0
for _ in $(seq 1 30); do
    port_open 21001 && { SYSVINIT_UP=1; break; }
    sleep 1
done
[ "$SYSVINIT_UP" = 1 ] || die "the sysvinit daemon did not listen on 21001"
log "sysvinit service: daemon listening on 21001"
/etc/init.d/rhydeskd stop || die "/etc/init.d/rhydeskd stop failed"
for _ in $(seq 1 15); do
    port_open 21001 || break
    sleep 1
done
port_open 21001 && die "the sysvinit daemon still listens after stop"
[ ! -e "$RHYDESKD_PIDFILE" ] || die "pidfile $RHYDESKD_PIDFILE survived stop"
unset RHYDESKD_DATA_DIR RHYDESKD_PIDFILE RHYDESKD_LOCK
log "sysvinit service: stop closed the port and removed the pidfile"

# 7. Prove the XDG autostart entry the package installs: the packaged desktop
#    session (lightdm autologin -> mate-session) runs
#    /etc/xdg/autostart/rhydeskd.desktop, which starts rhydeskd as the logged-in
#    user. The live ISO has no persistence, so a reboot would wipe the install;
#    the proof is therefore a session restart, not a reboot. Give the session
#    user its own vault, restart the display manager, and wait for the daemon to
#    appear under the user before handing the port back to the runner's daemon.
[ -x /etc/init.d/lightdm ] || die "no lightdm init script on this guest"
su - user -c 'rhydesk init' >/tmp/rhydesk-init-user.log 2>&1 || {
    cat /tmp/rhydesk-init-user.log; die "user rhydesk init failed"; }
[ -f /home/user/.local/share/rhydesk/identity.bin ] || die "the user identity was not created"
service lightdm restart >/tmp/lightdm-restart.log 2>&1 || {
    /etc/init.d/lightdm stop >/dev/null 2>&1 || true
    sleep 2
    /etc/init.d/lightdm start >/dev/null 2>&1 || {
        cat /tmp/lightdm-restart.log; die "lightdm restart failed"; }
}
DESKTOP_UP=0
for _ in $(seq 1 90); do
    pgrep -x mate-panel >/dev/null 2>&1 && { DESKTOP_UP=1; break; }
    sleep 1
done
[ "$DESKTOP_UP" = 1 ] || die "the desktop session did not come back after the lightdm restart"
log "desktop session restored after the lightdm restart"
AUTOSTART_UP=0
for _ in $(seq 1 60); do
    pgrep -xu user rhydeskd >/dev/null 2>&1 && { AUTOSTART_UP=1; break; }
    sleep 1
done
[ "$AUTOSTART_UP" = 1 ] || die "the session autostart entry did not start rhydeskd as the user"
port_open 21001 || die "the autostart daemon is not listening on 21001"
log "session autostart: rhydeskd running as the user on 21001"
# The runner's FIFO daemon (root) needs port 21001, so hand the port back: stop
# the user daemon and wait for the port to be free again.
pkill -xu user rhydeskd 2>/dev/null || true
for _ in $(seq 1 15); do
    port_open 21001 || break
    sleep 1
done
port_open 21001 && die "port 21001 is still held after stopping the autostart daemon"
# The restart rebuilt the X session; make sure the display the terminal step and
# the runner's capture rely on is reachable again before moving on.
for _ in $(seq 1 30); do
    xdotool getdisplaygeometry >/dev/null 2>&1 && break
    sleep 1
done
xdotool getdisplaygeometry >/dev/null 2>&1 || die "the X display is unreachable after the session restart"
log "X display reachable after the session restart"

# 8. Start the daemon (port 21001, default data dir) with its consent stdin on
#    a FIFO. A persistent writer (tail -f /dev/null) holds the FIFO open so the
#    daemon never sees EOF; the runner answers each prompt by writing one line
#    to the FIFO, and a prompt nobody answers denies after the consent timeout.
#    Any daemon already running is stopped first: two daemons on port 21001
#    would conflict.
pkill -x rhydeskd 2>/dev/null || true
sleep 1
rm -f /tmp/rhydeskd.log /tmp/rd30-consent-in
mkfifo /tmp/rd30-consent-in
# The writer's stderr goes to /dev/null: a process that inherits the SSH
# stderr would hold the session's channel open and the runner would hang.
setsid tail -f /dev/null >/tmp/rd30-consent-in 2>/dev/null &
# The runner answers consent over the daemon's stdio FIFO, so the daemon must
# not pick the zenity fallback (issue #13): a PATH without /usr/bin keeps
# zenity_on_path() false and the selection falls through to stdio, exactly as
# before rd36 (the same fix 79dfe0d made to the gate's guest-setup.sh). The
# daemon execs nothing else, so the restricted PATH costs it nothing.
setsid env PATH=/usr/local/bin /usr/bin/rhydeskd \
    </tmp/rd30-consent-in >/tmp/rhydeskd.log 2>&1 &
for _ in $(seq 1 60); do
    grep -q "listening on" /tmp/rhydeskd.log 2>/dev/null && break
    grep -q "cannot capture the desktop" /tmp/rhydeskd.log 2>/dev/null && {
        cat /tmp/rhydeskd.log; die "daemon cannot capture the desktop"; }
    sleep 0.5
done
grep -q "listening on" /tmp/rhydeskd.log 2>/dev/null || { cat /tmp/rhydeskd.log; die "daemon did not start listening"; }
log "daemon listening: $(grep 'capturing' /tmp/rhydeskd.log | head -1)"

# 9. Open a maximized, focused terminal for the typing proof. The window is
#    found by the process that owns it: the desktop does not publish a client
#    list until it has settled, and a title is not set yet this early.
BEFORE_PIDS=$(pgrep -x mate-terminal 2>/dev/null | tr '\n' ' ')
setsid mate-terminal </dev/null >/dev/null 2>&1 &
TERM_PID=""
for _ in $(seq 1 40); do
    for pid in $(pgrep -x mate-terminal 2>/dev/null); do
        case " $BEFORE_PIDS " in *" $pid "*) ;; *) TERM_PID=$pid ;; esac
    done
    [ -n "$TERM_PID" ] && break
    sleep 0.5
done
[ -n "$TERM_PID" ] || die "mate-terminal did not start"

WIN=""
for _ in $(seq 1 40); do
    WIN=$(wmctrl -l -p 2>/dev/null | awk -v pid="$TERM_PID" '$3 == pid {print $1; exit}')
    [ -n "$WIN" ] && break
    sleep 0.5
done
[ -n "$WIN" ] || { wmctrl -l -p 2>&1; die "no window owned by mate-terminal pid $TERM_PID"; }
wmctrl -i -r "$WIN" -e 0,0,0,1280,800 2>/dev/null || true
xdotool windowactivate --sync "$WIN" 2>/dev/null || true
printf '%s\n' "$WIN" >/tmp/rd30-win-id
log "terminal window $WIN (pid $TERM_PID) focused"

# 10. Wake the display. The live session boots with its screen blank (only the
#     pointer is drawn), and a black screen would make every capture useless.
xset s reset >/dev/null 2>&1 || true
xset dpms force on >/dev/null 2>&1 || true
xdotool mousemove 640 400 >/dev/null 2>&1 || true
xdotool key --clearmodifiers shift >/dev/null 2>&1 || true
sleep 1
log "display woken"

log "guest package setup complete ($LAN_IP)"
exit 0