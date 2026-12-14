#!/bin/bash
# two-vm-gate.sh — task rd13: prove rhYdesk works between two real Spaced
# 12.26.1 VMs that control each other, with no server and no internet.
#
# Two QEMU VMs boot the live ISO. They are joined only by a point-to-point LAN
# (a QEMU socket netdev pair) and each keeps its WAN NAT NIC for SSH, but the
# gate deletes the WAN default route so neither VM can phone home. On the LAN:
#   round 1  B shares by words, A pairs, A controls B (mouse + typing + frame);
#   round 2  A shares by QR,  B pairs, B controls A (mouse + typing + frame).
# Evidence lands in build/two-vm-gate/ and a PASS file is written only when
# every check holds. The VM disks live under /home/rhy/bench-vms and a cleanup
# trap removes them, so bench-vms is empty when the gate finishes.
#
# Usage: bash scripts/vm/two-vm-gate.sh
set -u

REPO_ROOT=$(cd "$(dirname "$0")/../.." && pwd)
VM_SCRIPTS="$REPO_ROOT/scripts/vm"
EVIDENCE="$REPO_ROOT/build/two-vm-gate"
WORKDIR="/home/rhy/bench-vms/rd13-gate"
CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-/media/rhy/data/rhydesk-target}"

A_IP=192.168.77.10
B_IP=192.168.77.11
A_SSH_PORT=2260
B_SSH_PORT=2261
LAN_LISTEN_PORT=24444
A_NAME=rd13-a
B_NAME=rd13-b
DESKD_PORT=21001
SHARE_PORT=21000
VM_RAM_MB=2048
VM_CPUS=2
DISK_SIZE=8G
SSIM_MIN=0.9

A_QEMU_PID=""
B_QEMU_PID=""

mkdir -p "$EVIDENCE"
GATE_LOG="$EVIDENCE/gate.log"
: >"$GATE_LOG"

log() { printf '%s %s\n' "$(date +%H:%M:%S)" "$*" | tee -a "$GATE_LOG"; }
fail() { log "FAIL: $*"; exit 1; }

cleanup() {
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

# A VM boots with its display blank, so a black screen would make every frame
# proof pass for the wrong reason: wake it and prove it drew a real desktop.
wake_screen() {
    local sshfn="$1" qmp="$2" report
    "$sshfn" 'export DISPLAY=:0 XAUTHORITY=/home/user/.Xauthority
        xset s reset >/dev/null 2>&1 || true
        xset dpms force on >/dev/null 2>&1 || true
        xdotool mousemove 5 5 >/dev/null 2>&1 || true
        xdotool key --clearmodifiers shift >/dev/null 2>&1 || true' >/dev/null 2>&1 || true
    sleep 1
    python3 "$VM_SCRIPTS/qmp-screendump.py" "$qmp" "$EVIDENCE/screen-$3.ppm" \
        >>"$GATE_LOG" 2>&1 || fail "VM $3: screendump failed"
    if ! report=$(python3 "$VM_SCRIPTS/screen-check.py" "$EVIDENCE/screen-$3.ppm" 2>&1); then
        fail "VM $3: the screen is blank ($report)"
    fi
    log "VM $3 screen awake: $report"
}

# The pointer must land where the controller asked, within a few pixels (the
# host moves the real cursor, so a small rounding difference is expected).
MOUSE_TOLERANCE=4
check_mouse() {
    local log="$1" want_x="$2" want_y="$3" pos got got_y dx dy
    pos=$(awk '
        { for (i = 1; i <= NF; i++) {
            if ($i ~ /^x:/) { sub(/^x:/, "", $i); x = $i }
            if ($i ~ /^y:/) { sub(/^y:/, "", $i); y = $i }
        } }
        END { print x, y }' "$log" 2>/dev/null)
    read -r got got_y <<<"$pos"
    case "$got:$got_y" in
        [0-9]*:[0-9]*) ;;
        *) fail "no pointer position in $log: $(tr '\n' ' ' <"$log")" ;;
    esac
    dx=$(( got - want_x )); [ "$dx" -lt 0 ] && dx=$(( -dx ))
    dy=$(( got_y - want_y )); [ "$dy" -lt 0 ] && dy=$(( -dy ))
    if [ "$dx" -gt "$MOUSE_TOLERANCE" ] || [ "$dy" -gt "$MOUSE_TOLERANCE" ]; then
        fail "pointer at ($got,$got_y), expected ($want_x,$want_y) within ${MOUSE_TOLERANCE}px"
    fi
    log "pointer at ($got,$got_y) matches the requested move ($want_x,$want_y)"
}

