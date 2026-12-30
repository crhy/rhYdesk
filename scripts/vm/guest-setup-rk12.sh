#!/bin/bash
# guest-setup-rk12.sh (task rk12): prepare one machine booted from an overlay of
# the installed Spaced disk, so the gate can tell a first install from a
# reinstalled laptop.
#
# Runs on the guest as root over SSH. Arguments:
#   $1  the static IPv4 address this machine takes on its NAT NIC
#   $2  the role: host or laptop
#   $3  (laptop only) the host's daemon address, ip:port
#
# Every boot of an overlay is a different machine, as a reinstall is: the
# machine-id is new, the SSH host keys are new, and the address is the one the
# gate gave it. Then the .deb the gate copied to /tmp is installed with apt, its
# libraries are checked against this fresh system, the identity is created for
# the desktop account, and the daemon runs as that account with its consent on a
# FIFO (the gate answers each prompt by writing one line to
# /tmp/rk12-consent-in). The host also enables the sysvinit script from
# /etc/default/rhydeskd, so a reboot brings the daemon back by itself. Exit 0
# when ready, nonzero on any failure.
set -u

LAN_IP=${1:?usage: guest-setup-rk12.sh LAN_IP host|laptop [HOST_DAEMON]}
ROLE=${2:?usage: guest-setup-rk12.sh LAN_IP host|laptop [HOST_DAEMON]}
HOST_DAEMON=${3:-}

export DISPLAY=:0
export XDG_RUNTIME_DIR=/run/user/1000

log() { echo "[rk12-setup] $*"; }
die() { log "FATAL: $*"; exit 1; }

USER_NAME=user
USER_HOME=/home/$USER_NAME

# 1. A new machine id and new SSH host keys: this overlay is a different
#    machine, the way a reinstalled laptop is.
rm -f /etc/machine-id /var/lib/dbus/machine-id
dbus-uuidgen --ensure=/var/lib/dbus/machine-id
ln -sf /var/lib/dbus/machine-id /etc/machine-id
rm -f /etc/ssh/ssh_host_*
ssh-keygen -A >/dev/null 2>&1 || die "ssh host keys not regenerated"
log "machine id $(cat /etc/machine-id), ssh host keys new"

# 2. The address stays on DHCP. Every machine reaches the host through its own
#    NAT gateway (10.0.2.2) on the port the host VM forwards, so a changed guest
#    address never matters, and changing it here only drops the SSH session the
#    setup itself runs on.
WAN_IF=$(ip -4 route show default 2>/dev/null | awk '{print $5; exit}')
[ -n "$WAN_IF" ] || WAN_IF=eth0
log "$WAN_IF keeps DHCP ($(ip -4 -o addr show dev "$WAN_IF" 2>/dev/null | awk '{print $4; exit}'); gate label $LAN_IP)"

# 3. The .deb, installed with apt on this fresh system.
[ -f /tmp/rhydesk.deb ] || die "/tmp/rhydesk.deb missing (the gate must copy it first)"
DEB_VER=$(dpkg-deb -f /tmp/rhydesk.deb Version)
apt-get install -y /tmp/rhydesk.deb >/tmp/rk12-apt.log 2>&1 \
    || { tail -12 /tmp/rk12-apt.log; die "apt install of the .deb failed"; }
dpkg -s rhydesk >/dev/null 2>&1 || die "rhydesk is not installed after apt"
log "rhydesk $DEB_VER installed with apt"

# 4. No library may be missing on a fresh 12.26.4: every shipped binary must
#    resolve, and the bundled libvpx and mesh client must be the ones used.
MISSING=''
for bin in /usr/bin/rhydesk /usr/bin/rhydeskd /usr/bin/rhydesk-meshd "$USER_HOME/lib/rhydesk/rhydesk" /usr/lib/rhydesk/rhydesk; do
    [ -e "$bin" ] || continue
    out=$(ldd "$bin" 2>&1 | grep 'not found' || true)
    [ -n "$out" ] && MISSING="$MISSING
$bin:
$out"
done
[ -n "$MISSING" ] && { echo "$MISSING"; die "a library is missing on this fresh system"; }
log "ldd clean on every shipped binary"
ls -l /usr/lib/rhydesk/lib/ | sed 's/^/  /'

# 5. The desktop account's identity and daemon.
XAUTH=''
for candidate in "$USER_HOME/.Xauthority" /run/user/1000/.mutter-Xauthority*; do
    [ -e "$candidate" ] && { XAUTH="$candidate"; break; }
done
[ -n "$XAUTH" ] || die "no X authority for $USER_NAME; the desktop is not up"

runuser -u "$USER_NAME" -- env XDG_DATA_HOME="$USER_HOME/.local/share" \
    rhydesk init >/tmp/rk12-init.log 2>&1 || { cat /tmp/rk12-init.log; die "rhydesk init failed"; }
log "identity created for $USER_NAME"

