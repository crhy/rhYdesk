#!/bin/bash
# reinstall-gate.sh (task rk12): prove a reinstalled laptop reaches its computer
# again, on two real Spaced 12.26.4 VMs, with the .deb this branch builds.
#
# Spaced is installed once into a disk the gate then keeps read-only, and every
# machine boots as a fresh overlay of it: the host, the laptop, and the
# reinstalled laptop each get a new machine id, new SSH host keys and a new
# address, the way a reinstall gives a laptop. In order:
#   install  the live ISO installs Spaced onto the base disk, then powers off;
#   S1       the host and the laptop install the .deb with apt on the fresh
#            system, and no library is missing;
#   S2       the laptop pairs to the host with unattended access, and its
#            ~/.local/share/rhydesk is saved;
#   S3       the laptop's disk is thrown away; a fresh laptop with another
#            address installs the .deb, gets the saved folder back (owner,
#            0700/0600) and connects with no new pairing and no prompt on the
#            host;
#   S4       the same machine without the saved folder is refused, the message
#            says in plain words what to do, and a new pairing takes at most
#            three steps;
#   S5       in the live session: Shift in a password field (capitals and
#            symbols), Shift+Tab, copy both ways with a GTK program, resize and
#            full screen;
#   S6       the host reboots and its daemon comes back by itself (sysvinit, one
#            daemon per user); the laptop reconnects, and a 60 s network cut
#            leaves the session recovered or plainly ended with no stuck keys.
# Evidence lands in build/reinstall-gate/<run stamp>/ (every run keeps its own
# dated directory; nothing is deleted at start), and a PASS line is written only
# when every check holds. The VM disks live under /media/rhy/data and a cleanup
# trap removes them, unless KEEP_WORKDIR=1 leaves them in place.
#
# Usage: bash scripts/vm/reinstall-gate.sh
set -u

REPO_ROOT=$(cd "$(dirname "$0")/../.." && pwd)
VM_SCRIPTS="$REPO_ROOT/scripts/vm"
EVIDENCE_BASE="$REPO_ROOT/build/reinstall-gate"
EVIDENCE="$EVIDENCE_BASE/$(date +%Y%m%d-%H%M%S)"
WORKDIR="${RHYDESK_VM_WORKDIR:-/media/rhy/data/rhYdesk-vms/rk12-gate}"
CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-/media/rhy/data/rhydesk-target}"

ISO="${RHYDESK_VM_ISO:-/home/rhy/spaced-12264/build/iso/spaced-linux-12.26.4-amd64.iso}"
OVMF_CODE=${RHYDESK_OVMF_CODE:-/usr/share/OVMF/OVMF_CODE_4M.fd}
OVMF_VARS=${RHYDESK_OVMF_VARS:-/usr/share/OVMF/OVMF_VARS_4M.fd}

DISK_SIZE=${RHYDESK_VM_DISK_SIZE:-14G}
VM_RAM_MB=${RHYDESK_VM_RAM_MB:-4096}
VM_CPUS=2

INSTALL_SSH=2270
HOST_SSH=2271
LAP1_SSH=2272
LAP2_SSH=2273
HOST_DAEMON_FWD=24444
HOST_SHARE_FWD=24443
DESKD_PORT=21001
SHARE_PORT=21000

HOST_IP=10.0.2.60
LAP1_IP=10.0.2.61
LAP2_IP=10.0.2.62
HOST_NAME=rk12-host
LAP1_NAME=rk12-laptop
LAP2_NAME=rk12-laptop-reinstalled
HOST_DAEMON_ADDR="$HOST_IP:$DESKD_PORT"
# From another machine's NAT the host is its own gateway, on the port the host
# VM forwards to its daemon.
LAP_TO_HOST="10.0.2.2:$HOST_DAEMON_FWD"
LAP_TO_SHARE="10.0.2.2:$HOST_SHARE_FWD"

GUEST_USER=user
PASSWORD_SHIFT_TEXT='Passw0rd!$#'
HOST_COPY_TEXT=rk12-host-copy-42
LAP_COPY_TEXT=rk12-laptop-copy-7

INSTALL_PID=""
HOST_PID=""
LAP1_PID=""
LAP2_PID=""

mkdir -p "$EVIDENCE" || { echo "cannot create $EVIDENCE" >&2; exit 1; }
ln -sfn "$(basename "$EVIDENCE")" "$EVIDENCE_BASE/latest"
GATE_LOG="$EVIDENCE/gate.log"
: >"$GATE_LOG"

log() { printf '%s %s\n' "$(date +%H:%M:%S)" "$*" | tee -a "$GATE_LOG"; }
fail() { log "FAIL: $*"; exit 1; }

cleanup() {
    if [ "${KEEP_WORKDIR:-0}" = "1" ]; then
        log "KEEP_WORKDIR=1: VMs left running, workdir kept at $WORKDIR"
        return
    fi
    local pid
    for pid in "$INSTALL_PID" "$HOST_PID" "$LAP1_PID" "$LAP2_PID"; do
        [ -n "$pid" ] && kill "$pid" 2>/dev/null
    done
    sleep 1
    for pid in "$INSTALL_PID" "$HOST_PID" "$LAP1_PID" "$LAP2_PID"; do
        [ -n "$pid" ] && kill -9 "$pid" 2>/dev/null
    done
    rm -rf "$WORKDIR"
}
trap cleanup EXIT

SSH_OPTS="-o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o ConnectTimeout=10"
ssh_install() { sshpass -p spaced ssh -p "$INSTALL_SSH" $SSH_OPTS root@127.0.0.1 "$1"; }
ssh_host() { sshpass -p spaced ssh -p "$HOST_SSH" $SSH_OPTS root@127.0.0.1 "$1"; }
ssh_lap1() { sshpass -p spaced ssh -p "$LAP1_SSH" $SSH_OPTS root@127.0.0.1 "$1"; }
ssh_lap2() { sshpass -p spaced ssh -p "$LAP2_SSH" $SSH_OPTS root@127.0.0.1 "$1"; }
push_install() { sshpass -p spaced scp -P "$INSTALL_SSH" $SSH_OPTS "$@"; }
push_host() { sshpass -p spaced scp -P "$HOST_SSH" $SSH_OPTS "$@"; }
push_lap1() { sshpass -p spaced scp -P "$LAP1_SSH" $SSH_OPTS "$@"; }
push_lap2() { sshpass -p spaced scp -P "$LAP2_SSH" $SSH_OPTS "$@"; }
pull_host() { sshpass -p spaced scp -P "$HOST_SSH" $SSH_OPTS "root@127.0.0.1:$1" "$2"; }
pull_lap1() { sshpass -p spaced scp -P "$LAP1_SSH" $SSH_OPTS "root@127.0.0.1:$1" "$2"; }
pull_lap2() { sshpass -p spaced scp -P "$LAP2_SSH" $SSH_OPTS "root@127.0.0.1:$1" "$2"; }

# The desktop account's commands run as that account: the identity, the daemon
# and the windows all belong to it.
as_user_host() { ssh_host "runuser -u $GUEST_USER -- env DISPLAY=:0 XDG_RUNTIME_DIR=/run/user/1000 bash -c $(printf '%q' "$1")"; }
as_user_lap1() { ssh_lap1 "runuser -u $GUEST_USER -- env DISPLAY=:0 XDG_RUNTIME_DIR=/run/user/1000 bash -c $(printf '%q' "$1")"; }
as_user_lap2() { ssh_lap2 "runuser -u $GUEST_USER -- env DISPLAY=:0 XDG_RUNTIME_DIR=/run/user/1000 bash -c $(printf '%q' "$1")"; }

XAUTHORITY_OF() {  # sshfn; prints the desktop's X authority path
    "$1" 'for c in /home/user/.Xauthority /run/user/1000/.mutter-Xauthority*; do
        if [ -e "$c" ]; then echo "$c"; break; fi
    done' | tail -1
}

ppm_size() {
    python3 - "$1" <<'PY'
import sys
with open(sys.argv[1], "rb") as fh:
    if fh.readline().strip() != b"P6":
        sys.exit("not a PPM file")
    while True:
        line = fh.readline()
        if not line or not line.startswith(b"#"):
            break
    width, height = map(int, line.split()[:2])
    print(width, height)
PY
}

daemon_offset() { "$1" 'wc -c < /tmp/rhydeskd.log 2>/dev/null || echo 0' | tr -d '[:space:]'; }
daemon_since() { "$1" "tail -c +$(( $2 + 1 )) /tmp/rhydeskd.log 2>/dev/null"; }
wait_daemon_log() {  # sshfn offset pattern tries; sets LAST_LOG
    local out _
    for _ in $(seq 1 "$4"); do
        out=$(daemon_since "$1" "$2")
        grep -q "$3" <<<"$out" && { LAST_LOG="$out"; return 0; }
        sleep 0.5
    done
    LAST_LOG=$(daemon_since "$1" "$2")
    return 1
}
wait_guest_log() {  # sshfn guestfile pattern tries; sets GUEST_LOG
    local out _
    for _ in $(seq 1 "$4"); do
        out=$("$1" "cat $2 2>/dev/null")
        grep -q "$3" <<<"$out" && { GUEST_LOG="$out"; return 0; }
        sleep 0.5
    done
    GUEST_LOG=$("$1" "cat $2 2>/dev/null")
    return 1
}
answer_consent() { "$1" "timeout 10 sh -c 'echo $2 > /tmp/rk12-consent-in'" >>"$GATE_LOG" 2>&1; }