SSH_OPTS="-o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o ConnectTimeout=10"
ssh_a() { sshpass -p spaced ssh -p "$A_SSH_PORT" $SSH_OPTS root@127.0.0.1 "$1"; }
ssh_b() { sshpass -p spaced ssh -p "$B_SSH_PORT" $SSH_OPTS root@127.0.0.1 "$1"; }
push_to_a() { sshpass -p spaced scp -P "$A_SSH_PORT" $SSH_OPTS "$@"; }
push_to_b() { sshpass -p spaced scp -P "$B_SSH_PORT" $SSH_OPTS "$@"; }
pull_from_a() { sshpass -p spaced scp -P "$A_SSH_PORT" $SSH_OPTS "root@127.0.0.1:$1" "$2"; }
pull_from_b() { sshpass -p spaced scp -P "$B_SSH_PORT" $SSH_OPTS "root@127.0.0.1:$1" "$2"; }

# ---------------------------------------------------------------- preflight
log "rd13 two-VM gate starting"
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
log "building rhydesk and rhydeskd (release)"
if ! (cd "$REPO_ROOT" && CARGO_TARGET_DIR="$CARGO_TARGET_DIR" cargo build --release --bin rhydesk --bin rhydeskd) \
        >>"$EVIDENCE/build.log" 2>&1; then
    tail -5 "$EVIDENCE/build.log"
    fail "cargo build failed (see build/two-vm-gate/build.log)"
fi
[ -x "$RHYDESK_BIN" ] && [ -x "$RHYDESKD_BIN" ] || fail "release binaries missing after build"
log "binaries: $RHYDESK_BIN, $RHYDESKD_BIN"

# ---------------------------------------------------------------- VM disks
mkdir -p "$WORKDIR" || fail "cannot create $WORKDIR"
qemu-img create -f qcow2 "$WORKDIR/disk-a.qcow2" "$DISK_SIZE" >>"$GATE_LOG" 2>&1 || fail "disk-a create failed"
qemu-img create -f qcow2 "$WORKDIR/disk-b.qcow2" "$DISK_SIZE" >>"$GATE_LOG" 2>&1 || fail "disk-b create failed"

# ---------------------------------------------------------------- launch VMs
# A is the LAN listener; B connects to it. Start A first and confirm its QMP is
# up so B's socket netdev connects to a live listener on the first try.
qemu-system-x86_64 -enable-kvm -cpu host -m "$VM_RAM_MB" -smp "$VM_CPUS" \
    -vga std -display none -boot order=d -cdrom "$ISO" \
    -drive file="$WORKDIR/disk-a.qcow2",if=virtio \
    -netdev user,id=wan,hostfwd=tcp:127.0.0.1:$A_SSH_PORT-:22 \
    -device virtio-net-pci,netdev=wan \
    -netdev socket,id=lan,listen=127.0.0.1:$LAN_LISTEN_PORT \
    -device virtio-net-pci,netdev=lan,mac=52:54:00:13:00:0a \
    -qmp unix:$WORKDIR/qmp-a.sock,server,nowait \
    -serial file:$WORKDIR/serial-a.log \
    >>"$WORKDIR/qemu-a.log" 2>&1 &
