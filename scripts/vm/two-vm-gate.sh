#!/bin/bash
# two-vm-gate.sh (task rd23): prove rhYdesk works between two real Spaced
# 12.26.1 VMs that control each other, with no server and no internet.
#
# Two QEMU VMs boot the live ISO. They are joined only by a point-to-point LAN
# (a QEMU socket netdev pair) and each keeps its WAN NAT NIC for SSH, but the
# gate deletes the WAN default route so neither VM can phone home. In order:
#   round 1  B shares a protected invitation (QR + 12 words), A pairs and
#            controls B (mouse + typing + frame);
#   round 2  A shares by QR,  B pairs, B controls A (mouse + typing + frame);
#   S3       A views B with the terminal viewer: frames flow, input refused;
#   S7       a manual route carries a session when discovery is blocked and
#            the remembered routes are gone (task rd17);
#   S4       a live session ends when its grant is revoked, and the revoked
#            device is refused on the next connect;
#   S5       a viewer killed mid-keypress leaves no stuck modifier on the host;
#   S6       a revoke that lands during the consent prompt is refused.
# Evidence lands in build/two-vm-gate/<date>/, docs/GATE.md is written on PASS,
# and a PASS file is written only when every check holds. The golden images
# live in /media/rhy/data/vm-golden/ (one per Spaced ISO version): the system
# is installed once and every run boots an overlay of it. The run disks live
# under /media/rhy/data/vm-golden/runs/rd23-gate and a cleanup trap removes
# them, unless KEEP_WORKDIR=1 leaves the VMs and disks in place.
#
# Deviations from the task wording, recorded in docs/GATE.md:
#   - the host has no tcpdump, so the packet capture runs in the guest
#     (AF_PACKET, scripts/vm/guest-pcap.py) and pcap-check.py enforces rules;
#   - the stuck-key proof reads the server key state (XQueryKeymap,
#     scripts/vm/key-state.py) instead of trusting xdotool;
#   - the viewer window is found by diffing scripts/vm/xwin-list.py listings
#     and cropped with scripts/vm/crop-ppm.py; key names are X keysym names
#     (Shift_L), not xdotool aliases.
#
# Usage: bash scripts/vm/two-vm-gate.sh
set -u

REPO_ROOT=$(cd "$(dirname "$0")/../.." && pwd)
VM_SCRIPTS="$REPO_ROOT/scripts/vm"
EVIDENCE="$REPO_ROOT/build/two-vm-gate/$(date +%F)"
WORKDIR="${RHYDESK_VM_WORKDIR:-/media/rhy/data/vm-golden/runs/rd23-gate}"
CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-/media/rhy/data/rhydesk-target}"
GOLDEN="$REPO_ROOT/scripts/vm/golden.sh"

A_IP=192.168.77.10
B_IP=192.168.77.11
A_SSH_PORT=2260
B_SSH_PORT=2261
LAN_LISTEN_PORT=24444
A_NAME=rd23-a
B_NAME=rd23-b
DESKD_PORT=21001
SHARE_PORT=21000
VM_RAM_MB=2048
VM_CPUS=2
DISK_SIZE=8G
SSIM_MIN=0.9
MOUSE_TOLERANCE=4

A_QEMU_PID=""
B_QEMU_PID=""
WIN_ID=""
WIN_X=""
WIN_Y=""
WIN_W=""
WIN_H=""
LAST_LOG=""
GUEST_LOG=""

mkdir -p "$EVIDENCE" || { echo "cannot create $EVIDENCE" >&2; exit 1; }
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
    for pid in "$A_QEMU_PID" "$B_QEMU_PID"; do
        [ -n "$pid" ] && kill "$pid" 2>/dev/null
    done
    sleep 1
    for pid in "$A_QEMU_PID" "$B_QEMU_PID"; do
        [ -n "$pid" ] && kill -9 "$pid" 2>/dev/null
    done
    rm -rf "$WORKDIR"
}
trap cleanup EXIT

# ---------------------------------------------------------------- helpers
SSH_OPTS="-o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o ConnectTimeout=10"
ssh_a() { sshpass -p spaced ssh -p "$A_SSH_PORT" $SSH_OPTS root@127.0.0.1 "$1"; }
ssh_b() { sshpass -p spaced ssh -p "$B_SSH_PORT" $SSH_OPTS root@127.0.0.1 "$1"; }
push_to_a() { sshpass -p spaced scp -P "$A_SSH_PORT" $SSH_OPTS "$@"; }
push_to_b() { sshpass -p spaced scp -P "$B_SSH_PORT" $SSH_OPTS "$@"; }
pull_from_a() { sshpass -p spaced scp -P "$A_SSH_PORT" $SSH_OPTS "root@127.0.0.1:$1" "$2"; }
pull_from_b() { sshpass -p spaced scp -P "$B_SSH_PORT" $SSH_OPTS "root@127.0.0.1:$1" "$2"; }

XENV='export DISPLAY=:0 XAUTHORITY=/home/user/.Xauthority'

# Print "W H" from a PPM header, skipping comment lines.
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

# The daemon logs to /tmp/rhydeskd.log on each guest. Offset-based reading
# keeps a check from matching a line an earlier step already wrote.
daemon_offset() {
    "$1" 'wc -c < /tmp/rhydeskd.log 2>/dev/null || echo 0' | tr -d '[:space:]'
}
daemon_since() {
    "$1" "tail -c +$(( $2 + 1 )) /tmp/rhydeskd.log 2>/dev/null"
}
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

# Answer the next consent prompt on a guest's daemon. The prompt blocks on the
# consent FIFO, so a written line waits in the FIFO buffer until the daemon
# reads it; the timeout keeps a dead daemon from hanging the gate.
answer_consent() {  # sshfn word
    "$1" "timeout 10 sh -c 'echo $2 > /tmp/rd23-consent-in'" >>"$GATE_LOG" 2>&1
}

# Drop the standing flag from a guest's grant on the host so the next connect
# raises the consent prompt instead of being served unattended (issue #39 makes
# QR pairing a standing grant). The grant itself stands: scope and expiry are
# untouched, only the no-prompt flag goes.
unset_standing() {  # sshfn guestname
    "$1" "python3 -c 'import json; p=\"/root/.local/share/rhydesk/access.json\"; d=json.load(open(p)); hit=[g for g in d[\"grants\"] if g.get(\"subject_name\")==\"$2\" and g.get(\"standing\")]; assert len(hit)==1, \"no standing grant for $2\"; hit[0][\"standing\"]=False; json.dump(d, open(p,\"w\")); print(\"stood down\", len(hit))'" >>"$GATE_LOG" 2>&1
}

# Print "winid x y w h" for the viewer window. The handle is the title the viewer
# stores with XStoreName ("rhYdesk"), taken once its first frame has resized it to
# the remote screen (>= 640x480; the viewer starts 1x1). Only after the first five
# seconds with no titled window does the fallback take the biggest untitled window
# of at least 640x480: the desktop, the panel and the terminal all carry titles, so
# what is left is the viewer - it simply has not been resized yet in the first
# seconds after the connect. The ssh call needs $XENV: a non-interactive ssh shell
# has no DISPLAY, so without it the listing is empty and no window is found.
find_viewer() {  # sshfn allow_fallback
    "$1" "$XENV; python3 /tmp/xwin-list.py 2>/dev/null" | awk -F '\t' -v fallback="$2" '
        {
            split($4, wh, "x")
            if (wh[1] >= 640 && wh[2] >= 480) {
                if ($6 == "rhYdesk") { print $1, $2, $3, wh[1], wh[2]; exit }
                if (fallback && $6 == "" && wh[1] * wh[2] > area) {
                    area = wh[1] * wh[2]
                    pick = $1 " " $2 " " $3 " " wh[1] " " wh[2]
                }
            }
        }
        END { if (!area) exit 1; print pick }'
}
wait_viewer() {  # sshfn; sets WIN_ID WIN_X WIN_Y WIN_W WIN_H
    local out i
    for i in $(seq 1 40); do
        # The first five seconds wait for the viewer's own titled window; only
        # then does the untitled fallback count.
        out=$(find_viewer "$1" "$([ "$i" -ge 11 ] && echo yes || echo no)")
        [ -n "$out" ] && { read -r WIN_ID WIN_X WIN_Y WIN_W WIN_H <<<"$out"; return 0; }
        sleep 0.5
    done
    log "wait_viewer: no viewer window; window listing now:"
    "$1" "$XENV; python3 /tmp/xwin-list.py" 2>/dev/null | tee -a "$GATE_LOG"
    return 1
}

# A VM boots with its display blank, so a black screen would make every frame
# proof pass for the wrong reason: wake it and prove it drew a real desktop.
wake_screen() {  # sshfn qmp name
    "$1" "$XENV
        xset s reset >/dev/null 2>&1 || true
        xset dpms force on >/dev/null 2>&1 || true
        xdotool mousemove 5 5 >/dev/null 2>&1 || true
        xdotool key --clearmodifiers shift >/dev/null 2>&1 || true" >/dev/null 2>&1 || true
    sleep 1
    python3 "$VM_SCRIPTS/qmp-screendump.py" "$2" "$EVIDENCE/screen-$3.ppm" \
        >>"$GATE_LOG" 2>&1 || fail "VM $3: screendump failed"
    local report
    if ! report=$(python3 "$VM_SCRIPTS/screen-check.py" "$EVIDENCE/screen-$3.ppm" 2>&1); then
        fail "VM $3: the screen is blank ($report)"
    fi
    log "VM $3 screen awake: $report"
}