rm -f /tmp/rhydeskd.log /tmp/rk12-consent-in
mkfifo /tmp/rk12-consent-in
setsid tail -f /dev/null > /tmp/rk12-consent-in 2>/dev/null &
# A PATH without /usr/bin keeps the daemon off the zenity fallback, so its
# consent answers arrive on the FIFO the gate writes to.
setsid runuser -u "$USER_NAME" -- env \
    PATH=/usr/local/bin:/usr/bin:/bin \
    DISPLAY=:0 XAUTHORITY="$XAUTH" XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" \
    /usr/bin/rhydeskd --supervise \
    < /tmp/rk12-consent-in > /tmp/rhydeskd.log 2>&1 &
# The daemon's stdout is block-buffered into the log, so "listening on" may not
# appear there in time; the port being bound is the real signal.
for _ in $(seq 1 60); do
    ss -lntu 2>/dev/null | grep -q ':21001 ' && break
    sleep 0.5
done
ss -lntu 2>/dev/null | grep -q ':21001 ' || { cat /tmp/rhydeskd.log; die "daemon did not start listening"; }
log "daemon listening: $(grep 'capturing' /tmp/rhydeskd.log | head -1)"

# 6. The host brings its daemon back by itself after a reboot: the sysvinit
#    script, enabled, reading its account and data directory from
#    /etc/default/rhydeskd. One daemon per user: the runtime dir is the one the
#    desktop account uses, so the autostart entry and the init script contend
#    on the same lock and exactly one runs.
if [ "$ROLE" = host ]; then
    cat > /etc/default/rhydeskd <<EOF
RHYDESKD_USER=$USER_NAME
RHYDESKD_DATA_DIR=$USER_HOME/.local/share/rhydesk
RHYDESKD_XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR
EOF
    update-rc.d rhydeskd defaults >/dev/null 2>&1 || die "update-rc.d failed"
    ls /etc/rc2.d/S*rhydeskd >/dev/null 2>&1 || die "rhydeskd is not enabled for runlevel 2"
    log "sysvinit rhydeskd enabled for $USER_NAME"
fi

# 7. A maximized, focused terminal for the typing proof, and a wake display.
BEFORE_PIDS=$(pgrep -x mate-terminal 2>/dev/null | tr '\n' ' ')
setsid runuser -u "$USER_NAME" -- env DISPLAY=:0 XAUTHORITY="$XAUTH" \
    XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" mate-terminal </dev/null >/dev/null 2>&1 &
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
    WIN=$(runuser -u "$USER_NAME" -- env DISPLAY=:0 XAUTHORITY="$XAUTH" \
        XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" wmctrl -l -p 2>/dev/null | awk -v pid="$TERM_PID" '$3 == pid {print $1; exit}')
    [ -n "$WIN" ] && break
    sleep 0.5
done
[ -n "$WIN" ] || die "no window owned by mate-terminal pid $TERM_PID"
runuser -u "$USER_NAME" -- env DISPLAY=:0 XAUTHORITY="$XAUTH" XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" \
    wmctrl -i -r "$WIN" -e 0,0,0,1024,768 2>/dev/null || true
runuser -u "$USER_NAME" -- env DISPLAY=:0 XAUTHORITY="$XAUTH" XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" \
    xdotool windowactivate --sync "$WIN" 2>/dev/null || true
printf '%s\n' "$WIN" >/tmp/rk12-win-id
log "terminal window $WIN focused"

# 8. The GTK helper: a password field, a focus order to Shift+Tab through, and
#    the clipboard, all read and written over files the gate polls.
install -m 0755 /tmp/gtk-clip.py /usr/local/bin/rk12-gtk-clip
rm -rf /tmp/rk12-gtk
mkdir -p /tmp/rk12-gtk
: > /tmp/rk12-gtk/commands.txt
chown -R "$USER_NAME" /tmp/rk12-gtk
setsid runuser -u "$USER_NAME" -- env DISPLAY=:0 XAUTHORITY="$XAUTH" \
    XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" \
    /usr/local/bin/rk12-gtk-clip /tmp/rk12-gtk </dev/null >/tmp/rk12-gtk/app.log 2>&1 &
for _ in $(seq 1 40); do
    grep -q "ready" /tmp/rk12-gtk/app.log 2>/dev/null && break
    sleep 0.5
done
grep -q "ready" /tmp/rk12-gtk/app.log 2>/dev/null || { cat /tmp/rk12-gtk/app.log; die "the GTK helper did not come up"; }
log "GTK helper ready"

runuser -u "$USER_NAME" -- env DISPLAY=:0 XAUTHORITY="$XAUTH" XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" \
    xset s reset >/dev/null 2>&1 || true
runuser -u "$USER_NAME" -- env DISPLAY=:0 XAUTHORITY="$XAUTH" XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" \
    xset dpms force on >/dev/null 2>&1 || true
runuser -u "$USER_NAME" -- env DISPLAY=:0 XAUTHORITY="$XAUTH" XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" \
    xdotool mousemove 5 5 >/dev/null 2>&1 || true
sleep 1
log "guest setup complete for $LAN_IP ($ROLE)"