A_QEMU_PID=$!
log "VM A launched (pid $A_QEMU_PID, SSH :$A_SSH_PORT, LAN listen :$LAN_LISTEN_PORT)"

wait_vm_up() {
    local qmp="$1" probe="$2" name="$3" _
    for _ in $(seq 1 90); do
        [ -S "$qmp" ] && break
        sleep 1
    done
    [ -S "$qmp" ] || { log "VM $name: QMP socket never appeared"; return 1; }
    python3 "$VM_SCRIPTS/qmp-screendump.py" "$qmp" "$probe" >>"$GATE_LOG" 2>&1 || {
        log "VM $name: QMP not responsive"; return 1; }
    return 0
}
wait_vm_up "$WORKDIR/qmp-a.sock" "$WORKDIR/probe-a.ppm" "A" || fail "VM A did not come up"
log "VM A QMP up"

qemu-system-x86_64 -enable-kvm -cpu host -m "$VM_RAM_MB" -smp "$VM_CPUS" \
    -vga std -display none -boot order=d -cdrom "$ISO" \
    -drive file="$WORKDIR/disk-b.qcow2",if=virtio \
    -netdev user,id=wan,hostfwd=tcp:127.0.0.1:$B_SSH_PORT-:22 \
    -device virtio-net-pci,netdev=wan \
    -netdev socket,id=lan,connect=127.0.0.1:$LAN_LISTEN_PORT \
    -device virtio-net-pci,netdev=lan,mac=52:54:00:13:00:0b \
    -qmp unix:$WORKDIR/qmp-b.sock,server,nowait \
    -serial file:$WORKDIR/serial-b.log \
    >>"$WORKDIR/qemu-b.log" 2>&1 &
B_QEMU_PID=$!
log "VM B launched (pid $B_QEMU_PID, SSH :$B_SSH_PORT, LAN connect :$LAN_LISTEN_PORT)"
wait_vm_up "$WORKDIR/qmp-b.sock" "$WORKDIR/probe-b.ppm" "B" || fail "VM B did not come up"
log "VM B QMP up"

wait_ssh() {
    local port="$1" name="$2" _
    for _ in $(seq 1 180); do
        if sshpass -p spaced ssh -p "$port" $SSH_OPTS root@127.0.0.1 true >/dev/null 2>&1; then
            return 0
        fi
        sleep 1
    done
    log "VM $name: SSH never came up"
    return 1
}
wait_ssh "$A_SSH_PORT" "A" || fail "VM A SSH timeout"
log "VM A SSH up"
wait_ssh "$B_SSH_PORT" "B" || fail "VM B SSH timeout"
log "VM B SSH up"

wait_desktop() {
    local sshfn="$1" name="$2" _
    for _ in $(seq 1 180); do
        if "$sshfn" 'pgrep -x mate-panel >/dev/null 2>&1'; then
            return 0
        fi
        sleep 1
    done
    log "VM $name: MATE desktop never came up"
    return 1
}
wait_desktop ssh_a "A" || fail "VM A desktop timeout"
wait_desktop ssh_b "B" || fail "VM B desktop timeout"
log "both desktops up"