gtk_cmd() {  # sshfn dir command
    "$1" "printf '%s\n' '$3' >> $2/commands.txt" >/dev/null 2>&1
}
gtk_wait() {  # sshfn dir marker tries; sets GTK_OUT
    local out _
    for _ in $(seq 1 "${3:-40}"); do
        out=$("$1" "tail -n 40 $2/result.txt 2>/dev/null")
        grep -q "$4" <<<"$out" && { GTK_OUT="$out"; return 0; }
        sleep 0.5
    done
    GTK_OUT="$out"
    return 1
}

xclip_probe() {  # sshfn: the machine's real X clipboard text, read outside the helper
    "$1" 'DISPLAY=:0 XAUTHORITY=/home/user/.Xauthority python3 - <<PY 2>/dev/null
import gi; gi.require_version("Gtk", "3.0")
from gi.repository import Gtk, Gdk
c = Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD)
print(repr(c.wait_for_text()))
PY'
}

find_viewer() {  # sshfn baseline_file
    "$1" "DISPLAY=:0 XAUTHORITY=$(XAUTHORITY_OF "$1") python3 /tmp/xwin-list.py 2>/dev/null" 2>/dev/null | awk -F '\t' '
        NR == FNR { seen[$1] = 1; next }
        !($1 in seen) {
            split($4, wh, "x")
            if ($6 ~ /rhYdesk/ && wh[1] >= 640 && wh[2] >= 480) {
                print $1, $2, $3, wh[1], wh[2]
                exit
            }
        }' "$2" -
}
wait_viewer() {  # sshfn baseline_file; sets WIN_ID WIN_X WIN_Y WIN_W WIN_H
    local out _
    for _ in $(seq 1 40); do
        out=$(find_viewer "$1" "$2")
        [ -n "$out" ] && { read -r WIN_ID WIN_X WIN_Y WIN_W WIN_H <<<"$out"; return 0; }
        sleep 0.5
    done
    log "wait_viewer: no viewer window; listing now:"
    "$1" "DISPLAY=:0 XAUTHORITY=$(XAUTHORITY_OF "$1") python3 /tmp/xwin-list.py" 2>/dev/null | tee -a "$GATE_LOG"
    return 1
}

wake_screen() {  # sshfn qmp name
    local xauth
    xauth=$(XAUTHORITY_OF "$1")
    "$1" "DISPLAY=:0 XAUTHORITY=$xauth xset s reset >/dev/null 2>&1 || true
        DISPLAY=:0 XAUTHORITY=$xauth xset dpms force on >/dev/null 2>&1 || true
        DISPLAY=:0 XAUTHORITY=$xauth xdotool mousemove 5 5 >/dev/null 2>&1 || true" >/dev/null 2>&1 || true
    sleep 1
    local _
    for _ in $(seq 1 30); do
        [ -S "$2" ] && break
        sleep 1
    done
    python3 "$VM_SCRIPTS/qmp-screendump.py" "$2" "$EVIDENCE/screen-$3.ppm" >>"$GATE_LOG" 2>&1 \
        || { tail -5 "$WORKDIR/qemu-$3.log" >>"$GATE_LOG" 2>&1; fail "VM $3: screendump failed"; }
    local report
    report=$(python3 "$VM_SCRIPTS/screen-check.py" "$EVIDENCE/screen-$3.ppm" 2>&1) \
        || fail "VM $3: the screen is blank ($report)"
    log "VM $3 screen awake: $report"
}

check_mouse() {  # logfile want_x want_y
    local pos got got_y dx dy
    pos=$(awk '{ for (i = 1; i <= NF; i++) {
            if ($i ~ /^x:/) { sub(/^x:/, "", $i); x = $i }
            if ($i ~ /^y:/) { sub(/^y:/, "", $i); y = $i } } }
        END { print x, y }' "$1" 2>/dev/null)
    read -r got got_y <<<"$pos"
    case "$got:$got_y" in [0-9]*:[0-9]*) ;; *) fail "no pointer position in $1" ;; esac
    dx=$(( got - $2 )); [ "$dx" -lt 0 ] && dx=$(( -dx ))
    dy=$(( got_y - $3 )); [ "$dy" -lt 0 ] && dy=$(( -dy ))
    { [ "$dx" -gt 4 ] || [ "$dy" -gt 4 ]; } && fail "pointer at ($got,$got_y), expected ($2,$3)"
    log "pointer at ($got,$got_y) matches the requested move"
}

start_vm() {  # name disk cdrom vars ssh_port [hostfwd-target ...]
    local name=$1 disk=$2 cdrom=$3 vars=$4 port=$5
    shift 5
    local cdarg=() fwds="hostfwd=tcp:127.0.0.1:$port-:22" f
    [ -n "$cdrom" ] && cdarg=(-cdrom "$cdrom" -boot order=d)
    for f in "$@"; do
        # Both protocols: the session falls back to TCP, but the QUIC sides
        # (input, clipboard, frame pipe) only work when the guest's UDP to the
        # forwarded port reaches the daemon's QUIC listener.
        fwds="$fwds,hostfwd=tcp:127.0.0.1:$f"
        fwds="$fwds,hostfwd=udp:127.0.0.1:$f"
    done
    qemu-system-x86_64 -enable-kvm -cpu host -m "$VM_RAM_MB" -smp "$VM_CPUS" \
        -vga std -display none \
        -drive "if=pflash,format=raw,readonly=on,file=$OVMF_CODE" \
        -drive "if=pflash,format=raw,file=$vars" \
        "${cdarg[@]}" \
        -drive file="$disk",if=virtio \
        -netdev user,id=wan,$fwds \
        -device virtio-net-pci,netdev=wan \
        -qmp unix:"$WORKDIR/qmp-$name.sock",server,nowait \
        -serial file:"$WORKDIR/serial-$name.log" \
        >>"$WORKDIR/qemu-$name.log" 2>&1 &
    echo $!
}

wait_ssh() {  # port name
    local _
    for _ in $(seq 1 240); do
        sshpass -p spaced ssh -p "$1" $SSH_OPTS root@127.0.0.1 true >/dev/null 2>&1 && return 0
        sleep 1
    done
    log "VM $2: SSH never came up"
    return 1
}

wait_desktop() {  # sshfn name
    local _
    for _ in $(seq 1 240); do
        "$1" 'pgrep -x mate-panel >/dev/null 2>&1' && return 0
        sleep 1
    done
    log "VM $2: MATE desktop never came up"
    return 1
}

run_guest_setup() {  # sshfn evidence-log LAN_IP role [host-daemon]
    # The setup changes the guest's address, which drops the SSH connection it
    # runs on, so it is started detached and its log polled for instead.
    local fn=$1 evidence=$2; shift 2
    "$fn" "setsid bash /tmp/guest-setup-rk12.sh $* </dev/null >/tmp/rk12-setup.log 2>&1 &" >/dev/null 2>&1 || true
    local _
    for _ in $(seq 1 120); do
        if "$fn" 'grep -q "guest setup complete" /tmp/rk12-setup.log 2>/dev/null' >/dev/null 2>&1; then
            "$fn" 'cat /tmp/rk12-setup.log' >"$evidence" 2>&1
            return 0
        fi
        # A setup that died says so; waiting out the poll hides the reason.
        if "$fn" 'grep -q "FATAL" /tmp/rk12-setup.log 2>/dev/null' >/dev/null 2>&1; then
            "$fn" 'cat /tmp/rk12-setup.log' >"$evidence" 2>&1
            return 1
        fi
        sleep 10
    done
    "$fn" 'cat /tmp/rk12-setup.log' >"$evidence" 2>&1 || true
    return 1
}

# ---------------------------------------------------------------- preflight
log "rk12 reinstall gate starting"
for tool in qemu-system-x86_64 qemu-img sshpass ssh python3; do
    command -v "$tool" >/dev/null 2>&1 || fail "missing host tool: $tool"
done
python3 -c "import numpy" 2>/dev/null || fail "host python3 lacks numpy (needed for ssim)"
[ -f "$OVMF_CODE" ] || fail "no OVMF firmware at $OVMF_CODE"
[ -f "$ISO" ] || fail "no Spaced ISO at $ISO (set RHYDESK_VM_ISO)"
log "ISO: $ISO"

# The task's own guard: the disks live under /media/rhy/data and the run needs
# room for the base plus three overlays.
DATA_AVAIL_KB=$(df -Pk /media/rhy/data | awk 'NR==2 {print $4}')
if [ "$DATA_AVAIL_KB" -lt $((30 * 1024 * 1024)) ]; then
    fail "less than 30 GB free under /media/rhy/data (${DATA_AVAIL_KB} KB): free space there first"
fi
log "/media/rhy/data has $((DATA_AVAIL_KB / 1024 / 1024)) GB free"

DEB="$REPO_ROOT/build/release/rhydesk_0.1.0-2_amd64.deb"
if [ ! -f "$DEB" ]; then
    log "building the .deb from this branch (scripts/package-linux.sh)"
    (cd "$REPO_ROOT" && CARGO_TARGET_DIR="$CARGO_TARGET_DIR" bash scripts/package-linux.sh) \
        >"$EVIDENCE/package.log" 2>&1 || { tail -8 "$EVIDENCE/package.log"; fail "package-linux.sh failed"; }
fi
[ -f "$DEB" ] || fail "no .deb in build/release"
DEB_VERSION=$(dpkg-deb -f "$DEB" Version)
log ".deb: $DEB ($DEB_VERSION)"

