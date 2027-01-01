#!/bin/bash
# guest-setup.sh: prepare one Spaced 12.26.1 VM for the rd23 two-VM gate.
#
# Runs on the guest as root (the gate reaches it over SSH). Argument: the LAN
# address to give this VM's second NIC. It stops avahi (so the capture sees no
# mDNS), disables IPv6 (so no 0x86dd frames), gives the LAN NIC a static
# address, removes the WAN default route and DHCP DNS (the VMs must not phone
# home), installs
# the rhYdesk binaries the gate copied to /tmp, creates this install's identity,
# starts the daemon with its consent on a FIFO (the gate answers each prompt by
# writing a line to /tmp/rd23-consent-in), and opens a maximized focused
# terminal for the typing proof. The daemon, the FIFO writer and the terminal
# are setsid-detached so they outlive this SSH session. Exit 0 when ready,
# nonzero on any failure.
set -u

LAN_IP=${1:?usage: guest-setup.sh LAN_IP [NAME]}
NAME=${2:-}

export DISPLAY=:0
export XAUTHORITY=/home/user/.Xauthority
export XDG_RUNTIME_DIR=/run/user/1000

log() { echo "[guest-setup] $*"; }
die() { log "FATAL: $*"; exit 1; }

# The display name this install presents when it pairs: claimant_name uses the
# machine.json display name when there is one, else the hostname, so set the
# hostname to the gate's name (rd23-a / rd23-b) and the two guests carry
# distinct names in the daemon logs instead of both being "spaced".
if [ -n "$NAME" ]; then
    hostname "$NAME" >/dev/null 2>&1 || hostnamectl set-hostname "$NAME" >/dev/null 2>&1 || true
    log "hostname set to $(cat /proc/sys/kernel/hostname 2>/dev/null)"
fi

# 1. Identify the WAN (default-route) and LAN interfaces.
WAN_IF=$(ip -4 route show default 2>/dev/null | awk '{print $5; exit}')
[ -n "$WAN_IF" ] || WAN_IF=eth0
LAN_IF=$(ls /sys/class/net/ | grep -vx lo | grep -vx "$WAN_IF" | head -1)
[ -n "$LAN_IF" ] || die "no LAN interface found (WAN_IF=$WAN_IF)"
printf '%s\n' "$LAN_IF" >/tmp/rd23-lan-if
log "WAN_IF=$WAN_IF LAN_IF=$LAN_IF"

# 2. Stop avahi so the capture sees no mDNS traffic.
if ! /etc/init.d/avahi-daemon stop >/dev/null 2>&1 && ! service avahi-daemon stop >/dev/null 2>&1; then
    pkill -x avahi-daemon 2>/dev/null || true
fi
sleep 1
if pgrep -x avahi-daemon >/dev/null 2>&1; then
    die "avahi-daemon is still running"
fi
log "avahi stopped"

# 3. Disable IPv6 so no 0x86dd frames appear on the wire.
sysctl -w net.ipv6.conf.all.disable_ipv6=1 >/dev/null 2>&1 || true
sysctl -w net.ipv6.conf.default.disable_ipv6=1 >/dev/null 2>&1 || true
[ "$(sysctl -n net.ipv6.conf.all.disable_ipv6 2>/dev/null)" = "1" ] || die "could not disable IPv6"
log "IPv6 disabled"

# 4. Static LAN address on the LAN interface. NetworkManager keeps a DHCP
#    profile on this NIC and can re-apply it once the desktop settles, which
#    drops the address and the route to the peer; take the NIC out of NM's
#    hands first so the static address stays for the whole run.
if command -v nmcli >/dev/null 2>&1; then
    LAN_CONN=$(nmcli -t -f NAME,DEVICE connection show 2>/dev/null \
        | awk -F: -v dev="$LAN_IF" '$2 == dev {print $1; exit}')
    if [ -n "$LAN_CONN" ]; then
        nmcli connection down "$LAN_CONN" >/dev/null 2>&1 || true
        nmcli connection modify "$LAN_CONN" connection.autoconnect no >/dev/null 2>&1 || true
        log "NetworkManager connection '$LAN_CONN' brought down and set to not autoconnect"
    fi
    nmcli device set "$LAN_IF" managed no >/dev/null 2>&1 || true
fi
ip addr flush dev "$LAN_IF" 2>/dev/null || true
ip link set "$LAN_IF" up
ip addr add "$LAN_IP/24" dev "$LAN_IF"
log "$LAN_IF addressed $LAN_IP/24"

# 5. Cut the WAN's internet path: the VMs must not reach the internet or resolve
#    names. NetworkManager owns this connection and puts the route and the DHCP
#    DNS back, so tell it the connection never wants a default route, ignores the
#    DHCP DNS, and leaves IPv6 alone, then delete the live route.
if command -v nmcli >/dev/null 2>&1; then
    CONN=$(nmcli -t -f NAME,DEVICE connection show 2>/dev/null \
        | awk -F: -v dev="$WAN_IF" '$2 == dev {print $1; exit}')
    if [ -n "$CONN" ]; then
        nmcli connection modify "$CONN" ipv4.never-default yes ipv4.ignore-auto-dns yes ipv4.dns "" ipv6.method ignore >/dev/null 2>&1 || true
        nmcli connection up "$CONN" >/dev/null 2>&1 || true
        log "NetworkManager connection '$CONN' set to never-default, no DNS, IPv6 unmanaged"
    fi