# ---------------------------------------------------------------- guest setup
copy_and_setup() {
    local sshfn="$1" pushfn="$2" ip="$3" name="$4" logname="$5"
    "$pushfn" "$RHYDESK_BIN" "$RHYDESKD_BIN" "$VM_SCRIPTS/guest-setup.sh" "$VM_SCRIPTS/guest-pcap.py" \
        root@127.0.0.1:/tmp/ >>"$GATE_LOG" 2>&1 || fail "VM $name: copying files failed"
    if ! "$sshfn" "bash /tmp/guest-setup.sh $ip" >"$EVIDENCE/$logname" 2>&1; then
        tail -8 "$EVIDENCE/$logname"
        fail "VM $name: guest setup failed (see $logname)"
    fi
    log "VM $name guest setup ok"
}
copy_and_setup ssh_a push_to_a "$A_IP" "A" "setup-a.log"
copy_and_setup ssh_b push_to_b "$B_IP" "B" "setup-b.log"
wake_screen ssh_a "$WORKDIR/qmp-a.sock" A
wake_screen ssh_b "$WORKDIR/qmp-b.sock" B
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
LAN_IF_B=$(ssh_b 'cat /tmp/rd13-lan-if 2>/dev/null')
[ -n "$LAN_IF_B" ] || fail "VM B did not record its LAN interface"
ssh_b 'rm -f /tmp/rd13-lan.pcap /tmp/cap.pid /tmp/cap.log' >/dev/null 2>&1
ssh_b "setsid python3 /tmp/guest-pcap.py $LAN_IF_B /tmp/rd13-lan.pcap 0 /tmp/cap.pid </dev/null >/tmp/cap.log 2>&1 &" >/dev/null 2>&1
for _ in $(seq 1 20); do
    ssh_b '[ -f /tmp/cap.pid ]' >/dev/null 2>&1 && break
    sleep 0.5
done
ssh_b '[ -f /tmp/cap.pid ]' >/dev/null 2>&1 || fail "pcap capture did not start on VM B"
log "pcap capturing on VM B interface $LAN_IF_B"

# ---------------------------------------------------------------- round 1
# B shares by words; A pairs and controls B.
# The host reads its consent answer only after a claim arrives, so the answer
# is a file (readable whenever the claim comes) rather than a pipe that would
# already be closed and read as a denial.
ssh_b 'rm -f /tmp/rd-share.log; printf "y\n" >/tmp/rd-share-answer' >/dev/null 2>&1
ssh_b "setsid rhydesk share --words --name $B_NAME --timeout 120 </tmp/rd-share-answer >/tmp/rd-share.log 2>&1 &" >/dev/null 2>&1
WORDS=""
for _ in $(seq 1 60); do
    WORDS=$(ssh_b 'sed -n "s/^words: //p" /tmp/rd-share.log 2>/dev/null | head -1')
    [ -n "$WORDS" ] && break
    sleep 1
done
[ -n "$WORDS" ] || { ssh_b 'cat /tmp/rd-share.log' >>"$GATE_LOG" 2>&1; fail "VM B produced no share words"; }
log "round 1: B sharing by words"

ssh_a "rhydesk add --words '$WORDS' --host $B_IP:$SHARE_PORT --name $A_NAME" \
    >"$EVIDENCE/pair-round1-a.log" 2>&1 || { tail -4 "$EVIDENCE/pair-round1-a.log"; fail "round 1: A could not pair with B"; }
grep -q "paired with" "$EVIDENCE/pair-round1-a.log" || fail "round 1: pairing not confirmed"
ssh_b 'cat /tmp/rd-share.log' >"$EVIDENCE/pair-round1-b.log" 2>&1
grep -q "approved" "$EVIDENCE/pair-round1-b.log" || fail "round 1: B did not approve A"
ssh_b "pkill -x rhydesk 2>/dev/null; true" >/dev/null 2>&1
log "round 1: A paired with B (words)"

# A controls B: re-focus B's terminal, then drive mouse + typing, save a frame.
ssh_b 'export DISPLAY=:0 XAUTHORITY=/home/user/.Xauthority; xdotool windowactivate --sync "$(cat /tmp/rd13-win-id)" 2>/dev/null; true' >/dev/null 2>&1
ssh_b 'rm -f /tmp/rd13-a-controls-b' >/dev/null 2>&1
(
    sleep 3
    echo ':move 640 400'
    sleep 2
    echo ':send touch /tmp/rd13-a-controls-b'
    sleep 2
    echo ':quit'
) | ssh_a "rhydesk connect $B_NAME --save-frame /tmp/rd13-frame-a-on-b.ppm" \
    >"$EVIDENCE/control-round1-a.log" 2>&1 || { tail -4 "$EVIDENCE/control-round1-a.log"; fail "round 1: connect failed"; }