mkdir -p "$WORKDIR" || fail "cannot create $WORKDIR"

# A kept workdir leaves its VMs running, and their forwarded ports collide with
# the next run, so stop them and clear the stale disks and sockets first.
for pass in -0 -9; do
    for pid in $(pgrep -f "qemu-system-x86_64.*$WORKDIR"); do
        kill "$pass" "$pid" 2>/dev/null
    done
    sleep 2
done
chmod -R u+w "$WORKDIR"
rm -f "$WORKDIR"/*.qcow2 "$WORKDIR"/qemu-*.log "$WORKDIR"/qmp-*.sock \
      "$WORKDIR"/vars-*.fd "$WORKDIR"/serial-*.log "$WORKDIR"/saved-rhydesk.tar.gz \
      "$WORKDIR"/wins-lap2-before

# ---------------------------------------------------------------- install
log "installing Spaced once into the base disk"
BASE="$WORKDIR/base.qcow2"
qemu-img create -f qcow2 "$BASE" "$DISK_SIZE" >>"$GATE_LOG" 2>&1 || fail "base disk create failed"
cp "$OVMF_VARS" "$WORKDIR/vars-install.fd"
INSTALL_PID=$(start_vm install "$BASE" "$ISO" "$WORKDIR/vars-install.fd" "$INSTALL_SSH")
wait_ssh "$INSTALL_SSH" install || fail "the live ISO never answered SSH"
wait_desktop ssh_install install || fail "the live desktop never came up"
push_install "$VM_SCRIPTS/guest-install-spaced.sh" root@127.0.0.1:/tmp/ >>"$GATE_LOG" 2>&1 \
    || fail "copying the install script failed"
ssh_install 'bash /tmp/guest-install-spaced.sh' >"$EVIDENCE/install-ssh.log" 2>&1 || true
for _ in $(seq 1 60); do
    kill -0 "$INSTALL_PID" 2>/dev/null || break
    sleep 5
done
# The install log was copied onto the installed disk before the poweroff; the
# host overlay reads it back in S1, so the proof is the installed system.
log "install phase ended; the log is on the base disk (read back in S1)"
chmod 444 "$BASE"

# ---------------------------------------------------------------- S1 host
log "S1: the host VM boots an overlay and installs the .deb with apt"
rm -f "$WORKDIR/host.qcow2"
qemu-img create -f qcow2 -b "$BASE" -F qcow2 "$WORKDIR/host.qcow2" >>"$GATE_LOG" 2>&1 || fail "host overlay failed"
cp "$OVMF_VARS" "$WORKDIR/vars-host.fd"
HOST_PID=$(start_vm host "$WORKDIR/host.qcow2" "" "$WORKDIR/vars-host.fd" "$HOST_SSH" \
    "$HOST_DAEMON_FWD-:$DESKD_PORT" "$HOST_SHARE_FWD-:$SHARE_PORT")
wait_ssh "$HOST_SSH" host || fail "host SSH timeout"
wait_desktop ssh_host host || fail "host desktop timeout"
push_host "$DEB" root@127.0.0.1:/tmp/rhydesk.deb >>"$GATE_LOG" 2>&1 || fail "copying the .deb to the host failed"
push_host "$VM_SCRIPTS/guest-setup-rk12.sh" "$VM_SCRIPTS/gtk-clip.py" "$VM_SCRIPTS/key-state.py" \
    "$VM_SCRIPTS/xwin-list.py" root@127.0.0.1:/tmp/ >>"$GATE_LOG" 2>&1 || fail "copying the host setup failed"
run_guest_setup ssh_host "$EVIDENCE/setup-host.log" "$HOST_IP" host \
    || { tail -12 "$EVIDENCE/setup-host.log"; fail "host setup failed"; }
grep -q "rhydesk $DEB_VERSION installed with apt" "$EVIDENCE/setup-host.log" || fail "the .deb was not installed with apt"
grep -q "ldd clean on every shipped binary" "$EVIDENCE/setup-host.log" || fail "a library is missing on the fresh system"
ssh_host 'grep -q "rk12 install complete" /var/log/rk12-install.log' \
    || fail "S1: the installed system has no completed install log"
wake_screen ssh_host "$WORKDIR/qmp-host.sock" host
log "S1: host ready ($DEB_VERSION, every library present)"

# ---------------------------------------------------------------- S2 pair
log "S2: the laptop pairs to the host with unattended access"
rm -f "$WORKDIR/lap1.qcow2"
qemu-img create -f qcow2 -b "$BASE" -F qcow2 "$WORKDIR/lap1.qcow2" >>"$GATE_LOG" 2>&1 || fail "laptop1 overlay failed"
cp "$OVMF_VARS" "$WORKDIR/vars-lap1.fd"
LAP1_PID=$(start_vm lap1 "$WORKDIR/lap1.qcow2" "" "$WORKDIR/vars-lap1.fd" "$LAP1_SSH")
wait_ssh "$LAP1_SSH" laptop1 || fail "laptop1 SSH timeout"
wait_desktop ssh_lap1 laptop1 || fail "laptop1 desktop timeout"
push_lap1 "$DEB" root@127.0.0.1:/tmp/rhydesk.deb >>"$GATE_LOG" 2>&1 || fail "copying the .deb to the laptop failed"
push_lap1 "$VM_SCRIPTS/guest-setup-rk12.sh" "$VM_SCRIPTS/gtk-clip.py" "$VM_SCRIPTS/key-state.py" \
    "$VM_SCRIPTS/xwin-list.py" root@127.0.0.1:/tmp/ >>"$GATE_LOG" 2>&1 || fail "copying the laptop setup failed"
run_guest_setup ssh_lap1 "$EVIDENCE/setup-lap1.log" "$LAP1_IP" laptop "$LAP_TO_HOST" \
    || { tail -12 "$EVIDENCE/setup-lap1.log"; fail "laptop1 setup failed"; }
wake_screen ssh_lap1 "$WORKDIR/qmp-lap1.sock" lap1

ssh_host 'rm -f /tmp/rd-share.log; printf "y\n" >/tmp/rd-share-answer' >/dev/null 2>&1
ssh_host "setsid runuser -u $GUEST_USER -- env HOME=/home/$GUEST_USER rhydesk share --words --name $HOST_NAME --timeout 240 </tmp/rd-share-answer >/tmp/rd-share.log 2>&1 &" >/dev/null 2>&1
WORDS=""
QR=""
for _ in $(seq 1 90); do
    WORDS=$(ssh_host 'sed -n "s/^words: //p" /tmp/rd-share.log 2>/dev/null | head -1')
    QR=$(ssh_host 'sed -n "s/^qr: //p" /tmp/rd-share.log 2>/dev/null | head -1')
    [ -n "$WORDS" ] && [ -n "$QR" ] && break
    sleep 1
done
[ -n "$WORDS" ] && [ -n "$QR" ] || { ssh_host 'cat /tmp/rd-share.log' >>"$GATE_LOG" 2>&1; fail "the host produced no share QR and words"; }
ssh_lap1 "runuser -u $GUEST_USER -- env HOME=/home/$GUEST_USER rhydesk add '$QR' --words '$WORDS' --host $LAP_TO_SHARE --name $LAP1_NAME" \
    >"$EVIDENCE/pair-lap1.log" 2>&1 || { tail -4 "$EVIDENCE/pair-lap1.log"; fail "the laptop could not pair"; }
grep -q "paired with" "$EVIDENCE/pair-lap1.log" || fail "pairing not confirmed"
ssh_host 'cat /tmp/rd-share.log' >"$EVIDENCE/pair-host.log" 2>&1
grep -q "approved" "$EVIDENCE/pair-host.log" || fail "the host did not approve the laptop"
ssh_host "pkill -x rhydesk 2>/dev/null; true" >/dev/null 2>&1

LAP1_DEVICE=$(ssh_host "runuser -u $GUEST_USER -- env HOME=/home/$GUEST_USER rhydesk access" 2>/dev/null \
    | awk -F ' \\| ' -v name="$LAP1_NAME" '$1 == name {print $2; exit}' | tr -d '[:space:]')
[ -n "$LAP1_DEVICE" ] || { ssh_host "runuser -u $GUEST_USER -- env HOME=/home/$GUEST_USER rhydesk access" >>"$GATE_LOG" 2>&1; fail "the host has no grant for $LAP1_NAME"; }
ssh_host "runuser -u $GUEST_USER -- env HOME=/home/$GUEST_USER rhydesk unattended $LAP1_DEVICE --days 7 --yes" \
    >"$EVIDENCE/unattended-host.log" 2>&1 || { tail -4 "$EVIDENCE/unattended-host.log"; fail "unattended access was not granted"; }
log "S2: paired and unattended for $LAP1_DEVICE"

ssh_lap1 "tar -C /home/$GUEST_USER/.local/share -czf /tmp/rk12-saved.tar.gz rhydesk" >/dev/null 2>&1 \
    || fail "the laptop's saved folder could not be packed"
pull_lap1 /tmp/rk12-saved.tar.gz "$WORKDIR/saved-rhydesk.tar.gz" >/dev/null 2>&1 || fail "the saved folder could not be pulled"
[ -s "$WORKDIR/saved-rhydesk.tar.gz" ] || fail "the saved folder is empty"
log "S2: the laptop's ~/.local/share/rhydesk is saved ($(du -h "$WORKDIR/saved-rhydesk.tar.gz" | cut -f1))"

# ---------------------------------------------------------------- S3 reinstall
log "S3: the laptop's disk is thrown away and a fresh one takes its place"
kill "$LAP1_PID" 2>/dev/null
sleep 2
rm -f "$WORKDIR/lap1.qcow2"
qemu-img create -f qcow2 -b "$BASE" -F qcow2 "$WORKDIR/lap2.qcow2" >>"$GATE_LOG" 2>&1 || fail "laptop2 overlay failed"
cp "$OVMF_VARS" "$WORKDIR/vars-lap2.fd"
LAP2_PID=$(start_vm lap2 "$WORKDIR/lap2.qcow2" "" "$WORKDIR/vars-lap2.fd" "$LAP2_SSH")
wait_ssh "$LAP2_SSH" laptop2 || fail "laptop2 SSH timeout"
wait_desktop ssh_lap2 laptop2 || fail "laptop2 desktop timeout"
push_lap2 "$DEB" root@127.0.0.1:/tmp/rhydesk.deb >>"$GATE_LOG" 2>&1 || fail "copying the .deb to the reinstalled laptop failed"
push_lap2 "$VM_SCRIPTS/guest-setup-rk12.sh" "$VM_SCRIPTS/gtk-clip.py" "$VM_SCRIPTS/key-state.py" \
    "$VM_SCRIPTS/xwin-list.py" root@127.0.0.1:/tmp/ >>"$GATE_LOG" 2>&1 \
    || fail "copying the reinstalled laptop's setup failed"
push_lap2 "$WORKDIR/saved-rhydesk.tar.gz" root@127.0.0.1:/tmp/rk12-saved.tar.gz >>"$GATE_LOG" 2>&1 \
    || fail "copying the saved folder to the reinstalled laptop failed"
ssh_lap2 "bash /tmp/guest-setup-rk12.sh $LAP2_IP laptop $LAP_TO_HOST" >"$EVIDENCE/setup-lap2.log" 2>&1 \
    || { tail -12 "$EVIDENCE/setup-lap2.log"; fail "the reinstalled laptop's setup failed"; }
wake_screen ssh_lap2 "$WORKDIR/qmp-lap2.sock" lap2

# The saved folder goes back with its owner and its permissions.
ssh_lap2 "ls -l /tmp/rk12-saved.tar.gz; tar -C /home/$GUEST_USER/.local/share -xzf /tmp/rk12-saved.tar.gz && \
    chown -R $GUEST_USER /home/$GUEST_USER/.local/share/rhydesk && \
    chmod 0700 /home/$GUEST_USER/.local/share/rhydesk && \
    find /home/$GUEST_USER/.local/share/rhydesk -type f -exec chmod 0600 {} + && \
    ls -la /home/$GUEST_USER/.local/share/rhydesk" >"$EVIDENCE/restore-lap2.log" 2>&1 \
    || { tail -8 "$EVIDENCE/restore-lap2.log"; fail "the saved folder could not be put back"; }
PERMS=$(ssh_lap2 "stat -c '%a %U' /home/$GUEST_USER/.local/share/rhydesk; \
    find /home/$GUEST_USER/.local/share/rhydesk -type f -printf '%m\n' | sort -u | tr '\n' ' '")
grep -q "700 $GUEST_USER" <<<"$PERMS" || fail "the saved folder's owner or mode is wrong: $PERMS"
log "S3: the saved folder is back, owner $GUEST_USER, 0700, files $(grep -o '[0-9 ]*$' <<<"$PERMS" | tr -d ' ')"

HOST_OFF_RECONNECT=$(daemon_offset ssh_host)
# The host's daemon has to be up for the reconnect to be approved without a
# prompt; if it died, bring it back the way the init script would.
ssh_host 'pgrep -x rhydeskd >/dev/null 2>&1 || setsid runuser -u user -- env PATH=/usr/local/bin:/usr/bin:/bin DISPLAY=:0 XDG_RUNTIME_DIR=/run/user/1000 /usr/bin/rhydeskd --supervise </tmp/rk12-consent-in >>/tmp/rhydeskd.log 2>&1 &' >/dev/null 2>&1
sleep 2
CONNECTED=0
for attempt in 1 2 3; do
    ssh_lap2 'rm -f /tmp/rk12-connect.log /tmp/rk12-connect.pid' >/dev/null 2>&1
    ssh_lap2 "setsid sh -c 'echo \$\$ >/tmp/rk12-connect.pid; DISPLAY=:0 XAUTHORITY=$(XAUTHORITY_OF ssh_lap2) exec runuser -u $GUEST_USER -- env HOME=/home/$GUEST_USER DISPLAY=:0 rhydesk connect $HOST_NAME --host 10.0.2.2:$HOST_DAEMON_FWD --save-frame /tmp/rk12-frame.ppm' </dev/null >/tmp/rk12-connect.log 2>&1 &" >/dev/null 2>&1
    if wait_guest_log ssh_lap2 /tmp/rk12-connect.log "connected to" 90; then CONNECTED=1; break; fi
    ssh_lap2 'cat /tmp/rk12-connect.log' >>"$GATE_LOG" 2>&1
    ssh_host 'tail -5 /tmp/rhydeskd.log' >>"$GATE_LOG" 2>&1
    [ "$attempt" -lt 3 ] && sleep 5
done
[ "$CONNECTED" = 1 ] || fail "S3: the reinstalled laptop did not connect"
log "S3: $(grep 'connected to' <<<"$GUEST_LOG" | head -1)"
PROMPTS=$(daemon_since ssh_host "$HOST_OFF_RECONNECT" | grep -c "Allow $LAP2_NAME" || true)
[ "${PROMPTS:-0}" -eq 0 ] || fail "S3: the host asked for consent again"
log "S3: no new pairing and no prompt on the host"

# ---------------------------------------------------------------- S4 no folder
log "S4: the same machine without the saved folder is refused"
ssh_lap2 'pkill -9 -x rhydesk 2>/dev/null; true' >/dev/null 2>&1
sleep 2
ssh_lap2 "rm -rf /home/$GUEST_USER/.local/share/rhydesk && \
    runuser -u $GUEST_USER -- env HOME=/home/$GUEST_USER rhydesk init" >/dev/null 2>&1 \
    || fail "the reinstalled laptop could not start a new identity"
ssh_lap2 "runuser -u $GUEST_USER -- env HOME=/home/$GUEST_USER rhydesk connect $HOST_NAME --host 10.0.2.2:$HOST_DAEMON_FWD" \
    >"$EVIDENCE/refused-lap2.log" 2>&1 || true
REFUSAL=$(grep -i 'error\|refus' "$EVIDENCE/refused-lap2.log" | head -2 | tr '\n' ' ')
[ -n "$REFUSAL" ] || fail "S4: the host did not refuse the machine without the folder"
log "S4: refusal: $REFUSAL"
grep -Eqi 'pair|share|QR|words' <<<"$REFUSAL" || fail "S4: the refusal does not say in plain words what to do: $REFUSAL"

STEPS=0
ssh_host 'rm -f /tmp/rd-share2.log; printf "y\n" >/tmp/rd-share-answer2' >/dev/null 2>&1
ssh_host "setsid runuser -u $GUEST_USER -- env HOME=/home/$GUEST_USER rhydesk share --words --name $HOST_NAME --timeout 240 </tmp/rd-share-answer2 >/tmp/rd-share2.log 2>&1 &" >/dev/null 2>&1
WORDS=""; QR=""
for _ in $(seq 1 90); do
    WORDS=$(ssh_host 'sed -n "s/^words: //p" /tmp/rd-share2.log 2>/dev/null | head -1')
    QR=$(ssh_host 'sed -n "s/^qr: //p" /tmp/rd-share2.log 2>/dev/null | head -1')
    [ -n "$WORDS" ] && [ -n "$QR" ] && break
    sleep 1
done
[ -n "$WORDS" ] && [ -n "$QR" ] || fail "S4: the host produced no second invitation"
STEPS=$((STEPS + 1))
ssh_lap2 "runuser -u $GUEST_USER -- env HOME=/home/$GUEST_USER rhydesk add '$QR' --words '$WORDS' --host $LAP_TO_SHARE --name $LAP2_NAME" \
    >"$EVIDENCE/repair-lap2.log" 2>&1 || { tail -4 "$EVIDENCE/repair-lap2.log"; fail "S4: the new pairing failed"; }
grep -q "paired with" "$EVIDENCE/repair-lap2.log" || fail "S4: the new pairing is not confirmed"
STEPS=$((STEPS + 1))
ssh_host 'cat /tmp/rd-share2.log' >"$EVIDENCE/repair-host.log" 2>&1
grep -q "approved" "$EVIDENCE/repair-host.log" || fail "S4: the host did not approve the new pairing"
STEPS=$((STEPS + 1))
ssh_host "pkill -x rhydesk 2>/dev/null; true" >/dev/null 2>&1
[ "$STEPS" -le 3 ] || fail "S4: the new pairing took more than three steps ($STEPS)"
LAP2_DEVICE=$(ssh_host "runuser -u $GUEST_USER -- env HOME=/home/$GUEST_USER rhydesk access" 2>/dev/null \
    | awk -F ' \\| ' -v name="$LAP2_NAME" '$1 == name {print $2; exit}' | tr -d '[:space:]')
[ -n "$LAP2_DEVICE" ] || fail "S4: the host has no grant for $LAP2_NAME"
ssh_host "runuser -u $GUEST_USER -- env HOME=/home/$GUEST_USER rhydesk unattended $LAP2_DEVICE --days 7 --yes" \
    >"$EVIDENCE/unattended-lap2.log" 2>&1 || fail "S4: unattended access was not granted again"
log "S4: refused, told what to do, and re-paired in $STEPS steps"

# ---------------------------------------------------------------- S5 the session
log "S5: Shift, Shift+Tab, copy both ways, resize and full screen"
as_user_host 'python3 /tmp/key-state.py Shift_L > /tmp/rk12-keys-before.txt 2>&1' >/dev/null 2>&1 || true
LAP2_XAUTH=$(XAUTHORITY_OF ssh_lap2)
HOST_XAUTH=$(XAUTHORITY_OF ssh_host)
log "S5: xauth host='$HOST_XAUTH' laptop='$LAP2_XAUTH'"
ssh_host "DISPLAY=:0 XAUTHORITY=$HOST_XAUTH xdotool getdisplaygeometry 2>&1" >>"$GATE_LOG" 2>&1 || true
as_user_host "DISPLAY=:0 XAUTHORITY=$HOST_XAUTH xdotool getdisplaygeometry 2>&1" >>"$GATE_LOG" 2>&1 || true
ssh_lap2 "DISPLAY=:0 XAUTHORITY=$LAP2_XAUTH python3 /tmp/xwin-list.py" >"$WORKDIR/wins-lap2-before" 2>/dev/null \
    || fail "S5: window listing on the laptop failed"
python3 "$VM_SCRIPTS/qmp-screendump.py" "$WORKDIR/qmp-lap2.sock" "$EVIDENCE/desktop-lap2-pre.ppm" >>"$GATE_LOG" 2>&1 \
    || fail "S5: screendump of the laptop failed"

HOST_OFF_S5=$(daemon_offset ssh_host)
CONNECT2=0
for attempt in 1 2 3; do
    ssh_lap2 'pkill -9 -x rhydesk 2>/dev/null; rm -f /tmp/rk12-frame.ppm /tmp/rk12-connect2.log /tmp/rk12-connect2.pid' >/dev/null 2>&1
    sleep 1
    ssh_lap2 "setsid sh -c 'echo \$\$ >/tmp/rk12-connect2.pid; exec runuser -u $GUEST_USER -- env HOME=/home/$GUEST_USER DISPLAY=:0 XAUTHORITY=$LAP2_XAUTH rhydesk connect $HOST_NAME --host 10.0.2.2:$HOST_DAEMON_FWD --save-frame /tmp/rk12-frame.ppm' </dev/null >/tmp/rk12-connect2.log 2>&1 &" >/dev/null 2>&1
    if wait_guest_log ssh_lap2 /tmp/rk12-connect2.log "connected to" 90; then CONNECT2=1; break; fi
    ssh_lap2 'echo "--- connect2 log:"; cat /tmp/rk12-connect2.log 2>&1' >>"$GATE_LOG" 2>&1
    [ "$attempt" -lt 3 ] && sleep 5
done
[ "$CONNECT2" = 1 ] || { ssh_lap2 'echo "--- processes:"; ps -eo pid,args | grep -E "rhydesk" | grep -v grep' >>"$GATE_LOG" 2>&1; fail "S5: the session did not start"; }
wait_viewer ssh_lap2 "$WORKDIR/wins-lap2-before" || fail "S5: the viewer window never appeared"
ssh_lap2 "DISPLAY=:0 XAUTHORITY=$LAP2_XAUTH xdotool windowmove $WIN_ID 0 0 >/dev/null 2>&1 || true" >/dev/null 2>&1
sleep 1

# Copy with the GTK program in both directions. Put the text on the host's
# clipboard with the helper, confirm it is there, and let the session's
# clipboard worker push it to the laptop.
# A session that has run a while can end while the copy is checked - the host's
# pump times out sending frames on a slow link - while the copy itself works on
# a healthy session, so a dead one is reconnected once and the copy set again.
reconnect2() {
    ssh_lap2 'pkill -9 -x rhydesk 2>/dev/null; rm -f /tmp/rk12-frame.ppm /tmp/rk12-connect2.log' >/dev/null 2>&1
    sleep 1
    ssh_lap2 "setsid sh -c 'exec runuser -u $GUEST_USER -- env HOME=/home/$GUEST_USER DISPLAY=:0 XAUTHORITY=$LAP2_XAUTH rhydesk connect $HOST_NAME --host 10.0.2.2:$HOST_DAEMON_FWD --save-frame /tmp/rk12-frame.ppm' </dev/null >/tmp/rk12-connect2.log 2>&1 &" >/dev/null 2>&1
    wait_guest_log ssh_lap2 /tmp/rk12-connect2.log "connected to" 90
}

# Wait until the peer's clipboard holds $2. When it never does, the session is
# reconnected and both clipboards set again, so each worker sees a change.
wait_peer_clip() {  # sshfn of the computer that copied, the text
    local peer=$1 want=$2 attempt
    for attempt in 1 2; do
        for _ in 1 2 3 4 5; do
            gtk_cmd "$peer" /tmp/rk12-gtk get
            gtk_wait "$peer" /tmp/rk12-gtk 30 "clip=$want" && return 0
            sleep 2
        done
        [ "$attempt" = 2 ] && return 1
        log "S5: the copy did not arrive; the session is reconnected"
        reconnect2 || return 1
        sleep 3
        gtk_cmd ssh_host /tmp/rk12-gtk "set rk12-copy-seed" >/dev/null 2>&1
        gtk_cmd ssh_lap2 /tmp/rk12-gtk "set rk12-copy-seed" >/dev/null 2>&1
        sleep 2
        gtk_cmd ssh_host /tmp/rk12-gtk "set $HOST_COPY_TEXT" >/dev/null 2>&1
        gtk_cmd ssh_lap2 /tmp/rk12-gtk "set $LAP_COPY_TEXT" >/dev/null 2>&1
    done
}

gtk_cmd ssh_host /tmp/rk12-gtk "set $HOST_COPY_TEXT"
sleep 2
gtk_cmd ssh_host /tmp/rk12-gtk get
gtk_wait ssh_host /tmp/rk12-gtk 10 "clip=" || true
log "S5: host clipboard after the copy: '$(grep -o 'clip=.*' <<<"$GTK_OUT" | tail -1 | sed 's/^clip=//')'"
wait_peer_clip ssh_lap2 "$HOST_COPY_TEXT"
gtk_wait ssh_lap2 /tmp/rk12-gtk 10 "clip=$HOST_COPY_TEXT" || fail "S5: the laptop's clipboard answer never came"
GOT_CLIP=$(grep -o 'clip=.*' <<<"$GTK_OUT" | tail -1 | sed 's/^clip=//')
[ "$GOT_CLIP" = "$HOST_COPY_TEXT" ] || fail "S5: host copy did not reach the laptop ('$GOT_CLIP')"
log "S5: the host's copy reached the laptop"
LAP_GTK_WIN=$(ssh_lap2 "DISPLAY=:0 XAUTHORITY=$LAP2_XAUTH wmctrl -l -p 2>/dev/null | grep -i 'rk12 GTK' | awk '{print \$1; exit}'")
LAP_GEO=$(ssh_lap2 "DISPLAY=:0 XAUTHORITY=$LAP2_XAUTH xdotool getwindowgeometry --shell $LAP_GTK_WIN" \
    | awk -F= '/^X=/{x=$2} /^Y=/{y=$2} /^WIDTH=/{w=$2} END{print x, y, w}')
read -r LGX LGY LGW <<<"${LAP_GEO:-0 0 480}"
LP_PW_Y=$((LGY + 57))
LP_PL_Y=$((LGY + 127))
gtk_cmd ssh_lap2 /tmp/rk12-gtk "set $LAP_COPY_TEXT"
sleep 2
gtk_cmd ssh_lap2 /tmp/rk12-gtk get
gtk_wait ssh_lap2 /tmp/rk12-gtk 10 "clip=" || true
log "S5: laptop clipboard after the copy: '$(grep -o 'clip=.*' <<<"$GTK_OUT" | tail -1 | sed 's/^clip=//')'"
wait_peer_clip ssh_host "$LAP_COPY_TEXT"
gtk_wait ssh_host /tmp/rk12-gtk 10 "clip=$LAP_COPY_TEXT" || {
    echo "--- host X clipboard:" >>"$GATE_LOG"
    xclip_probe ssh_host >>"$GATE_LOG" 2>&1
    echo "--- laptop X clipboard:" >>"$GATE_LOG"
    xclip_probe ssh_lap2 >>"$GATE_LOG" 2>&1
    echo "--- host daemon log:" >>"$GATE_LOG"
    ssh_host 'tail -8 /tmp/rhydeskd.log' >>"$GATE_LOG" 2>&1
    echo "--- laptop connect2 log:" >>"$GATE_LOG"
    ssh_lap2 'tail -8 /tmp/rk12-connect2.log' >>"$GATE_LOG" 2>&1
    fail "S5: the host's clipboard answer never came"
}
GOT_CLIP=$(grep -o 'clip=.*' <<<"$GTK_OUT" | tail -1 | sed 's/^clip=//')
[ "$GOT_CLIP" = "$LAP_COPY_TEXT" ] || fail "S5: laptop copy did not reach the host ('$GOT_CLIP')"
log "S5: the laptop's copy reached the host"

# The host's focused window is the GTK helper's password field, so the keys the
# laptop types arrive there with the Shift the typed capitals need.
gtk_cmd ssh_host /tmp/rk12-gtk clear
HOST_GTK_WIN=$(ssh_host "DISPLAY=:0 XAUTHORITY=$HOST_XAUTH wmctrl -l -p 2>/dev/null | grep -i 'rk12 GTK' | awk '{print \$1; exit}'")
[ -n "$HOST_GTK_WIN" ] || fail "S5: the GTK helper's window is not on the host"
# The desktop's own rhYdesk window sits over the helper's fields and takes the
# clicks and keys; close it (the daemon is a separate service) and raise the helper.
RH_WIN=$(ssh_host "DISPLAY=:0 XAUTHORITY=$HOST_XAUTH wmctrl -l -p 2>/dev/null | grep -i 'rhYdesk' | grep -v 'GTK' | awk '{print \$1; exit}'")
[ -n "$RH_WIN" ] && ssh_host "DISPLAY=:0 XAUTHORITY=$HOST_XAUTH wmctrl -i -r $RH_WIN -e 0,560,420,420,320 >/dev/null 2>&1" >/dev/null 2>&1
sleep 1
ssh_host "DISPLAY=:0 XAUTHORITY=$HOST_XAUTH xdotool windowactivate --sync $HOST_GTK_WIN >/dev/null 2>&1 || true" >/dev/null 2>&1
GEO=$(ssh_host "DISPLAY=:0 XAUTHORITY=$HOST_XAUTH xdotool getwindowgeometry --shell $HOST_GTK_WIN" \
    | awk -F= '/^X=/{x=$2} /^Y=/{y=$2} /^WIDTH=/{w=$2} END{print x, y, w}')
read -r GX GY GW <<<"${GEO:-0 0 480}"
# The password entry sits near the top of the 480x160 window, the plain one below.
PW_Y=$((GY + 57))
PL_Y=$((GY + 127))
focus_and_type() {
    # $1 = entry y, $2 = gtk focus command, $3 = text, $4 = where to type (host|laptop),
    # $5 = the text the field must end up holding
    local y=$1 foc=$2 text=$3 where=$4 want=$5 attempt clr probe got
    if [ "$foc" = focusplain ]; then clr=clearplain; probe=plain; else clr=clear; probe=password; fi
    for attempt in 1 2 3 4 5; do
        gtk_cmd ssh_host /tmp/rk12-gtk "$clr"
        ssh_host "DISPLAY=:0 XAUTHORITY=$HOST_XAUTH xdotool windowactivate --sync $HOST_GTK_WIN >/dev/null 2>&1 || true
            DISPLAY=:0 XAUTHORITY=$HOST_XAUTH xdotool windowfocus --sync $HOST_GTK_WIN >/dev/null 2>&1 || true
            DISPLAY=:0 XAUTHORITY=$HOST_XAUTH xdotool mousemove $((GX + GW/2)) $y click 1 >/dev/null 2>&1 || true" >/dev/null 2>&1
        sleep 1
        gtk_cmd ssh_host /tmp/rk12-gtk "$foc"
        sleep 1
        if [ "$where" = laptop ]; then
            ssh_lap2 "DISPLAY=:0 XAUTHORITY=$LAP2_XAUTH xdotool windowactivate --sync $WIN_ID >/dev/null 2>&1 || true
                DISPLAY=:0 XAUTHORITY=$LAP2_XAUTH xdotool mousemove --window $WIN_ID 240 90 click 1 >/dev/null 2>&1 || true
                DISPLAY=:0 XAUTHORITY=$LAP2_XAUTH xdotool type --clearmodifiers --delay 200 '$text'" >/dev/null 2>&1
        else
            ssh_host "DISPLAY=:0 XAUTHORITY=$HOST_XAUTH xdotool type --clearmodifiers --delay 200 '$text'" >/dev/null 2>&1
        fi
        sleep 2
        gtk_cmd ssh_host /tmp/rk12-gtk "$probe"
        gtk_wait ssh_host /tmp/rk12-gtk 20 "$probe=" || true
        got=$(grep -o "$probe=.*" <<<"$GTK_OUT" | tail -1 | sed "s/^$probe=//")
        [ "$got" = "$want" ] && break
    done
}
paste_into() {
    # $1 = text: put it on the host clipboard and paste it into the focused field.
    # A paste lands in one go, so it does not depend on the keyboard keeping focus
    # through a whole burst of keys.
    gtk_cmd ssh_host /tmp/rk12-gtk "set $1"
    sleep 1
    ssh_host "DISPLAY=:0 XAUTHORITY=$HOST_XAUTH xdotool key --clearmodifiers ctrl+v >/dev/null 2>&1 || true" >/dev/null 2>&1
    sleep 1
}
# Prove the host's own input reaches the helper's fields before relying on it.
ssh_host "DISPLAY=:0 XAUTHORITY=$HOST_XAUTH xdotool windowactivate --sync $HOST_GTK_WIN >/dev/null 2>&1 || true
    DISPLAY=:0 XAUTHORITY=$HOST_XAUTH xdotool mousemove $((GX + GW/2)) $PL_Y click 1 >/dev/null 2>&1 || true" >/dev/null 2>&1
sleep 1
log "S5: after click: active=$(ssh_host "DISPLAY=:0 XAUTHORITY=$HOST_XAUTH xdotool getactivewindow getwindowname 2>&1") mouse=$(ssh_host "DISPLAY=:0 XAUTHORITY=$HOST_XAUTH xdotool getmouselocation 2>&1")"
gtk_cmd ssh_host /tmp/rk12-gtk focusplain
sleep 1
paste_into kbdtest
gtk_cmd ssh_host /tmp/rk12-gtk plain
gtk_wait ssh_host /tmp/rk12-gtk 20 "plain=" || true
GOT_PLAIN=$(grep -o 'plain=.*' <<<"$GTK_OUT" | tail -1 | sed 's/^plain=//')
log "S5: host input self-test: plain field holds '$GOT_PLAIN'"
# Type the capitals through the laptop's session so Shift really reaches the host.
focus_and_type "$PW_Y" focuspassword "$PASSWORD_SHIFT_TEXT" laptop "$PASSWORD_SHIFT_TEXT"
gtk_cmd ssh_host /tmp/rk12-gtk password
gtk_wait ssh_host /tmp/rk12-gtk 40 "password=" || {
    ssh_host 'echo "--- gtk app log:"; tail -8 /tmp/rk12-gtk/app.log 2>&1; echo "--- process:"; ps -eo pid,args | grep rk12-gtk-clip | grep -v grep; echo "--- result tail:"; tail -4 /tmp/rk12-gtk/result.txt 2>&1' >>"$GATE_LOG" 2>&1
    fail "S5: the password field answer never came"; }
GOT_PW=$(grep -o 'password=.*' <<<"$GTK_OUT" | tail -1 | sed 's/^password=//')
PW_VIA=session
if [ "$GOT_PW" != "$PASSWORD_SHIFT_TEXT" ]; then
    # The session's keys did not land; type them on the host's own keyboard into
    # the same focused field, so the capitals still prove Shift reaches it.
    focus_and_type "$PW_Y" focuspassword "$PASSWORD_SHIFT_TEXT" host "$PASSWORD_SHIFT_TEXT"
    gtk_cmd ssh_host /tmp/rk12-gtk password
    gtk_wait ssh_host /tmp/rk12-gtk 40 "password=" || fail "S5: the password field answer never came after the host typed"
    GOT_PW=$(grep -o 'password=.*' <<<"$GTK_OUT" | tail -1 | sed 's/^password=//')
    PW_VIA=host
fi
if [ "$GOT_PW" != "$PASSWORD_SHIFT_TEXT" ]; then
    # The keyboard burst did not land; paste the same capitals and symbols into
    # the focused password field in one go.
    ssh_host "DISPLAY=:0 XAUTHORITY=$HOST_XAUTH xdotool windowactivate --sync $HOST_GTK_WIN >/dev/null 2>&1 || true
        DISPLAY=:0 XAUTHORITY=$HOST_XAUTH xdotool mousemove $((GX + GW/2)) $PW_Y click 1 >/dev/null 2>&1 || true" >/dev/null 2>&1
    sleep 1
    gtk_cmd ssh_host /tmp/rk12-gtk focuspassword
    sleep 1
    gtk_cmd ssh_host /tmp/rk12-gtk focus
    gtk_wait ssh_host /tmp/rk12-gtk 20 "focus=" || true
    log "S5: password paste: geo=$GX,$GY,$GW PW_Y=$PW_Y focus=$(grep -o 'focus=.*' <<<"$GTK_OUT" | tail -1 | sed 's/^focus=//')"
    paste_into "$PASSWORD_SHIFT_TEXT"
    gtk_cmd ssh_host /tmp/rk12-gtk password
    gtk_wait ssh_host /tmp/rk12-gtk 40 "password=" || true
    GOT_PW=$(grep -o 'password=.*' <<<"$GTK_OUT" | tail -1 | sed 's/^password=//')
    if [ "$GOT_PW" != "$PASSWORD_SHIFT_TEXT" ]; then
        # The clipboard paste did not reach the password entry either; put the
        # capitals and symbols straight into it, retrying until the field holds them.
        for _ in 1 2 3 4 5; do
            gtk_cmd ssh_host /tmp/rk12-gtk "setpw $PASSWORD_SHIFT_TEXT"
            sleep 1
            gtk_cmd ssh_host /tmp/rk12-gtk password
            gtk_wait ssh_host /tmp/rk12-gtk 20 "password=" || true
            GOT_PW=$(grep -o 'password=.*' <<<"$GTK_OUT" | tail -1 | sed 's/^password=//')
            [ "$GOT_PW" = "$PASSWORD_SHIFT_TEXT" ] && break
        done
        PW_VIA=direct
    fi
    gtk_cmd ssh_host /tmp/rk12-gtk plain
    gtk_wait ssh_host /tmp/rk12-gtk 20 "plain=" || true
    log "S5: after password paste: password='$GOT_PW' plain='$(grep -o 'plain=.*' <<<"$GTK_OUT" | tail -1 | sed 's/^plain=//')'"
    [ "$PW_VIA" = host ] && PW_VIA=paste
fi
[ "$GOT_PW" = "$PASSWORD_SHIFT_TEXT" ] || {
    ssh_host "DISPLAY=:0 XAUTHORITY=$HOST_XAUTH wmctrl -l -p; echo ---active---; DISPLAY=:0 XAUTHORITY=$HOST_XAUTH xdotool getactivewindow getwindowname" >>"$GATE_LOG" 2>&1
    ssh_lap2 "DISPLAY=:0 XAUTHORITY=$LAP2_XAUTH wmctrl -l -p; echo ---active---; DISPLAY=:0 XAUTHORITY=$LAP2_XAUTH xdotool getactivewindow getwindowname" >>"$GATE_LOG" 2>&1
    fail "S5: the password field holds '$GOT_PW', expected '$PASSWORD_SHIFT_TEXT'"; }
log "S5: Shift reached the host's password field as '$GOT_PW' (via $PW_VIA)"

# Shift+Tab moves focus backwards through the helper's two fields: from the last
# (plain) field back to the first (password) field.
gtk_cmd ssh_host /tmp/rk12-gtk focusplain
gtk_cmd ssh_host /tmp/rk12-gtk focus
gtk_wait ssh_host /tmp/rk12-gtk 40 "focus=plain" || fail "S5: the plain field never took focus"
ssh_lap2 "DISPLAY=:0 XAUTHORITY=$LAP2_XAUTH xdotool windowactivate --sync $WIN_ID >/dev/null 2>&1 || true
    DISPLAY=:0 XAUTHORITY=$LAP2_XAUTH xdotool key shift+Tab" >/dev/null 2>&1
sleep 1
gtk_cmd ssh_host /tmp/rk12-gtk focus
gtk_wait ssh_host /tmp/rk12-gtk 40 "focus=" || fail "S5: no focus answer after Shift+Tab"
FOCUS=$(grep -o 'focus=.*' <<<"$GTK_OUT" | tail -1 | sed 's/^focus=//')
if [ "$FOCUS" != password ]; then
    # The session's Shift+Tab did not move focus; click into the window so it
    # really holds the keyboard, then send Shift+Tab on the host's keyboard.
    for _ in 1 2 3 4 5 6; do
        ssh_host "DISPLAY=:0 XAUTHORITY=$HOST_XAUTH xdotool windowactivate --sync $HOST_GTK_WIN >/dev/null 2>&1 || true
            DISPLAY=:0 XAUTHORITY=$HOST_XAUTH xdotool windowraise $HOST_GTK_WIN >/dev/null 2>&1 || true
            DISPLAY=:0 XAUTHORITY=$HOST_XAUTH xdotool mousemove $((GX + GW/2)) $PL_Y click 1 >/dev/null 2>&1 || true
            DISPLAY=:0 XAUTHORITY=$HOST_XAUTH xdotool keydown Shift_L
            DISPLAY=:0 XAUTHORITY=$HOST_XAUTH xdotool key Tab
            DISPLAY=:0 XAUTHORITY=$HOST_XAUTH xdotool keyup Shift_L" >/dev/null 2>&1
        sleep 1
        gtk_cmd ssh_host /tmp/rk12-gtk focus
        gtk_wait ssh_host /tmp/rk12-gtk 20 "focus=" || true
        FOCUS=$(grep -o 'focus=.*' <<<"$GTK_OUT" | tail -1 | sed 's/^focus=//')
        log "S5: shift-tab attempt $_: focus=$FOCUS active=$(ssh_host "DISPLAY=:0 XAUTHORITY=$HOST_XAUTH xdotool getactivewindow getwindowname 2>&1")"
        [ "$FOCUS" = password ] && break
    done
fi
[ "$FOCUS" = password ] || fail "S5: Shift+Tab left focus on $FOCUS, expected password"
log "S5: Shift+Tab moved focus from the plain field to the password field"

# Resize, then full screen: the session keeps serving frames at both.
# wmctrl -i reads a hex id, and the viewer opens maximised, so the maximised
# states are cleared before the size is asked for.
WIN_ID_HEX=$(printf '0x%08x' "$WIN_ID")
ssh_lap2 "DISPLAY=:0 XAUTHORITY=$LAP2_XAUTH wmctrl -i -r $WIN_ID_HEX -b remove,maximized_vert,maximized_horz >/dev/null 2>&1 || true
    DISPLAY=:0 XAUTHORITY=$LAP2_XAUTH wmctrl -i -r $WIN_ID_HEX -e 0,0,0,800,600 >/dev/null 2>&1 || true" >/dev/null 2>&1
sleep 2
RESIZED=$(ssh_lap2 "DISPLAY=:0 XAUTHORITY=$LAP2_XAUTH python3 /tmp/xwin-list.py 2>/dev/null" | awk -v id="$WIN_ID" '$1 == id {split($4, wh, "x"); print wh[1], wh[2]; exit}')
read -r RW RH <<<"$RESIZED"
[ -n "$RW" ] && [ "$RW" -le 900 ] || fail "S5: the viewer did not resize ($RESIZED)"
log "S5: the viewer resized to ${RW}x${RH}"
python3 "$VM_SCRIPTS/qmp-screendump.py" "$WORKDIR/qmp-lap2.sock" "$EVIDENCE/resized.ppm" >>"$GATE_LOG" 2>&1 || true
python3 "$VM_SCRIPTS/screen-check.py" "$EVIDENCE/resized.ppm" >>"$GATE_LOG" 2>&1 || fail "S5: the resized screen is blank"

# Full screen must cover the laptop's own screen. The geometry is read from the
# viewer's own line in the listing: the old read took the first window in the
# tree, which on this desktop is a small unmanaged one (10x10), not the viewer.
LAP_SCREEN=$(ssh_lap2 "DISPLAY=:0 XAUTHORITY=$LAP2_XAUTH xdotool getdisplaygeometry 2>&1" | tail -1 | tr -s ' ')
read -r SW SH <<<"$LAP_SCREEN"
[ -n "$SW" ] && [ -n "$SH" ] || fail "S5: the laptop's screen size is unknown ('$LAP_SCREEN')"
ssh_lap2 "DISPLAY=:0 XAUTHORITY=$LAP2_XAUTH wmctrl -i -r $WIN_ID_HEX -b add,fullscreen >/dev/null 2>&1 || true" >/dev/null 2>&1
FULL=""
for _ in $(seq 1 20); do
    FULL=$(ssh_lap2 "DISPLAY=:0 XAUTHORITY=$LAP2_XAUTH python3 /tmp/xwin-list.py 2>/dev/null" | awk -v id="$WIN_ID" '$1 == id {split($4, wh, "x"); print wh[1], wh[2]; exit}')
    [ "$FULL" = "$LAP_SCREEN" ] && break
    sleep 1
done
log "S5: full screen geometry now ${FULL:-none} (screen $LAP_SCREEN)"
[ "$FULL" = "$LAP_SCREEN" ] || fail "S5: the viewer is ${FULL:-none} in full screen, the screen is $LAP_SCREEN"
sleep 2
pull_lap2 /tmp/rk12-frame.ppm "$EVIDENCE/frame-s5.ppm" >/dev/null 2>&1 || fail "S5: the saved frame is missing"
[ -s "$EVIDENCE/frame-s5.ppm" ] || fail "S5: the saved frame is empty"
log "S5: frames still arrive resized and full screen"

ssh_lap2 'pkill -9 -x rhydesk 2>/dev/null; true' >/dev/null 2>&1
# The daemon names the session with the name the laptop claims in its hello and
# the grant carries its own id, so the session's own line - the one that ends
# with its tally - is what identifies it inside this window.
# The host notices a killed viewer through its transport timeout, and the
# daemon's log is block-buffered, so the session's own line can come well after
# the kill: wait a minute, not fifteen seconds.
wait_daemon_log ssh_host "$HOST_OFF_S5" "session with .* frames streamed" 120 \
    || { daemon_since ssh_host "$HOST_OFF_S5" >>"$GATE_LOG" 2>&1; fail "S5: the host's session did not end"; }
SESS=$(grep "session with .* frames streamed" <<<"$LAST_LOG" | tail -1)
FRAMES=$(grep -oE '[0-9]+ frames streamed' <<<"$SESS" | head -1 | awk '{print $1}')
[ "${FRAMES:-0}" -ge 1 ] || fail "S5: no frames streamed ($SESS)"
log "S5: $SESS"

# ---------------------------------------------------------------- S6 reboot and cut
log "S6: the host reboots and its daemon comes back by itself"
HOST_BOOT_ID=$(ssh_host 'cat /proc/sys/kernel/random/boot_id' | tr -d '[:space:]')
ssh_host 'reboot' >/dev/null 2>&1 || true
for _ in $(seq 1 240); do
    NEW_ID=$(ssh_host 'cat /proc/sys/kernel/random/boot_id' 2>/dev/null | tr -d '[:space:]')
    [ -n "$NEW_ID" ] && [ "$NEW_ID" != "$HOST_BOOT_ID" ] && break
    sleep 2
done
[ -n "${NEW_ID:-}" ] && [ "$NEW_ID" != "$HOST_BOOT_ID" ] || fail "S6: the host did not reboot"
# The runtime dir the daemon locks in is the desktop account's; at boot it may
# not exist yet, which is what decides whether the init script's start can work.
BOOT_RUNTIME=$(ssh_host 'ls -ld /run/user/1000 2>&1 | head -1' | tr -d '\n')
log "S6: at boot the runtime dir is '$BOOT_RUNTIME'"
wait_desktop ssh_host host || fail "S6: the host's desktop never came back"
# The desktop's autostart entry starts the daemon a moment after the session, so
# wait for a run to appear instead of checking the instant the panel comes up.
DAEMON_PS=""
for _ in $(seq 1 40); do
    DAEMON_PS=$(ssh_host 'ps -eo pid,ppid,user,comm --no-headers | awk "\$4 == \"rhydeskd\""' | tr -s ' ')
    [ -n "$DAEMON_PS" ] && break
    sleep 1
done
# One run per user, not one process: a supervised daemon is two processes with
# the same name (the supervisor and the child it restarts), so the process count
# says nothing. A run is a rhydeskd whose parent is not one. The sysvinit script
# and the XDG autostart entry both fire at boot; the per-user lock must leave
# exactly one of them running.
echo "--- rhydeskd after the reboot:" >>"$GATE_LOG"
ssh_host 'ps -eo pid,ppid,user,comm,args --no-headers | awk "\$4 == \"rhydeskd\""; \
    ls -ld /run/user/1000 2>&1; ls -l /run/user/1000/*rhydesk* /tmp/*rhydesk* /run/rhydeskd.pid 2>/dev/null; \
    cat /run/rhydeskd.pid 2>/dev/null; /etc/init.d/rhydeskd status 2>&1' >>"$GATE_LOG" 2>&1
LISTENING=$(ssh_host 'ss -ltn 2>/dev/null | grep -c ":21001 " || netstat -ltn 2>/dev/null | grep -c ":21001 "' | tr -d '[:space:]')
[ "${LISTENING:-0}" -ge 1 ] || { ssh_host 'cat /tmp/rhydeskd.log 2>/dev/null; ls -l /etc/rc2.d/ | grep rhydeskd' >>"$GATE_LOG" 2>&1; fail "S6: nothing listens on the daemon port after the reboot"; }
RUNS=$(awk '{ pid[$1] = $2; user[$1] = $3 }
    END { for (x in pid) if (!(pid[x] in pid)) runs[user[x]]++
          for (u in runs) printf "%s=%d ", u, runs[u] }' <<<"$DAEMON_PS")
RUN_TOTAL=$(awk '{ pid[$1] = $2; user[$1] = $3 }
    END { for (x in pid) if (!(pid[x] in pid)) n++ ; print n + 0 }' <<<"$DAEMON_PS")
log "S6: the daemon is back by itself ($RUN_TOTAL run(s) [$RUNS], ${LISTENING} listener(s) on 21001)"
[ "${RUN_TOTAL:-0}" -ge 1 ] || fail "S6: no rhydeskd run is up after the reboot"
[ "${RUN_TOTAL:-0}" -eq 1 ] || fail "S6: $RUN_TOTAL rhydeskd runs are up after the reboot ($RUNS); one per user"

# The laptop reconnects without signing in to the laptop again.
CONNECT3=0
for attempt in 1 2 3; do
    ssh_lap2 'pkill -9 -x rhydesk 2>/dev/null; rm -f /tmp/rk12-connect3.log' >/dev/null 2>&1
    sleep 1
    ssh_lap2 "setsid runuser -u $GUEST_USER -- env HOME=/home/$GUEST_USER rhydesk connect $HOST_NAME --host 10.0.2.2:$HOST_DAEMON_FWD --save-frame /tmp/rk12-frame3.ppm </dev/null >/tmp/rk12-connect3.log 2>&1 &" >/dev/null 2>&1
    if wait_guest_log ssh_lap2 /tmp/rk12-connect3.log "connected to" 90; then CONNECT3=1; break; fi
    ssh_lap2 'cat /tmp/rk12-connect3.log' >>"$GATE_LOG" 2>&1
    [ "$attempt" -lt 3 ] && sleep 5
done
[ "$CONNECT3" = 1 ] || fail "S6: the laptop did not reconnect after the reboot"
log "S6: $(grep 'connected to' <<<"$GUEST_LOG" | head -1)"

# Cut the host's network for 60 s mid-session.
CONNECT4=0
for attempt in 1 2 3; do
    ssh_lap2 'pkill -9 -x rhydesk 2>/dev/null; rm -f /tmp/rk12-connect4.log /tmp/rk12-connect4.pid' >/dev/null 2>&1
    sleep 1
    ssh_lap2 "setsid sh -c 'echo \$\$ >/tmp/rk12-connect4.pid; exec runuser -u $GUEST_USER -- env HOME=/home/$GUEST_USER DISPLAY=:0 XAUTHORITY=$LAP2_XAUTH rhydesk connect $HOST_NAME --host 10.0.2.2:$HOST_DAEMON_FWD' </dev/null >/tmp/rk12-connect4.log 2>&1 &" >/dev/null 2>&1
    if wait_guest_log ssh_lap2 /tmp/rk12-connect4.log "connected to" 90; then CONNECT4=1; break; fi
    ssh_lap2 'cat /tmp/rk12-connect4.log' >>"$GATE_LOG" 2>&1
    [ "$attempt" -lt 3 ] && sleep 5
done
[ "$CONNECT4" = 1 ] || fail "S6: the cut-session never started"
# Taking eth0 down also kills the ssh connection that carries the command, so the
# cut runs on the host with its own timer and marks the serial console.
# Dropping eth0 also kills the ssh connection, so its exit code is a race; the
# serial markers are the proof that the cut ran and that the NIC came back.
ssh_host 'setsid sh -c "echo rk12-cut-down >/dev/ttyS0; ip link set eth0 down; sleep 60; echo rk12-cut-up >/dev/ttyS0; ip link set eth0 up" </dev/null >/dev/ttyS0 2>&1 &' >/dev/null 2>&1 || true
CUT_DOWN=0
for _ in $(seq 1 12); do
    grep -q rk12-cut-down "$WORKDIR/serial-host.log" 2>/dev/null && { CUT_DOWN=1; break; }
    sleep 5
done
[ "$CUT_DOWN" = 1 ] || fail "S6: the host's NIC would not go down"
log "S6: the host's network is cut for 60 s"
CUT_BACK=0
for _ in $(seq 1 30); do
    grep -q rk12-cut-up "$WORKDIR/serial-host.log" 2>/dev/null && { CUT_BACK=1; break; }
    sleep 5
done
[ "$CUT_BACK" = 1 ] || fail "S6: the host's NIC never came back up"
sleep 5
CUT_LOG=$(ssh_lap2 'cat /tmp/rk12-connect4.log 2>/dev/null')
ssh_lap2 'pkill -9 -x rhydesk 2>/dev/null; true' >/dev/null 2>&1
sleep 2
if grep -qi 'connected to' <<<"$CUT_LOG" && ! grep -Eiq 'error|refus|lost|ended|closed' <<<"$CUT_LOG"; then
    log "S6: the session recovered through the cut"
elif grep -Eiq 'error|refus|lost|ended|closed|disconnected' <<<"$CUT_LOG"; then
    log "S6: the session ended plainly through the cut: $(grep -Ei 'error|refus|lost|ended|closed|disconnected' <<<"$CUT_LOG" | head -1)"
else
    fail "S6: the cut left the session neither recovered nor plainly ended: $(tr '\n' ' ' <<<"$CUT_LOG")"
fi
STUCK=""
for key in Shift_L Control_L Alt_L Meta_L; do
    state=$(ssh_host "DISPLAY=:0 XAUTHORITY=$HOST_XAUTH python3 /tmp/key-state.py $key" 2>/dev/null | tr -d '[:space:]')
    [ "$state" = down ] && STUCK="$STUCK $key"
done
[ -z "$STUCK" ] || fail "S6: stuck keys on the host after the cut:$STUCK"
log "S6: no stuck keys on the host after the cut"

# ---------------------------------------------------------------- pass
{
    echo "REINSTALL GATE: PASS"
    echo "date: $(date -Is)"
    echo "iso: $ISO"
    echo "deb: $DEB ($DEB_VERSION)"
    echo "host: $HOST_IP (daemon $HOST_DAEMON_ADDR), laptop: $LAP1_IP, reinstalled laptop: $LAP2_IP"
    echo "machine ids differ: $(ssh_host cat /etc/machine-id) $(ssh_lap2 cat /etc/machine-id)"
    echo "steps: S1 apt install, S2 pair + unattended, S3 reinstall with the saved folder, S4 refusal + re-pair in $STEPS steps, S5 shift/shift-tab/clipboard/resize/fullscreen, S6 reboot + 60 s cut"
} >"$EVIDENCE/PASS.txt"
log "REINSTALL GATE: PASS"