fi
for _ in 1 2 3; do
    ip route del default 2>/dev/null || break
done
ip -4 route show default 2>/dev/null | grep -q . && die "default route still present"
sleep 5
ip -4 route show default 2>/dev/null | grep -q . && die "default route came back"
log "default route removed"
#    Bringing the connection up re-enables IPv6 on it (the per-interface setting
#    overrides net.ipv6.conf.all), so the disable runs now that it is up; the LAN
#    interface is unmanaged but is disabled too so no 0x86dd frames appear.
sysctl -w "net.ipv6.conf.${WAN_IF}.disable_ipv6=1" >/dev/null 2>&1 || true
sysctl -w "net.ipv6.conf.${LAN_IF}.disable_ipv6=1" >/dev/null 2>&1 || true
[ "$(sysctl -n "net.ipv6.conf.${WAN_IF}.disable_ipv6" 2>/dev/null)" = "1" ] || die "could not disable IPv6 on $WAN_IF"
log "IPv6 disabled on $WAN_IF and $LAN_IF"

# 6. Install the binaries (the gate copied them to /tmp).
[ -x /tmp/rhydesk ] || die "/tmp/rhydesk missing (the gate must copy it first)"
[ -x /tmp/rhydeskd ] || die "/tmp/rhydeskd missing (the gate must copy it first)"
install -m 0755 /tmp/rhydesk /usr/local/bin/rhydesk
install -m 0755 /tmp/rhydeskd /usr/local/bin/rhydeskd
log "binaries installed to /usr/local/bin"
# The embedded mesh client (rk3m): the binaries link libtailscale.so and find
# it through their $ORIGIN/../lib/rhydesk/lib rpath, the same layout the .deb's
# payload uses (usr/lib/rhydesk/lib/). From /usr/local/bin that is
# /usr/local/lib/rhydesk/lib.
[ -f /tmp/libtailscale.so ] || die "/tmp/libtailscale.so missing (the gate must copy it first)"
mkdir -p /usr/local/lib/rhydesk/lib
install -m 0644 /tmp/libtailscale.so /usr/local/lib/rhydesk/lib/libtailscale.so
log "libtailscale.so installed to /usr/local/lib/rhydesk/lib"

# 7. Create this install's identity in the default data dir.
rhydesk init >/tmp/rhydesk-init.log 2>&1 || { cat /tmp/rhydesk-init.log; die "rhydesk init failed"; }
log "identity created"
# claimant_name prefers machine.json's display_name over the hostname, and the
# image ships one naming the machine "spaced"; set it to this guest's name so
# the two guests are distinct on the wire and the gate can match them by name.
if [ -n "$NAME" ]; then
    DATA_DIR=/root/.local/share/rhydesk
    mkdir -p "$DATA_DIR"
    python3 -c 'import json,os,sys; p=sys.argv[1]; d=json.load(open(p)) if os.path.exists(p) else {}; d["display_name"]=sys.argv[2]; json.dump(d,open(p,"w"))' "$DATA_DIR/machine.json" "$NAME"
    log "machine.json display_name set to $NAME"
fi

# 8. Start the daemon (port 21001, default data dir) with its consent stdin on
#    a FIFO. A persistent writer (tail -f /dev/null) holds the FIFO open so the
#    daemon never sees EOF; the gate answers each prompt by writing one line to
#    the FIFO, and a prompt nobody answers denies after the consent timeout.
rm -f /tmp/rhydeskd.log /tmp/rd23-consent-in
mkfifo /tmp/rd23-consent-in
# The writer's stderr goes to /dev/null: a process that inherits the SSH
# stderr would hold the session's channel open and the gate would hang.
setsid tail -f /dev/null > /tmp/rd23-consent-in 2>/dev/null &
# The gate answers consent over the daemon's stdio FIFO, so the daemon must
# not pick the zenity fallback (issue #13): a PATH without /usr/bin keeps
# zenity_on_path() false and the selection falls through to stdio, exactly as
# before rd36. A real desktop install gets the visible zenity dialog through
# the .deb's Recommends. The daemon execs nothing else, so the restricted PATH
# costs it nothing.
setsid env PATH=/usr/local/bin /usr/local/bin/rhydeskd \
    < /tmp/rd23-consent-in > /tmp/rhydeskd.log 2>&1 &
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
#    list until it has settled, and a title is not set yet, so neither the
#    window list diff nor the active window can be trusted this early.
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
printf '%s\n' "$WIN" >/tmp/rd23-win-id
log "terminal window $WIN (pid $TERM_PID) focused, active=$(xdotool getactivewindow 2>/dev/null)"

# 10. Wake the display. The live session boots with its screen blank (only the
#     pointer is drawn), and a black screen would make every capture useless.
#     One wake is enough: the screen stays on afterwards.
xset s reset >/dev/null 2>&1 || true
xset dpms force on >/dev/null 2>&1 || true
xdotool mousemove 640 400 >/dev/null 2>&1 || true
xdotool key --clearmodifiers shift >/dev/null 2>&1 || true
sleep 1
log "display woken"

log "guest setup complete for $LAN_IP"
exit 0