grep -q "connected to" "$EVIDENCE/control-round1-a.log" || fail "round 1: not connected"
grep -q "session ended" "$EVIDENCE/control-round1-a.log" || fail "round 1: session did not end cleanly"
log "round 1: A controlled B ($(grep -c '^frame ' "$EVIDENCE/control-round1-a.log") frames)"

pull_from_a /tmp/rd13-frame-a-on-b.ppm "$EVIDENCE/frame-a-on-b.ppm" >/dev/null 2>&1 || fail "round 1: could not pull the saved frame"
[ -s "$EVIDENCE/frame-a-on-b.ppm" ] || fail "round 1: saved frame is empty"

ssh_b 'export DISPLAY=:0 XAUTHORITY=/home/user/.Xauthority; xdotool getmouselocation 2>/dev/null' >"$EVIDENCE/mouse-on-b.log" 2>&1
check_mouse "$EVIDENCE/mouse-on-b.log" 640 400

# Where the typed keys would land, plus the screen after the session: a missing
# marker has to be told apart from a focus that moved somewhere else.
ssh_b 'export DISPLAY=:0 XAUTHORITY=/home/user/.Xauthority
    echo "active=$(xdotool getactivewindow 2>/dev/null)"
    echo "want=$(cat /tmp/rd13-win-id 2>/dev/null)"
    wmctrl -l -p 2>/dev/null' >"$EVIDENCE/focus-on-b.log" 2>&1
python3 "$VM_SCRIPTS/qmp-screendump.py" "$WORKDIR/qmp-b.sock" "$EVIDENCE/qmp-b.ppm" >>"$GATE_LOG" 2>&1 || fail "round 1: QMP screendump of B failed"
[ -s "$EVIDENCE/qmp-b.ppm" ] || fail "round 1: B screendump is empty"
ssh_b '[ -f /tmp/rd13-a-controls-b ]' >/dev/null 2>&1 || { cat "$EVIDENCE/focus-on-b.log"; fail "round 1: typed marker missing on B"; }
log "round 1: B received mouse + typing"

python3 "$VM_SCRIPTS/ssim.py" "$EVIDENCE/frame-a-on-b.ppm" "$EVIDENCE/qmp-b.ppm" --min "$SSIM_MIN" \
    >"$EVIDENCE/ssim-round1.log" 2>&1 || { cat "$EVIDENCE/ssim-round1.log"; fail "round 1: frame fidelity below $SSIM_MIN"; }
log "round 1: $(cat "$EVIDENCE/ssim-round1.log")"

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

ssh_a 'export DISPLAY=:0 XAUTHORITY=/home/user/.Xauthority; xdotool windowactivate --sync "$(cat /tmp/rd13-win-id)" 2>/dev/null; true' >/dev/null 2>&1
ssh_a 'rm -f /tmp/rd13-b-controls-a' >/dev/null 2>&1
(
    sleep 3
    echo ':move 320 240'
    sleep 2
    echo ':send touch /tmp/rd13-b-controls-a'
    sleep 2
    echo ':quit'
) | ssh_b "rhydesk connect $A_NAME --save-frame /tmp/rd13-frame-b-on-a.ppm" \
    >"$EVIDENCE/control-round2-b.log" 2>&1 || { tail -4 "$EVIDENCE/control-round2-b.log"; fail "round 2: connect failed"; }
grep -q "connected to" "$EVIDENCE/control-round2-b.log" || fail "round 2: not connected"
grep -q "session ended" "$EVIDENCE/control-round2-b.log" || fail "round 2: session did not end cleanly"
log "round 2: B controlled A ($(grep -c '^frame ' "$EVIDENCE/control-round2-b.log") frames)"