# The pointer must land where the controller asked, within a few pixels (the
# host moves its real cursor through XTEST, so rounding differs slightly).
# mouse_matches answers the question without stopping the run, so a caller can
# move the pointer again and ask once more.
mouse_matches() {  # logfile want_x want_y
    local pos got got_y dx dy
    pos=$(awk '
        { for (i = 1; i <= NF; i++) {
            if ($i ~ /^x:/) { sub(/^x:/, "", $i); x = $i }
            if ($i ~ /^y:/) { sub(/^y:/, "", $i); y = $i }
        } }
        END { print x, y }' "$1" 2>/dev/null)
    read -r got got_y <<<"$pos"
    case "$got:$got_y" in
        [0-9]*:[0-9]*) ;;
        *) return 1 ;;
    esac
    dx=$(( got - $2 )); [ "$dx" -lt 0 ] && dx=$(( -dx ))
    dy=$(( got_y - $3 )); [ "$dy" -lt 0 ] && dy=$(( -dy ))
    [ "$dx" -le "$MOUSE_TOLERANCE" ] && [ "$dy" -le "$MOUSE_TOLERANCE" ]
}

check_mouse() {  # logfile want_x want_y
    local got got_y
    got=$(awk '
        { for (i = 1; i <= NF; i++) {
            if ($i ~ /^x:/) { sub(/^x:/, "", $i); x = $i }
            if ($i ~ /^y:/) { sub(/^y:/, "", $i); y = $i }
        } }
        END { print x, y }' "$1" 2>/dev/null)
    read -r got got_y <<<"$got"
    mouse_matches "$1" "$2" "$3" \
        || fail "pointer not at ($2,$3) within ${MOUSE_TOLERANCE}px: $(tr '\n' ' ' <"$1")"
    log "pointer at ($got) matches the requested move ($2,$3)"
}

# ---------------------------------------------------------------- preflight
log "rd23 two-VM gate starting"
for tool in qemu-system-x86_64 qemu-img sshpass ssh python3; do
    command -v "$tool" >/dev/null 2>&1 || fail "missing host tool: $tool"
done
python3 -c "import numpy" 2>/dev/null || fail "host python3 lacks numpy (needed for ssim)"

# Resolve the live ISO: an explicit override, then the task path, then the
# published 12.26.1 cache. The task path may be absent on this machine.
ISO=""
for candidate in \
    "${RHYDESK_VM_ISO:-}" \
    "/media/rhy/data/spaced-r12-wt/build/iso/spaced-linux-12.26.1-amd64.iso" \
    "/media/rhy/data/spaced-454-wt/build/cache/published-isos/v12.26.1/spaced-linux-12.26.1-amd64.iso"; do
    if [ -n "$candidate" ] && [ -f "$candidate" ]; then
        ISO="$candidate"
        break
    fi
done
[ -n "$ISO" ] || fail "no Spaced 12.26.1 amd64 ISO found (set RHYDESK_VM_ISO)"
log "ISO: $ISO"

# Build the release binaries into the shared target dir (no-op when current).
mkdir -p "$CARGO_TARGET_DIR/release"
RHYDESK_BIN="$CARGO_TARGET_DIR/release/rhydesk"
RHYDESKD_BIN="$CARGO_TARGET_DIR/release/rhydeskd"
# The embedded mesh client (rk3m): the binaries link libtailscale.so. The gate
# installs them bare into /usr/local/bin, so they carry the same $ORIGIN rpath
# package-linux.sh gives the payload and find the .so at $ORIGIN/../lib/rhydesk/lib
# beside them on the guest (the build machine's absolute rpath would not resolve
# there). guest-setup.sh lays libtailscale.so out at that path.
TSNET_SO="$REPO_ROOT/build/tsnet/x86_64-linux/libtailscale.so"
rpath='-C link-arg=-Wl,-rpath,$ORIGIN -C link-arg=-Wl,-rpath,$ORIGIN/lib -C link-arg=-Wl,-rpath,$ORIGIN/../lib/rhydesk/lib'
log "building rhydesk and rhydeskd (release)"
if ! (cd "$REPO_ROOT" && CARGO_TARGET_DIR="$CARGO_TARGET_DIR" RUSTFLAGS="$rpath" cargo build --release --bin rhydesk --bin rhydeskd) \
        >>"$EVIDENCE/build.log" 2>&1; then
    tail -5 "$EVIDENCE/build.log"
    fail "cargo build failed (see $EVIDENCE/build.log)"
fi
[ -x "$RHYDESK_BIN" ] && [ -x "$RHYDESKD_BIN" ] || fail "release binaries missing after build"
[ -f "$TSNET_SO" ] || fail "$TSNET_SO missing; run scripts/build-tsnet.sh --only x86_64-linux first"
log "binaries: $RHYDESK_BIN, $RHYDESKD_BIN"

# ---------------------------------------------------------------- golden image
# One image per ISO version (task xd4d): the live system is installed to disk
# once and every run boots an overlay of it. Without an image, VM A boots live,
# the golden is built from it, and both VMs then boot overlays.
ISO_BASE=$(basename "$ISO")
GOLDEN_NAME="spaced-$(printf '%s' "$ISO_BASE" | sed -E 's/^spaced-linux-([0-9.]+)-amd64\.iso$/\1/')"
GOLDEN_DISK=$(bash "$GOLDEN" get "$GOLDEN_NAME" 2>/dev/null || true)
DISK_A="$WORKDIR/disk-a.qcow2"
DISK_B="$WORKDIR/disk-b.qcow2"

wait_vm_up() {  # qmp probe name
    local _
    for _ in $(seq 1 90); do
        [ -S "$1" ] && break
        sleep 1
    done
    [ -S "$1" ] || { log "VM $3: QMP socket never appeared"; return 1; }
    python3 "$VM_SCRIPTS/qmp-screendump.py" "$1" "$2" >>"$GATE_LOG" 2>&1 || {
        log "VM $3: QMP not responsive"; return 1; }
    return 0
}

wait_ssh() {  # port name
    local _
    for _ in $(seq 1 180); do
        if sshpass -p spaced ssh -p "$1" $SSH_OPTS root@127.0.0.1 true >/dev/null 2>&1; then
            return 0
        fi
        sleep 1
    done
    log "VM $2: SSH never came up"
    return 1
}

launch_a() {  # $1: boot order
    rm -f "$WORKDIR/qmp-a.sock"
    qemu-system-x86_64 -enable-kvm -cpu host -m "$VM_RAM_MB" -smp "$VM_CPUS" \
        -vga std -display none -boot "order=$1" -cdrom "$ISO" \
        -drive file="$DISK_A",if=virtio \
        -netdev user,id=wan,hostfwd=tcp:127.0.0.1:$A_SSH_PORT-:22 \
        -device virtio-net-pci,netdev=wan \
        -netdev socket,id=lan,listen=127.0.0.1:$LAN_LISTEN_PORT \
        -device virtio-net-pci,netdev=lan,mac=52:54:00:23:00:0a \
        -qmp unix:$WORKDIR/qmp-a.sock,server,nowait \
        -serial file:$WORKDIR/serial-a.log \
        >>"$WORKDIR/qemu-a.log" 2>&1 &
    A_QEMU_PID=$!
    log "VM A launched (pid $A_QEMU_PID, SSH :$A_SSH_PORT, boot order $1)"
}

launch_b() {  # $1: boot order
    rm -f "$WORKDIR/qmp-b.sock"
    qemu-system-x86_64 -enable-kvm -cpu host -m "$VM_RAM_MB" -smp "$VM_CPUS" \
        -vga std -display none -boot "order=$1" -cdrom "$ISO" \
        -drive file="$DISK_B",if=virtio \
        -netdev user,id=wan,hostfwd=tcp:127.0.0.1:$B_SSH_PORT-:22 \
        -device virtio-net-pci,netdev=wan \
        -netdev socket,id=lan,connect=127.0.0.1:$LAN_LISTEN_PORT \
        -device virtio-net-pci,netdev=lan,mac=52:54:00:23:00:0b \
        -qmp unix:$WORKDIR/qmp-b.sock,server,nowait \
        -serial file:$WORKDIR/serial-b.log \
        >>"$WORKDIR/qemu-b.log" 2>&1 &
    B_QEMU_PID=$!
    log "VM B launched (pid $B_QEMU_PID, SSH :$B_SSH_PORT, boot order $1)"
}

mkdir -p "$WORKDIR" || fail "cannot create $WORKDIR"
if [ -n "$GOLDEN_DISK" ]; then
    log "golden image $GOLDEN_NAME found; both VMs boot overlays of it"
    bash "$GOLDEN" overlay "$GOLDEN_NAME" "$DISK_A" >/dev/null || fail "overlay A failed"
    bash "$GOLDEN" overlay "$GOLDEN_NAME" "$DISK_B" >/dev/null || fail "overlay B failed"
    BOOT_ORDER=c
else
    log "no golden image for $ISO_BASE: VM A boots live and the golden is built from it"
    qemu-img create -f qcow2 "$DISK_A" "$DISK_SIZE" >>"$GATE_LOG" 2>&1 || fail "disk-a create failed"
    qemu-img create -f qcow2 "$DISK_B" "$DISK_SIZE" >>"$GATE_LOG" 2>&1 || fail "disk-b create failed"
    BOOT_ORDER=d
fi

# A is the first VM; start it and confirm its QMP is up so B's socket netdev
# connects to a live listener on the first try.
launch_a "$BOOT_ORDER"
wait_vm_up "$WORKDIR/qmp-a.sock" "$WORKDIR/probe-a.ppm" "A" || fail "VM A did not come up"
log "VM A QMP up"
wait_ssh "$A_SSH_PORT" "A" || fail "VM A SSH timeout"
log "VM A SSH up"

if [ -z "$GOLDEN_DISK" ]; then
    # Build the golden from A's live system: install the live root onto A's
    # disk, stop A cleanly, save. Both VMs then boot overlays like every
    # later run.
    log "building the golden image $GOLDEN_NAME from VM A's live system"
    push_to_a "$VM_SCRIPTS/spaced-golden-install.sh" root@127.0.0.1:/tmp/ >>"$GATE_LOG" 2>&1 \
        || fail "copying the golden installer failed"
    ssh_a 'bash /tmp/spaced-golden-install.sh /dev/vda' >"$EVIDENCE/golden-build.log" 2>&1 \
        || { tail -8 "$EVIDENCE/golden-build.log"; fail "golden build failed"; }
    kill "$A_QEMU_PID" 2>/dev/null || true
    sleep 2
    GOLDEN_ISO="$ISO" GOLDEN_STAGE=installed \
        GOLDEN_QEMU_OPTS="ram=${VM_RAM_MB} smp=${VM_CPUS} disk=${DISK_SIZE}" \
        bash "$GOLDEN" save "$GOLDEN_NAME" "$DISK_A" || fail "saving the golden failed"
    rm -f "$DISK_A"
    bash "$GOLDEN" overlay "$GOLDEN_NAME" "$DISK_A" >/dev/null || fail "overlay A failed"
    bash "$GOLDEN" overlay "$GOLDEN_NAME" "$DISK_B" >/dev/null || fail "overlay B failed"
    launch_a c
    wait_vm_up "$WORKDIR/qmp-a.sock" "$WORKDIR/probe-a2.ppm" "A" || fail "VM A did not come up on the golden overlay"
    wait_ssh "$A_SSH_PORT" "A" || fail "VM A SSH timeout on the golden overlay"
    log "VM A up on the golden overlay"
fi

launch_b c
wait_vm_up "$WORKDIR/qmp-b.sock" "$WORKDIR/probe-b.ppm" "B" || fail "VM B did not come up"
log "VM B QMP up"
wait_ssh "$B_SSH_PORT" "B" || fail "VM B SSH timeout"
log "VM B SSH up"

wait_desktop() {  # sshfn name
    local _
    for _ in $(seq 1 180); do
        if "$1" 'pgrep -x mate-panel >/dev/null 2>&1'; then
            return 0
        fi
        sleep 1
    done
    log "VM $2: MATE desktop never came up"
    return 1
}
wait_desktop ssh_a "A" || fail "VM A desktop timeout"
wait_desktop ssh_b "B" || fail "VM B desktop timeout"
log "both desktops up"

# ---------------------------------------------------------------- guest setup
copy_and_setup() {  # sshfn pushfn ip wirename logname
    "$2" "$RHYDESK_BIN" "$RHYDESKD_BIN" "$TSNET_SO" "$VM_SCRIPTS/guest-setup.sh" "$VM_SCRIPTS/guest-pcap.py" \
        "$VM_SCRIPTS/key-state.py" "$VM_SCRIPTS/xwin-list.py" \
        root@127.0.0.1:/tmp/ >>"$GATE_LOG" 2>&1 || fail "VM $4: copying files failed"
    if ! "$1" "bash /tmp/guest-setup.sh $3 $4" >"$EVIDENCE/$5" 2>&1; then
        tail -8 "$EVIDENCE/$5"
        fail "VM $4: guest setup failed (see $5)"
    fi
    log "VM $4 guest setup ok"
}
copy_and_setup ssh_a push_to_a "$A_IP" "$A_NAME" "setup-a.log"
copy_and_setup ssh_b push_to_b "$B_IP" "$B_NAME" "setup-b.log"
wake_screen ssh_a "$WORKDIR/qmp-a.sock" A
wake_screen ssh_b "$WORKDIR/qmp-b.sock" B
read -r A_W A_H <<<"$(ppm_size "$EVIDENCE/screen-A.ppm")" || fail "cannot read A's screen size"
read -r B_W B_H <<<"$(ppm_size "$EVIDENCE/screen-B.ppm")" || fail "cannot read B's screen size"
log "screens: A ${A_W}x${A_H}, B ${B_W}x${B_H}"
pull_from_a /tmp/rhydeskd.log "$EVIDENCE/daemon-a.log" >/dev/null 2>&1 || true
pull_from_b /tmp/rhydeskd.log "$EVIDENCE/daemon-b.log" >/dev/null 2>&1 || true

# ---------------------------------------------------------------- isolation
# Neither VM may have a default route or reach the internet.
for pair in "A ssh_a" "B ssh_b"; do
    set -- $pair
    name="$1"; sshfn="$2"
    "$sshfn" 'ip -4 route show default' >"$EVIDENCE/isolation-$name.log" 2>&1
    if "$sshfn" 'ip -4 route show default 2>/dev/null | grep -q .'; then
        fail "VM $name still has a default route"
    fi
    if "$sshfn" 'ping -c1 -W2 8.8.8.8 >/dev/null 2>&1'; then
        fail "VM $name can still reach the internet"
    fi
    log "VM $name isolated (no default route, internet unreachable)"
done

# The two VMs must reach each other on the LAN.
ssh_a "ping -c2 -W2 $B_IP" >"$EVIDENCE/lan-a-to-b.log" 2>&1 || fail "VM A cannot reach VM B on the LAN"
ssh_b "ping -c2 -W2 $A_IP" >"$EVIDENCE/lan-b-to-a.log" 2>&1 || fail "VM B cannot reach VM A on the LAN"
log "LAN link A<->B working"

# ---------------------------------------------------------------- pcap capture
# Capture B's LAN interface for the whole run; the checker enforces the rules.
LAN_IF_B=$(ssh_b 'cat /tmp/rd23-lan-if 2>/dev/null')
[ -n "$LAN_IF_B" ] || fail "VM B did not record its LAN interface"
ssh_b 'rm -f /tmp/rd23-lan.pcap /tmp/cap.pid /tmp/cap.log' >/dev/null 2>&1
ssh_b "setsid python3 /tmp/guest-pcap.py $LAN_IF_B /tmp/rd23-lan.pcap 0 /tmp/cap.pid </dev/null >/tmp/cap.log 2>&1 &" >/dev/null 2>&1
for _ in $(seq 1 20); do
    ssh_b '[ -f /tmp/cap.pid ]' >/dev/null 2>&1 && break
    sleep 0.5
done
ssh_b '[ -f /tmp/cap.pid ]' >/dev/null 2>&1 || fail "pcap capture did not start on VM B"
log "pcap capturing on VM B interface $LAN_IF_B"

# ---------------------------------------------------------------- round 1
# B shares by words; A pairs and controls B. The share host reads its consent
# answer only after a claim arrives, so the answer is a file (readable whenever
# the claim comes) rather than a pipe that would already be closed.
ssh_b 'rm -f /tmp/rd-share.log; printf "y\n" >/tmp/rd-share-answer' >/dev/null 2>&1
ssh_b "setsid rhydesk share --words --name $B_NAME --timeout 120 </tmp/rd-share-answer >/tmp/rd-share.log 2>&1 &" >/dev/null 2>&1
WORDS=""
QR=""
for _ in $(seq 1 60); do
    WORDS=$(ssh_b 'sed -n "s/^words: //p" /tmp/rd-share.log 2>/dev/null | head -1')
    QR=$(ssh_b 'sed -n "s/^qr: //p" /tmp/rd-share.log 2>/dev/null | head -1')
    [ -n "$WORDS" ] && [ -n "$QR" ] && break
    sleep 1
done
[ -n "$WORDS" ] && [ -n "$QR" ] || { ssh_b 'cat /tmp/rd-share.log' >>"$GATE_LOG" 2>&1; fail "VM B produced no share QR and words"; }
log "round 1: B sharing a protected invitation (QR + 12 words)"

ssh_a "rhydesk add '$QR' --words '$WORDS' --host $B_IP:$SHARE_PORT --name $A_NAME" \
    >"$EVIDENCE/pair-round1-a.log" 2>&1 || { tail -4 "$EVIDENCE/pair-round1-a.log"; fail "round 1: A could not pair with B"; }
grep -q "paired with" "$EVIDENCE/pair-round1-a.log" || fail "round 1: pairing not confirmed"
ssh_b 'cat /tmp/rd-share.log' >"$EVIDENCE/pair-round1-b.log" 2>&1
grep -q "approved" "$EVIDENCE/pair-round1-b.log" || fail "round 1: B did not approve A"
ssh_b "pkill -x rhydesk 2>/dev/null; true" >/dev/null 2>&1
log "round 1: A paired with B (protected invitation)"

# ---------------------------------------------------------------- S1: A controls B
# B's pre-session screendump gives B's real screen size.
python3 "$VM_SCRIPTS/qmp-screendump.py" "$WORKDIR/qmp-b.sock" "$EVIDENCE/desktop-b-pre.ppm" \
    >>"$GATE_LOG" 2>&1 || fail "S1: QMP screendump of B failed"

# A's grant on B is standing from round 1, so the connect is served without a
# prompt and B logs the establishment line instead; wait for that. The offset is
# taken before the launch: a fast establishment is logged while the ssh launch
# is still in flight, and a line an offset sits after can never be matched.
B_OFF=$(daemon_offset ssh_b)
ssh_a 'rm -f /tmp/rd23-frame.ppm /tmp/rd23-connect-a.log /tmp/rd23-connect-a.pid' >/dev/null 2>&1
ssh_a "setsid sh -c 'echo \$\$ >/tmp/rd23-connect-a.pid; $XENV; exec rhydesk connect $B_NAME --save-frame /tmp/rd23-frame.ppm' </dev/null >/tmp/rd23-connect-a.log 2>&1 &" \
    >/dev/null 2>&1
wait_daemon_log ssh_b "$B_OFF" "approved $A_NAME" 60 \
    || { { echo "--- S1: B daemon log (whole file) ---"; ssh_b 'tail -40 /tmp/rhydeskd.log' 2>&1; } >>"$GATE_LOG" 2>&1; \
         ssh_a 'cat /tmp/rd23-connect-a.log' >>"$GATE_LOG" 2>&1; \
         fail "S1: B did not approve A"; }
wait_guest_log ssh_a /tmp/rd23-connect-a.log "connected to" 80 \
    || { ssh_a 'cat /tmp/rd23-connect-a.log' >>"$GATE_LOG" 2>&1; fail "S1: A did not connect to B"; }
log "S1: $(grep 'connected to' <<<"$GUEST_LOG" | head -1)"

wait_viewer ssh_a \
    || { ssh_a 'tail -20 /tmp/rd23-connect-a.log' >>"$GATE_LOG" 2>&1; fail "S1: the viewer window never appeared on A"; }
# The crops below compare the viewer's rectangle on the controller's screen with
# the same rectangle of the host's desktop, so the viewer must sit at the origin:
# the window manager applies the move a moment after the request, so the move is
# repeated until the geometry reads 0,0.
for _ in 1 2 3 4 5 6 7 8; do
    ssh_a "$XENV; xdotool windowmove $WIN_ID 0 0 >/dev/null 2>&1 || true" >/dev/null 2>&1
    sleep 0.5
    read -r WIN_X WIN_Y WIN_W WIN_H <<<"$(ssh_a "$XENV; python3 /tmp/xwin-list.py 2>/dev/null" | awk -v id="$WIN_ID" '$1 == id {split($4, wh, "x"); print $2, $3, wh[1], wh[2]; exit}')"
    [ "$WIN_X" = "0" ] && [ "$WIN_Y" = "0" ] && break
done
[ -n "$WIN_X" ] || fail "S1: viewer geometry unreadable after move"
log "S1: viewer window $WIN_ID at $WIN_X,$WIN_Y ${WIN_W}x$WIN_H"

# The host moves its real cursor to the root coordinates the viewer reported,
# so the target must sit inside both screens: the intersection of the viewer
# rectangle and B's screen rectangle.
IX0=$WIN_X; [ "$IX0" -lt 0 ] && IX0=0
IX1=$(( WIN_X + WIN_W )); [ "$IX1" -gt "$B_W" ] && IX1=$B_W
IY0=$WIN_Y; [ "$IY0" -lt 0 ] && IY0=0
IY1=$(( WIN_Y + WIN_H )); [ "$IY1" -gt "$B_H" ] && IY1=$B_H
[ "$IX1" -gt "$IX0" ] && [ "$IY1" -gt "$IY0" ] || fail "S1: viewer does not overlap B's screen"
TX=$(( (IX0 + IX1) / 2 )); TY=$(( (IY0 + IY1) / 2 ))
# The viewer takes the pointer once it is the active window and has mapped, so
# it is activated first; the move is repeated until the host's cursor is where it
# was asked to be.
ssh_a "$XENV; xdotool windowactivate --sync $WIN_ID 2>/dev/null || true" >/dev/null 2>&1
for _ in 1 2 3 4 5 6 7 8; do
    ssh_a "$XENV; xdotool mousemove $TX $TY" >/dev/null 2>&1
    sleep 1
    ssh_b "$XENV; xdotool getmouselocation 2>/dev/null" >"$EVIDENCE/mouse-on-b.log" 2>&1
    mouse_matches "$EVIDENCE/mouse-on-b.log" "$TX" "$TY" && break
done
if ! mouse_matches "$EVIDENCE/mouse-on-b.log" "$TX" "$TY"; then
    { echo "--- S1: the pointer never arrived on B ---";
      echo "--- A cursor ---"; ssh_a "$XENV; xdotool getmouselocation" 2>&1;
      echo "--- A window listing ---"; ssh_a "$XENV; python3 /tmp/xwin-list.py" 2>&1;
      echo "--- A active window ---"; ssh_a "$XENV; xdotool getactivewindow" 2>&1;
      echo "--- A viewer log ---"; ssh_a 'cat /tmp/rd23-connect-a.log' 2>&1; } >>"$GATE_LOG" 2>&1
fi
check_mouse "$EVIDENCE/mouse-on-b.log" "$TX" "$TY"

# Type into B's terminal: the host injects into B's focused window, so B's
# terminal is focused first, then the keys go to A's focused viewer window. The
# keys reach the viewer as XSendEvent events once it has mapped and taken the
# pointer, so the type is repeated until B's marker appears.
ssh_b "$XENV; xdotool windowactivate --sync \$(cat /tmp/rd23-win-id) 2>/dev/null || true" >/dev/null 2>&1
ssh_a "$XENV; xdotool windowactivate --sync $WIN_ID 2>/dev/null || true" >/dev/null 2>&1
for _ in 1 2 3 4 5; do
    ssh_a "$XENV; xdotool type --window $WIN_ID 'touch /tmp/rd23-typed-b'" >/dev/null 2>&1
    ssh_a "$XENV; xdotool key --window $WIN_ID Return" >/dev/null 2>&1
    sleep 2
    ssh_b '[ -f /tmp/rd23-typed-b ]' >/dev/null 2>&1 && break
done
ssh_b '[ -f /tmp/rd23-typed-b ]' >/dev/null 2>&1 || {
    ssh_b "$XENV; echo active=\$(xdotool getactivewindow 2>/dev/null); wmctrl -l -p 2>/dev/null" \
        >"$EVIDENCE/focus-on-b.log" 2>&1
    { echo "--- S1: typing failed, five tries ---";
      echo "--- A window listing ---"; ssh_a "$XENV; python3 /tmp/xwin-list.py" 2>&1;
      echo "--- A active window ---"; ssh_a "$XENV; xdotool getactivewindow" 2>&1;
      echo "--- A viewer log ---"; ssh_a 'cat /tmp/rd23-connect-a.log' 2>&1;
      echo "--- B focus ---"; cat "$EVIDENCE/focus-on-b.log";
      echo "--- B daemon log ---"; ssh_b 'tail -20 /tmp/rhydeskd.log' 2>&1; } >>"$GATE_LOG" 2>&1
    fail "S1: typed marker missing on B"
}
log "S1: B received mouse + typing"

# Screens: B's desktop (typed text visible) and A's screen with the viewer
# showing B's desktop. The viewer's client pixels correspond one-to-one to B's
# screen pixels, so the same region of both screenshots must be alike even
# when decoration or placement shifts the viewer inside A's screen.
python3 "$VM_SCRIPTS/qmp-screendump.py" "$WORKDIR/qmp-b.sock" "$EVIDENCE/desktop-b.ppm" \
    >>"$GATE_LOG" 2>&1 || fail "S1: QMP screendump of B failed"
python3 "$VM_SCRIPTS/qmp-screendump.py" "$WORKDIR/qmp-a.sock" "$EVIDENCE/desktop-a-live.ppm" \
    >>"$GATE_LOG" 2>&1 || fail "S1: QMP screendump of A failed"
CX0=$WIN_X; [ "$CX0" -lt 0 ] && CX0=0
CY0=$WIN_Y; [ "$CY0" -lt 0 ] && CY0=0
CX1=$(( WIN_X + WIN_W )); [ "$CX1" -gt "$A_W" ] && CX1=$A_W
CY1=$(( WIN_Y + WIN_H )); [ "$CY1" -gt "$A_H" ] && CY1=$A_H
CW=$(( CX1 - CX0 )); CH=$(( CY1 - CY0 ))
[ "$CW" -gt 0 ] && [ "$CH" -gt 0 ] || fail "S1: the viewer is not visible on A's screen"
BX0=$(( CX0 - WIN_X )); BY0=$(( CY0 - WIN_Y ))
python3 "$VM_SCRIPTS/crop-ppm.py" "$EVIDENCE/desktop-a-live.ppm" "$CX0" "$CY0" "$CW" "$CH" \
    "$EVIDENCE/viewer-a-on-b.ppm" >>"$GATE_LOG" 2>&1 || fail "S1: viewer crop failed"
python3 "$VM_SCRIPTS/crop-ppm.py" "$EVIDENCE/desktop-b.ppm" "$BX0" "$BY0" "$CW" "$CH" \
    "$EVIDENCE/desktop-b-region.ppm" >>"$GATE_LOG" 2>&1 || fail "S1: B region crop failed"

ssh_a 'kill -9 "$(cat /tmp/rd23-connect-a.pid)"' >/dev/null 2>&1
# The daemon prints its closing line only when the pump ends, and a pump that is
# blocked in a send to a dead viewer needs the socket to drain before it faults.
wait_daemon_log ssh_b "$B_OFF" "session with $A_NAME" 60 \
    || { { echo "--- S1: B daemon log (whole file) ---"; ssh_b 'tail -40 /tmp/rhydeskd.log' 2>&1;
           echo "--- S1: processes ---"; ssh_b 'pgrep -a rhydeskd; pgrep -a rhydesk' 2>&1; \
             ssh_a 'pgrep -a rhydesk' 2>&1;
           echo "--- S1: A connect log ---"; ssh_a 'tail -20 /tmp/rd23-connect-a.log' 2>&1; } >>"$GATE_LOG" 2>&1;
         fail "S1: B's session did not end"; }
SESS=$(grep "session with $A_NAME" <<<"$LAST_LOG" | tail -1)
FRAMES=$(grep -oE '[0-9]+ frames streamed' <<<"$SESS" | head -1 | awk '{print $1}')
[ "${FRAMES:-0}" -ge 1 ] || fail "S1: no frames streamed ($SESS)"
log "S1: $SESS"

pull_from_a /tmp/rd23-frame.ppm "$EVIDENCE/frame-a-on-b.ppm" >/dev/null 2>&1 || fail "S1: could not pull the saved frame"
[ -s "$EVIDENCE/frame-a-on-b.ppm" ] || fail "S1: saved frame is empty"

python3 "$VM_SCRIPTS/ssim.py" "$EVIDENCE/frame-a-on-b.ppm" "$EVIDENCE/desktop-b.ppm" --min "$SSIM_MIN" \
    >"$EVIDENCE/ssim-round1.log" 2>&1 || { cat "$EVIDENCE/ssim-round1.log"; fail "S1: frame fidelity below $SSIM_MIN"; }
log "S1: frame fidelity $(cat "$EVIDENCE/ssim-round1.log")"
python3 "$VM_SCRIPTS/ssim.py" "$EVIDENCE/viewer-a-on-b.ppm" "$EVIDENCE/desktop-b-region.ppm" --min "$SSIM_MIN" \
    >"$EVIDENCE/ssim-viewer1.log" 2>&1 || { cat "$EVIDENCE/ssim-viewer1.log"; fail "S1: viewer region below $SSIM_MIN"; }
log "S1: viewer shows B's desktop ($(cat "$EVIDENCE/ssim-viewer1.log"))"

# ---------------------------------------------------------------- round 2
# A shares by QR; B pairs and controls A.
ssh_a 'rm -f /tmp/rd-share.log; printf "y\n" >/tmp/rd-share-answer' >/dev/null 2>&1
ssh_a "setsid rhydesk share --name $A_NAME --timeout 120 </tmp/rd-share-answer >/tmp/rd-share.log 2>&1 &" >/dev/null 2>&1
QR=""
for _ in $(seq 1 60); do
    QR=$(ssh_a 'sed -n "s/^qr: //p" /tmp/rd-share.log 2>/dev/null | head -1')
    [ -n "$QR" ] && break
    sleep 1
done
[ -n "$QR" ] || { ssh_a 'cat /tmp/rd-share.log' >>"$GATE_LOG" 2>&1; fail "VM A produced no QR"; }
log "round 2: A sharing by QR"

# Record B's LAN state so a routing failure is told apart from a pairing bug.
ssh_b 'ip -4 addr show; ip -4 route show; nmcli device status 2>/dev/null' \
    >"$EVIDENCE/net-b-before-round2.log" 2>&1

ssh_b "rhydesk add '$QR' --host $A_IP:$SHARE_PORT --name $B_NAME" \
    >"$EVIDENCE/pair-round2-b.log" 2>&1 || { tail -4 "$EVIDENCE/pair-round2-b.log"; cat "$EVIDENCE/net-b-before-round2.log"; fail "round 2: B could not pair with A"; }
grep -q "paired with" "$EVIDENCE/pair-round2-b.log" || fail "round 2: pairing not confirmed"
ssh_a 'cat /tmp/rd-share.log' >"$EVIDENCE/pair-round2-a.log" 2>&1
grep -q "approved" "$EVIDENCE/pair-round2-a.log" || fail "round 2: A did not approve B"
ssh_a "pkill -x rhydesk 2>/dev/null; true" >/dev/null 2>&1
log "round 2: B paired with A (QR)"

# ---------------------------------------------------------------- S2: B controls A
python3 "$VM_SCRIPTS/qmp-screendump.py" "$WORKDIR/qmp-a.sock" "$EVIDENCE/desktop-a-pre.ppm" \
    >>"$GATE_LOG" 2>&1 || fail "S2: QMP screendump of A failed"

# B's grant on A is standing from round 2, so the connect is served without a
# prompt and A logs the establishment line instead; wait for that. The offset is
# taken before the launch, so a fast establishment is not missed.
A_OFF=$(daemon_offset ssh_a)
ssh_b 'rm -f /tmp/rd23-frame.ppm /tmp/rd23-connect-b.log /tmp/rd23-connect-b.pid' >/dev/null 2>&1
ssh_b "setsid sh -c 'echo \$\$ >/tmp/rd23-connect-b.pid; $XENV; exec rhydesk connect $A_NAME --save-frame /tmp/rd23-frame.ppm' </dev/null >/tmp/rd23-connect-b.log 2>&1 &" \
    >/dev/null 2>&1
wait_daemon_log ssh_a "$A_OFF" "approved $B_NAME" 60 \
    || { { echo "--- S2: A daemon log (whole file) ---"; ssh_a 'tail -40 /tmp/rhydeskd.log' 2>&1; } >>"$GATE_LOG" 2>&1; \
         fail "S2: A did not approve B"; }
wait_guest_log ssh_b /tmp/rd23-connect-b.log "connected to" 80 \
    || { ssh_b 'cat /tmp/rd23-connect-b.log' >>"$GATE_LOG" 2>&1; fail "S2: B did not connect to A"; }
log "S2: $(grep 'connected to' <<<"$GUEST_LOG" | head -1)"

wait_viewer ssh_b \
    || { ssh_b 'tail -20 /tmp/rd23-connect-b.log' >>"$GATE_LOG" 2>&1; fail "S2: the viewer window never appeared on B"; }
for _ in 1 2 3 4 5 6 7 8; do
    ssh_b "$XENV; xdotool windowmove $WIN_ID 0 0 >/dev/null 2>&1 || true" >/dev/null 2>&1
    sleep 0.5
    read -r WIN_X WIN_Y WIN_W WIN_H <<<"$(ssh_b "$XENV; python3 /tmp/xwin-list.py 2>/dev/null" | awk -v id="$WIN_ID" '$1 == id {split($4, wh, "x"); print $2, $3, wh[1], wh[2]; exit}')"
    [ "$WIN_X" = "0" ] && [ "$WIN_Y" = "0" ] && break
done
[ -n "$WIN_X" ] || fail "S2: viewer geometry unreadable after move"

IX0=$WIN_X; [ "$IX0" -lt 0 ] && IX0=0
IX1=$(( WIN_X + WIN_W )); [ "$IX1" -gt "$A_W" ] && IX1=$A_W
IY0=$WIN_Y; [ "$IY0" -lt 0 ] && IY0=0
IY1=$(( WIN_Y + WIN_H )); [ "$IY1" -gt "$A_H" ] && IY1=$A_H
[ "$IX1" -gt "$IX0" ] && [ "$IY1" -gt "$IY0" ] || fail "S2: viewer does not overlap A's screen"
TX=$(( (IX0 + IX1) / 2 )); TY=$(( (IY0 + IY1) / 2 ))
ssh_b "$XENV; xdotool windowactivate --sync $WIN_ID 2>/dev/null || true" >/dev/null 2>&1
for _ in 1 2 3 4 5 6 7 8; do
    ssh_b "$XENV; xdotool mousemove $TX $TY" >/dev/null 2>&1
    sleep 1
    ssh_a "$XENV; xdotool getmouselocation 2>/dev/null" >"$EVIDENCE/mouse-on-a.log" 2>&1
    mouse_matches "$EVIDENCE/mouse-on-a.log" "$TX" "$TY" && break
done
if ! mouse_matches "$EVIDENCE/mouse-on-a.log" "$TX" "$TY"; then
    { echo "--- S2: the pointer never arrived on A ---";
      echo "--- B cursor ---"; ssh_b "$XENV; xdotool getmouselocation" 2>&1;
      echo "--- B window listing ---"; ssh_b "$XENV; python3 /tmp/xwin-list.py" 2>&1;
      echo "--- B active window ---"; ssh_b "$XENV; xdotool getactivewindow" 2>&1;
      echo "--- B viewer log ---"; ssh_b 'cat /tmp/rd23-connect-b.log' 2>&1; } >>"$GATE_LOG" 2>&1
fi
check_mouse "$EVIDENCE/mouse-on-a.log" "$TX" "$TY"

ssh_a "$XENV; xdotool windowactivate --sync \$(cat /tmp/rd23-win-id) 2>/dev/null || true" >/dev/null 2>&1
ssh_b "$XENV; xdotool windowactivate --sync $WIN_ID 2>/dev/null || true" >/dev/null 2>&1
for _ in 1 2 3 4 5; do
    ssh_b "$XENV; xdotool type --window $WIN_ID 'touch /tmp/rd23-typed-a'" >/dev/null 2>&1
    ssh_b "$XENV; xdotool key --window $WIN_ID Return" >/dev/null 2>&1
    sleep 2
    ssh_a '[ -f /tmp/rd23-typed-a ]' >/dev/null 2>&1 && break
done
ssh_a '[ -f /tmp/rd23-typed-a ]' >/dev/null 2>&1 || {
    ssh_a "$XENV; echo active=\$(xdotool getactivewindow 2>/dev/null); wmctrl -l -p 2>/dev/null" \
        >"$EVIDENCE/focus-on-a.log" 2>&1
    { echo "--- S2: typing failed, five tries ---";
      echo "--- B window listing ---"; ssh_b "$XENV; python3 /tmp/xwin-list.py" 2>&1;
      echo "--- B active window ---"; ssh_b "$XENV; xdotool getactivewindow" 2>&1;
      echo "--- B viewer log ---"; ssh_b 'cat /tmp/rd23-connect-b.log' 2>&1;
      echo "--- A focus ---"; cat "$EVIDENCE/focus-on-a.log";
      echo "--- A daemon log ---"; ssh_a 'tail -20 /tmp/rhydeskd.log' 2>&1; } >>"$GATE_LOG" 2>&1
    fail "S2: typed marker missing on A"
}
log "S2: A received mouse + typing"

python3 "$VM_SCRIPTS/qmp-screendump.py" "$WORKDIR/qmp-a.sock" "$EVIDENCE/desktop-a.ppm" \
    >>"$GATE_LOG" 2>&1 || fail "S2: QMP screendump of A failed"
python3 "$VM_SCRIPTS/qmp-screendump.py" "$WORKDIR/qmp-b.sock" "$EVIDENCE/desktop-b-live.ppm" \
    >>"$GATE_LOG" 2>&1 || fail "S2: QMP screendump of B failed"
CX0=$WIN_X; [ "$CX0" -lt 0 ] && CX0=0
CY0=$WIN_Y; [ "$CY0" -lt 0 ] && CY0=0
CX1=$(( WIN_X + WIN_W )); [ "$CX1" -gt "$B_W" ] && CX1=$B_W
CY1=$(( WIN_Y + WIN_H )); [ "$CY1" -gt "$B_H" ] && CY1=$B_H
CW=$(( CX1 - CX0 )); CH=$(( CY1 - CY0 ))
[ "$CW" -gt 0 ] && [ "$CH" -gt 0 ] || fail "S2: the viewer is not visible on B's screen"
BX0=$(( CX0 - WIN_X )); BY0=$(( CY0 - WIN_Y ))
python3 "$VM_SCRIPTS/crop-ppm.py" "$EVIDENCE/desktop-b-live.ppm" "$CX0" "$CY0" "$CW" "$CH" \
    "$EVIDENCE/viewer-b-on-a.ppm" >>"$GATE_LOG" 2>&1 || fail "S2: viewer crop failed"
python3 "$VM_SCRIPTS/crop-ppm.py" "$EVIDENCE/desktop-a.ppm" "$BX0" "$BY0" "$CW" "$CH" \
    "$EVIDENCE/desktop-a-region.ppm" >>"$GATE_LOG" 2>&1 || fail "S2: A region crop failed"

ssh_b 'kill -9 "$(cat /tmp/rd23-connect-b.pid)"' >/dev/null 2>&1
# The host notices a killed viewer only when its socket write faults, which takes
# tens of seconds: S1 measured 24 s from the kill to the closing line.
wait_daemon_log ssh_a "$A_OFF" "session with $B_NAME" 60 \
    || { ssh_a 'tail -40 /tmp/rhydeskd.log' >>"$GATE_LOG" 2>&1; fail "S2: A's session did not end"; }
SESS=$(grep "session with $B_NAME" <<<"$LAST_LOG" | tail -1)
FRAMES=$(grep -oE '[0-9]+ frames streamed' <<<"$SESS" | head -1 | awk '{print $1}')
[ "${FRAMES:-0}" -ge 1 ] || fail "S2: no frames streamed ($SESS)"
log "S2: $SESS"

pull_from_b /tmp/rd23-frame.ppm "$EVIDENCE/frame-b-on-a.ppm" >/dev/null 2>&1 || fail "S2: could not pull the saved frame"
[ -s "$EVIDENCE/frame-b-on-a.ppm" ] || fail "S2: saved frame is empty"

python3 "$VM_SCRIPTS/ssim.py" "$EVIDENCE/frame-b-on-a.ppm" "$EVIDENCE/desktop-a.ppm" --min "$SSIM_MIN" \
    >"$EVIDENCE/ssim-round2.log" 2>&1 || { cat "$EVIDENCE/ssim-round2.log"; fail "S2: frame fidelity below $SSIM_MIN"; }
log "S2: frame fidelity $(cat "$EVIDENCE/ssim-round2.log")"
python3 "$VM_SCRIPTS/ssim.py" "$EVIDENCE/viewer-b-on-a.ppm" "$EVIDENCE/desktop-a-region.ppm" --min "$SSIM_MIN" \
    >"$EVIDENCE/ssim-viewer2.log" 2>&1 || { cat "$EVIDENCE/ssim-viewer2.log"; fail "S2: viewer region below $SSIM_MIN"; }
log "S2: viewer shows A's desktop ($(cat "$EVIDENCE/ssim-viewer2.log"))"

# ---------------------------------------------------------------- S3: view only
# A views B with the terminal viewer. The display must answer nothing and fail
# fast: 127.0.0.1:1 is refused instantly, while a bare :99 leaves the guest Xlib
# blocked in a TCP connect for minutes (seen in /proc/<pid>/syscall). Frames must
# flow and every input event must be refused by the host.
ssh_a 'printf "touch /tmp/rd23-view-probe\n" > /tmp/rd23-view-stdin' >/dev/null 2>&1
ssh_a 'rm -f /tmp/rd23-view.log /tmp/rd23-view.pid' >/dev/null 2>&1
XD=$(ssh_a "export DISPLAY=127.0.0.1:1; timeout 5 python3 -c 'import ctypes; x=ctypes.CDLL(\"libX11.so.6\"); x.XInitThreads(); x.XOpenDisplay.restype=ctypes.c_void_p; d=x.XOpenDisplay(None); print(\"NULL\" if not d else \"OK\")' 2>&1; echo rc=\$?" 2>&1 | tr '\n' ' ')
log "S3: ctypes XOpenDisplay on 127.0.0.1:1 from a shell: ${XD:-no output}"
# A's grant on B is standing from round 1, which would serve this connect
# without a prompt; drop the standing flag so the view-only consent prompt
# appears and the "v" answer below sets the scope.
unset_standing ssh_b "$A_NAME"
B_OFF=$(daemon_offset ssh_b)
ssh_a "setsid sh -c 'echo \$\$ >/tmp/rd23-view.pid; export DISPLAY=127.0.0.1:1; exec rhydesk connect $B_NAME' </tmp/rd23-view-stdin >/tmp/rd23-view.log 2>&1 &" \
    >/dev/null 2>&1
wait_daemon_log ssh_b "$B_OFF" "Allow $A_NAME" 60 \
    || { ssh_b 'tail -40 /tmp/rhydeskd.log' >>"$GATE_LOG" 2>&1; fail "S3: no consent prompt on B"; }
answer_consent ssh_b v
wait_guest_log ssh_a /tmp/rd23-view.log "connected to" 80 \
    || { ssh_a 'cat /tmp/rd23-view.log' >>"$GATE_LOG" 2>&1; fail "S3: A did not connect to B"; }
# The connect line reads "scope: view, route: ..." (rd17 named the route it
# dialed), so the old "scope: view" followed-by-no-comma check can never match.
# Read the scope field exactly instead: view-only means the scope names view
# and never control - the input-refusal proofs below are unchanged.
grep -q "scope: view" <<<"$GUEST_LOG" && ! grep -q "scope: view, control" <<<"$GUEST_LOG" \
    || { cat <<<"$GUEST_LOG"; fail "S3: the session is not view-only"; }
sleep 5
ssh_a 'kill -9 "$(cat /tmp/rd23-view.pid)"' >/dev/null 2>&1
wait_daemon_log ssh_b "$B_OFF" "session with $A_NAME" 60 \
    || { ssh_b 'tail -40 /tmp/rhydeskd.log' >>"$GATE_LOG" 2>&1; fail "S3: B's session did not end"; }
{ echo "--- S3: A viewer log ---"; ssh_a 'cat /tmp/rd23-view.log' 2>&1;
  echo "--- S3: stdin file bytes ---"; ssh_a 'wc -c /tmp/rd23-view-stdin' 2>&1; } >>"$GATE_LOG" 2>&1 || true
SESS=$(grep "session with $A_NAME" <<<"$LAST_LOG" | tail -1)
FRAMES=$(grep -oE '[0-9]+ frames streamed' <<<"$SESS" | head -1 | awk '{print $1}')
DROPPED=$(grep -oE '[0-9]+ input events dropped' <<<"$SESS" | head -1 | awk '{print $1}')
[ "${FRAMES:-0}" -ge 1 ] || fail "S3: no frames streamed in view scope ($SESS)"
[ "${DROPPED:-0}" -ge 1 ] || { ssh_b '[ -f /tmp/rd23-view-probe ] && echo "S3: probe exists on B" || echo "S3: probe absent on B"' >>"$GATE_LOG" 2>&1; fail "S3: input was not refused ($SESS)"; }
ssh_b '[ ! -f /tmp/rd23-view-probe ]' >/dev/null 2>&1 \
    || fail "S3: view-only input reached B anyway"
log "S3: view-only session: $SESS"

# ---------------------------------------------------------------- S7: manual routes when discovery is blocked
# guest-setup stopped avahi, so no mDNS can locate B here: the only route
# sources are the remembered ones and the user's manual routes (task rd17).
# To prove a manual route really carries a session, B's remembered routes are
# cleared from A's store first - the state a host that moved network leaves
# behind - so connect must dial the manual route alone and name it. The
# successful session re-remembers the working address, so the rounds after S4
# keep their routes.
ssh_a "rhydesk route add $B_NAME $B_IP:$DESKD_PORT" >"$EVIDENCE/route-add.log" 2>&1 \
    || { cat "$EVIDENCE/route-add.log"; fail "S7: route add failed"; }
grep -q "route added for $B_NAME: $B_IP:$DESKD_PORT" "$EVIDENCE/route-add.log" \
    || { cat "$EVIDENCE/route-add.log"; fail "S7: route add did not store the route"; }
ssh_a "rhydesk route list $B_NAME" >"$EVIDENCE/route-list.log" 2>&1 \
    || { cat "$EVIDENCE/route-list.log"; fail "S7: route list failed"; }
grep -q "^$B_NAME: $B_IP:$DESKD_PORT$" "$EVIDENCE/route-list.log" \
    || { cat "$EVIDENCE/route-list.log"; fail "S7: route list did not show the route"; }
ssh_a "rhydesk route remove $B_NAME $B_IP:$DESKD_PORT" >"$EVIDENCE/route-remove.log" 2>&1 \
    || { cat "$EVIDENCE/route-remove.log"; fail "S7: route remove failed"; }
grep -q "route removed for $B_NAME: $B_IP:$DESKD_PORT" "$EVIDENCE/route-remove.log" \
    || { cat "$EVIDENCE/route-remove.log"; fail "S7: route remove did not take effect"; }
ssh_a "rhydesk route add $B_NAME $B_IP:$DESKD_PORT" >/dev/null 2>&1 \
    || fail "S7: the manual route could not be re-added"
# Clear B's remembered routes from A's store: without them the manual route is
# the only candidate, so the connect below proves it carries the session.
ssh_a "python3 -c 'import json; p=\"/root/.local/share/rhydesk/computers.json\"; d=json.load(open(p)); hit=[q for q in d[\"peers\"] if q[\"alias\"]==\"$B_NAME\"]; assert len(hit)==1, \"peer not found\"; n=len(hit[0][\"routes\"]); hit[0][\"routes\"]=[]; json.dump(d, open(p,\"w\")); print(\"cleared\", n)'" \
    >"$EVIDENCE/route-clear.log" 2>&1 \
    || { cat "$EVIDENCE/route-clear.log"; fail "S7: could not clear the remembered routes"; }
grep -q "^cleared [1-9]" "$EVIDENCE/route-clear.log" \
    || { cat "$EVIDENCE/route-clear.log"; fail "S7: no remembered routes were cleared"; }
ssh_a 'rm -f /tmp/rd23-s7.log /tmp/rd23-s7.pid' >/dev/null 2>&1
B_OFF=$(daemon_offset ssh_b)
ssh_a "setsid sh -c 'echo \$\$ >/tmp/rd23-s7.pid; $XENV; exec rhydesk connect $B_NAME' </dev/null >/tmp/rd23-s7.log 2>&1 &" \
    >/dev/null 2>&1
wait_daemon_log ssh_b "$B_OFF" "Allow $A_NAME" 60 \
    || { ssh_b 'tail -40 /tmp/rhydeskd.log' >>"$GATE_LOG" 2>&1; fail "S7: no consent prompt on B"; }
answer_consent ssh_b y
wait_guest_log ssh_a /tmp/rd23-s7.log "connected to" 80 \
    || { ssh_a 'cat /tmp/rd23-s7.log' >>"$GATE_LOG" 2>&1; fail "S7: A did not connect over the manual route"; }
grep -qF "route: $B_IP:$DESKD_PORT" <<<"$GUEST_LOG" \
    || { cat <<<"$GUEST_LOG"; fail "S7: the session did not name the manual route"; }
log "S7: manual route carried the session: $(grep -F 'route: ' <<<"$GUEST_LOG" | head -1)"
ssh_a 'kill -9 "$(cat /tmp/rd23-s7.pid)"' >/dev/null 2>&1
wait_daemon_log ssh_b "$B_OFF" "session with $A_NAME" 60 \
    || { ssh_b 'tail -40 /tmp/rhydeskd.log' >>"$GATE_LOG" 2>&1; fail "S7: B's session did not end"; }
ssh_a "rhydesk route remove $B_NAME $B_IP:$DESKD_PORT" >/dev/null 2>&1 \
    || fail "S7: the manual route could not be removed"

# ---------------------------------------------------------------- S4: stop sharing
# A live session ends the moment its grant is revoked, and the revoked device
# is refused on the next connect.
ssh_a 'rm -f /tmp/rd23-stop.log /tmp/rd23-stop.pid /tmp/rd23-reconnect.log' >/dev/null 2>&1
B_OFF=$(daemon_offset ssh_b)
ssh_a "setsid sh -c 'echo \$\$ >/tmp/rd23-stop.pid; $XENV; exec rhydesk connect $B_NAME' </dev/null >/tmp/rd23-stop.log 2>&1 &" \
    >/dev/null 2>&1
wait_daemon_log ssh_b "$B_OFF" "Allow $A_NAME" 60 \
    || { ssh_b 'tail -40 /tmp/rhydeskd.log' >>"$GATE_LOG" 2>&1; fail "S4: no consent prompt on B"; }
answer_consent ssh_b y
wait_guest_log ssh_a /tmp/rd23-stop.log "connected to" 80 \
    || { ssh_a 'cat /tmp/rd23-stop.log' >>"$GATE_LOG" 2>&1; fail "S4: A did not connect to B"; }
sleep 2
A_DEV=$(ssh_b 'rhydesk access' | sed -n 's/^rd23-a | \([^ ]*\) |.*/\1/p')
[ -n "$A_DEV" ] || { ssh_b 'rhydesk access' >>"$GATE_LOG" 2>&1; fail "S4: B lists no grant for A"; }
ssh_b "rhydesk revoke $A_DEV" >"$EVIDENCE/revoke-a-on-b.log" 2>&1
grep -q "revoked $A_DEV" "$EVIDENCE/revoke-a-on-b.log" \
    || { cat "$EVIDENCE/revoke-a-on-b.log"; fail "S4: revoke did not take effect"; }
wait_guest_log ssh_a /tmp/rd23-stop.log "session ended" 120 \
    || { { echo "--- S4: A stop log ---"; ssh_a 'cat /tmp/rd23-stop.log' 2>&1;
           echo "--- S4: A viewer process ---"; ssh_a 'p=$(pgrep -x rhydesk | head -1); echo "pid=$p"; ps -o pid,stat,wchan:24,etime,cmd -p "$p" 2>&1; cat "/proc/$p/stack" 2>&1 | head -8' 2>&1;
           echo "--- S4: B daemon log ---"; ssh_b 'tail -30 /tmp/rhydeskd.log' 2>&1; } >>"$GATE_LOG" 2>&1;
         fail "S4: the session did not end after revoke"; }
log "S4: session ended on revoke: $(grep 'session ended' <<<"$GUEST_LOG" | head -1)"
B_CONSENT_BEFORE=$(ssh_b 'grep -c "Allow rd23-a" /tmp/rhydeskd.log')
ssh_a 'rhydesk connect rd23-b 2>&1; echo "rc=$?"' \
    >"$EVIDENCE/reconnect-after-revoke.log" 2>&1
# The zero-setup rule (b2d688b): a refused claimant - here a revoked device -
# gets the connection closed with no byte back, so the controller cannot be told
# the reason and reports the host as unreachable. The refusal is proven by the
# client getting no session and exiting non-zero, by B's list still showing the
# grant revoked, and by B raising no further consent prompt (the refusal is at
# hello, before consent).
B_CONSENT_AFTER=$(ssh_b 'grep -c "Allow rd23-a" /tmp/rhydeskd.log')
grep -q "connected to" "$EVIDENCE/reconnect-after-revoke.log" \
    && { cat "$EVIDENCE/reconnect-after-revoke.log"; fail "S4: the revoked device connected anyway"; }
grep -q 'rc=[1-9]' "$EVIDENCE/reconnect-after-revoke.log" \
    || { cat "$EVIDENCE/reconnect-after-revoke.log"; fail "S4: the refused reconnect exited 0"; }
B_AFTER=$(ssh_b 'rhydesk access' | sed -n 's/^rd23-a | [^ ]* | \(.*\) |.*/\1/p')
[ "$B_AFTER" = "revoked" ] \
    || { ssh_b 'rhydesk access' >>"$GATE_LOG" 2>&1; fail "S4: B no longer lists A as revoked"; }
[ "$B_CONSENT_BEFORE" = "$B_CONSENT_AFTER" ] \
    || { ssh_b 'tail -20 /tmp/rhydeskd.log' >>"$GATE_LOG" 2>&1;
         fail "S4: the refused reconnect reached consent on B"; }
log "S4: revoked device refused on the next connect (no session, B lists it revoked, no new prompt)"

# ---------------------------------------------------------------- S5: no stuck key
# A viewer killed mid-keypress must leave no modifier held on the host: the
# teardown releases every held key, and the server key state proves it.
ssh_b 'rm -f /tmp/rd23-key.log /tmp/rd23-key.pid' >/dev/null 2>&1
# B's grant on A is standing (round 2), so the connect is served without a
# prompt and A logs the establishment line; wait for that. The offset is taken
# before the launch, so a fast establishment is not missed.
A_OFF=$(daemon_offset ssh_a)
ssh_b "setsid sh -c 'echo \$\$ >/tmp/rd23-key.pid; $XENV; exec rhydesk connect $A_NAME' </dev/null >/tmp/rd23-key.log 2>&1 &" \
    >/dev/null 2>&1
wait_daemon_log ssh_a "$A_OFF" "approved $B_NAME" 60 \
    || { ssh_a 'tail -40 /tmp/rhydeskd.log' >>"$GATE_LOG" 2>&1; fail "S5: A did not approve B"; }
wait_guest_log ssh_b /tmp/rd23-key.log "connected to" 80 \
    || { ssh_b 'cat /tmp/rd23-key.log' >>"$GATE_LOG" 2>&1; fail "S5: B did not connect to A"; }
wait_viewer ssh_b \
    || { ssh_b 'tail -20 /tmp/rd23-key.log' >>"$GATE_LOG" 2>&1; fail "S5: the viewer window never appeared on B"; }
ssh_b "$XENV; xdotool windowactivate --sync $WIN_ID 2>/dev/null || true" >/dev/null 2>&1
ssh_b "$XENV; xdotool keydown Shift_L" >/dev/null 2>&1
sleep 1
ssh_a "$XENV; python3 /tmp/key-state.py Shift_L; echo rc=\$?" >"$EVIDENCE/key-down-on-a.log" 2>&1
{ grep -q "^down" "$EVIDENCE/key-down-on-a.log" && grep -q "rc=0" "$EVIDENCE/key-down-on-a.log"; } \
    || { cat "$EVIDENCE/key-down-on-a.log"; fail "S5: Shift_L was not held on A while the viewer lived"; }
ssh_b 'kill -9 "$(cat /tmp/rd23-key.pid)"' >/dev/null 2>&1
wait_daemon_log ssh_a "$A_OFF" "session with $B_NAME" 60 \
    || { ssh_a 'tail -40 /tmp/rhydeskd.log' >>"$GATE_LOG" 2>&1; fail "S5: A's session did not end"; }
sleep 1
ssh_a "$XENV; python3 /tmp/key-state.py Shift_L; echo rc=\$?" >"$EVIDENCE/key-up-on-a.log" 2>&1
{ grep -q "^up" "$EVIDENCE/key-up-on-a.log" && grep -q "rc=1" "$EVIDENCE/key-up-on-a.log"; } \
    || { cat "$EVIDENCE/key-up-on-a.log"; fail "S5: Shift_L stayed held on A after the viewer died"; }
log "S5: no stuck modifier after the viewer died mid-press"

# ---------------------------------------------------------------- S6: revoke during consent
# A revoke that lands while the consent prompt is open is re-checked after the
# prompt returns, so the claim is refused even though the answer was yes.
B_DEV=$(ssh_a 'rhydesk access' | sed -n 's/^rd23-b | \([^ ]*\) |.*/\1/p')
[ -n "$B_DEV" ] || { ssh_a 'rhydesk access' >>"$GATE_LOG" 2>&1; fail "S6: A lists no grant for B"; }
ssh_b 'rm -f /tmp/rd23-s6.log /tmp/rd23-s6.rc' >/dev/null 2>&1
# B's grant on A is standing from round 2; drop the standing flag so the consent
# prompt is open when the revoke below lands, which is what S6 proves.
unset_standing ssh_a "$B_NAME"
A_OFF=$(daemon_offset ssh_a)
ssh_b "setsid sh -c 'rhydesk connect $A_NAME >/tmp/rd23-s6.log 2>&1; echo \$? >/tmp/rd23-s6.rc' </dev/null >/dev/null 2>&1 &" \
    >/dev/null 2>&1
wait_daemon_log ssh_a "$A_OFF" "Allow $B_NAME" 60 \
    || { ssh_a 'tail -40 /tmp/rhydeskd.log' >>"$GATE_LOG" 2>&1; fail "S6: no consent prompt on A"; }
ssh_a "rhydesk revoke $B_DEV" >"$EVIDENCE/revoke-b-on-a.log" 2>&1
grep -q "revoked $B_DEV" "$EVIDENCE/revoke-b-on-a.log" \
    || { cat "$EVIDENCE/revoke-b-on-a.log"; fail "S6: revoke did not take effect"; }
answer_consent ssh_a y
for _ in $(seq 1 40); do
    ssh_b '[ -f /tmp/rd23-s6.rc ]' >/dev/null 2>&1 && break
    sleep 0.5
done
ssh_b '[ -f /tmp/rd23-s6.rc ]' >/dev/null 2>&1 || fail "S6: the refused connect never exited"
RC=$(ssh_b 'cat /tmp/rd23-s6.rc' | tr -d '[:space:]')
[ -n "$RC" ] && [ "$RC" != "0" ] \
    || { ssh_b 'cat /tmp/rd23-s6.log' >>"$GATE_LOG" 2>&1; fail "S6: the refused connect exited 0"; }
ssh_b 'cat /tmp/rd23-s6.log' >"$EVIDENCE/deny-mid-consent.log" 2>&1
grep -q "host denied: access revoked" "$EVIDENCE/deny-mid-consent.log" \
    || { cat "$EVIDENCE/deny-mid-consent.log"; fail "S6: the denial did not name access revoked"; }
log "S6: revoke during consent refused (rc=$RC)"

# ---------------------------------------------------------------- pcap check
# Stop the guest capture and enforce the isolation rules on the whole run.
CAP_PID=$(ssh_b 'cat /tmp/cap.pid 2>/dev/null')
if [ -n "$CAP_PID" ]; then
    ssh_b "kill '$CAP_PID' 2>/dev/null; true" >/dev/null 2>&1
    for _ in $(seq 1 20); do
        ssh_b "kill -0 '$CAP_PID' 2>/dev/null" >/dev/null 2>&1 || break
        sleep 0.5
    done
fi
pull_from_b /tmp/rd23-lan.pcap "$EVIDENCE/lan.pcap" >/dev/null 2>&1 || fail "could not pull the LAN pcap"
python3 "$VM_SCRIPTS/pcap-check.py" "$EVIDENCE/lan.pcap" --ips "$A_IP" "$B_IP" \
    >"$EVIDENCE/pcap-check.log" 2>&1 || { cat "$EVIDENCE/pcap-check.log"; fail "LAN pcap rules violated"; }
log "pcap: $(head -1 "$EVIDENCE/pcap-check.log")"

# ---------------------------------------------------------------- PASS
{
    echo "rd23 two-VM gate PASS"
    echo "date: $(date -Is)"
    echo "ISO: $ISO"
    echo "VM A: $A_IP (SSH :$A_SSH_PORT, ${A_W}x${A_H}), VM B: $B_IP (SSH :$B_SSH_PORT, ${B_W}x${B_H})"
    echo "round 1: A paired with B by the protected invitation (QR + 12 words) and controlled B (mouse, typing, frame)"
    echo "round 2: B paired with A by QR and controlled A (mouse, typing, frame)"
    echo "S3: view-only session streamed frames and dropped every input event"
    echo "S7: with discovery blocked and the remembered routes cleared, a manual route carried the session"
    echo "S4: revoke ended the live session; the revoked device was refused"
    echo "S5: a viewer killed mid-keypress left no held modifier on the host"
    echo "S6: a revoke during the consent prompt was refused"
    echo "frame fidelity: $(cat "$EVIDENCE/ssim-round1.log") / $(cat "$EVIDENCE/ssim-round2.log")"
    echo "viewer fidelity: $(cat "$EVIDENCE/ssim-viewer1.log") / $(cat "$EVIDENCE/ssim-viewer2.log")"
    echo "isolation: no default route, internet unreachable on both VMs"
    echo "LAN pcap: $(head -1 "$EVIDENCE/pcap-check.log")"
} >"$EVIDENCE/PASS"

{
    echo "# GATE: two VMs control each other"
    echo ""
    echo "Task rd23 (issue crhy/rhYdesk#1): the architecture's line that work is"
    echo "done only when two VMs control each other, proven end to end on real"
    echo "virtual machines. Run: \`bash scripts/vm/two-vm-gate.sh\` (this file is"
    echo "written on PASS; evidence lands in build/two-vm-gate/<date>/)."
    echo ""
    echo "## What was proven"
    echo ""
    echo "- Round 1: VM B issued a protected invitation (QR plus the twelve"
    echo "  words), VM A unlocked it, and A controlled B: the"
    echo "  pointer landed where A asked (within ${MOUSE_TOLERANCE}px), typed text"
    echo "  reached B's terminal, and the frame A received matched B's real screen"
    echo "  (SSIM >= $SSIM_MIN), as did the viewer window's pixels cropped from a"
    echo "  screenshot of A."
    echo "- Round 2: mirrored - A shared by a plain QR, B paired with it, and"
    echo "  B controlled A."
    echo "- View only: a terminal viewer received frames, but every input event"
    echo "  was dropped (the session log counts them)."
    echo "- Manual routes (rd17): with mDNS blocked and the remembered routes"
    echo "  cleared, a stored manual route was the only candidate and carried"
    echo "  the session; the connect named it, and route add/list/remove worked."
    echo "- Stop sharing: revoking the grant ended the live session at once, and"
    echo "  the revoked device was refused on the next connect: no session, a"
    echo "  non-zero exit, and no second consent prompt (the zero-setup rule gives"
    echo "  a refused claimant no byte back, so the controller sees an unreachable"
    echo "  host, not the reason)."
    echo "- No stuck key: a viewer killed mid-keypress left no modifier held on"
    echo "  the host; the server key state was down before and up after."
    echo "- Revoke during consent: a revoke landing while the prompt was open was"
    echo "  re-checked after the prompt and refused (host denied: access revoked)."
    echo "- Isolation: neither VM had a default route and neither reached the"
    echo "  internet; the packet capture on B's LAN interface saw only A<->B"
    echo "  traffic."
    echo ""
    echo "## Deviations from the task wording"
    echo ""
    echo "- The host has no tcpdump: the capture runs inside the guest (AF_PACKET,"
    echo "  scripts/vm/guest-pcap.py) and scripts/vm/pcap-check.py enforces the"
    echo "  rules."
    echo "- The stuck-key check reads the X server key state"
    echo "  (scripts/vm/key-state.py, XQueryKeymap) instead of xdotool's view;"
    echo "  key names are X keysym names (Shift_L), not xdotool aliases."
    echo "- The viewer window is located by diffing scripts/vm/xwin-list.py"
    echo "  listings; its pixels are cropped with scripts/vm/crop-ppm.py."
    echo "- The manual-route pass stages a lost remembered address by clearing"
    echo "  the routes array of A's store; the successful connect re-remembers"
    echo "  the working address, so the later rounds keep their routes."
    echo "- VM disks live under /media/rhy/data because the root filesystem is"
    echo "  full."
    echo ""
    echo "## Evidence"
    echo ""
    echo "build/two-vm-gate/<date>/ holds gate.log, the pairing and control logs,"
    echo "the daemon logs, the QMP screendumps (PPM), the saved frames, the"
    echo "viewer crops, the SSIM results, the key-state logs, the pcap and the"
    echo "pcap-check output, and the PASS marker."
} >"$REPO_ROOT/docs/GATE.md"

log "ALL CHECKS PASSED - PASS written to $EVIDENCE/PASS and docs/GATE.md"
exit 0