pull_from_b /tmp/rd13-frame-b-on-a.ppm "$EVIDENCE/frame-b-on-a.ppm" >/dev/null 2>&1 || fail "round 2: could not pull the saved frame"
[ -s "$EVIDENCE/frame-b-on-a.ppm" ] || fail "round 2: saved frame is empty"

ssh_a 'export DISPLAY=:0 XAUTHORITY=/home/user/.Xauthority; xdotool getmouselocation 2>/dev/null' >"$EVIDENCE/mouse-on-a.log" 2>&1
check_mouse "$EVIDENCE/mouse-on-a.log" 320 240

ssh_a 'export DISPLAY=:0 XAUTHORITY=/home/user/.Xauthority
    echo "active=$(xdotool getactivewindow 2>/dev/null)"
    echo "want=$(cat /tmp/rd13-win-id 2>/dev/null)"
    wmctrl -l -p 2>/dev/null' >"$EVIDENCE/focus-on-a.log" 2>&1
python3 "$VM_SCRIPTS/qmp-screendump.py" "$WORKDIR/qmp-a.sock" "$EVIDENCE/qmp-a.ppm" >>"$GATE_LOG" 2>&1 || fail "round 2: QMP screendump of A failed"
[ -s "$EVIDENCE/qmp-a.ppm" ] || fail "round 2: A screendump is empty"
ssh_a '[ -f /tmp/rd13-b-controls-a ]' >/dev/null 2>&1 || { cat "$EVIDENCE/focus-on-a.log"; fail "round 2: typed marker missing on A"; }
log "round 2: A received mouse + typing"

python3 "$VM_SCRIPTS/ssim.py" "$EVIDENCE/frame-b-on-a.ppm" "$EVIDENCE/qmp-a.ppm" --min "$SSIM_MIN" \
    >"$EVIDENCE/ssim-round2.log" 2>&1 || { cat "$EVIDENCE/ssim-round2.log"; fail "round 2: frame fidelity below $SSIM_MIN"; }
log "round 2: $(cat "$EVIDENCE/ssim-round2.log")"

# ---------------------------------------------------------------- pcap check
CAP_PID=$(ssh_b 'cat /tmp/cap.pid 2>/dev/null')
if [ -n "$CAP_PID" ]; then
    ssh_b "kill '$CAP_PID' 2>/dev/null; true" >/dev/null 2>&1
    for _ in $(seq 1 20); do
        ssh_b "kill -0 '$CAP_PID' 2>/dev/null" >/dev/null 2>&1 || break
        sleep 0.5
    done
fi
pull_from_b /tmp/rd13-lan.pcap "$EVIDENCE/lan.pcap" >/dev/null 2>&1 || fail "could not pull the LAN pcap"
python3 "$VM_SCRIPTS/pcap-check.py" "$EVIDENCE/lan.pcap" --ips "$A_IP" "$B_IP" \
    >"$EVIDENCE/pcap-check.log" 2>&1 || { cat "$EVIDENCE/pcap-check.log"; fail "LAN pcap rules violated"; }
log "pcap: $(head -1 "$EVIDENCE/pcap-check.log")"

# ---------------------------------------------------------------- PASS
{
    echo "rd13 two-VM gate PASS"
    echo "date: $(date -Is)"
    echo "ISO: $ISO"
    echo "VM A: $A_IP (SSH :$A_SSH_PORT), VM B: $B_IP (SSH :$B_SSH_PORT)"
    echo "round 1: A paired with B by words and controlled B"
    echo "round 2: B paired with A by QR and controlled A"
    echo "frame fidelity: $(cat "$EVIDENCE/ssim-round1.log") / $(cat "$EVIDENCE/ssim-round2.log")"
    echo "isolation: no default route, internet unreachable on both VMs"
    echo "LAN pcap: $(head -1 "$EVIDENCE/pcap-check.log")"
} >"$EVIDENCE/PASS"
log "ALL CHECKS PASSED — PASS written to build/two-vm-gate/PASS"
exit 0