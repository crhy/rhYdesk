#!/bin/bash
# startup-gate.rd34.sh (task rd34): the sign-in startup toggle proven on a
# real Spaced Linux VM. Boots one Spaced 12.26.1 VM, installs the freshly
# built .deb, proves the package's session autostart entry with the proven
# rd30 guest setup, then runs the rhydesk-ffi startup probe
# (crates/rhydesk-ffi/examples/startup-probe.rs) through the real FFI calls
# on the real XDG directories: first run records the default-on preference,
# disabling leaves the Hidden=true user override, enabling deletes it again,
# and every step is read back before it counts. Exit 0 only when every check
# passes; the evidence lives in build/installed-acceptance/rd34-startup-<date>/.
#
# The VM boots the ISO's own kernel/initrd directly (the CD/GRUB live boot
# intermittently lands in a console session with no reachable sshd on this
# host), exactly like the android mode of scripts/installed-app-acceptance.
#
# Environment: RHYDESK_VM_ISO, RHYDESK_VM_WORKDIR (default /media/rhy/data/vm-golden/runs).
# The golden image (scripts/vm/golden.sh) stores one installed system per ISO
# version: the first run boots live and builds it, later runs boot its overlay.
#
# Usage: bash scripts/vm/startup-gate.rd34.sh
set -u

REPO_ROOT=$(cd "$(dirname "$0")/../.." && pwd)
VM_SCRIPTS="$REPO_ROOT/scripts/vm"
WORKBASE="${RHYDESK_VM_WORKDIR:-/media/rhy/data/vm-golden/runs}"
SSH_PORT=2265
VM_RAM_MB=2048
VM_CPUS=2
DISK_SIZE=8G
GOLDEN="$REPO_ROOT/scripts/vm/golden.sh"

SSH_OPTS="-o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o ConnectTimeout=10 -o ServerAliveInterval=5 -o ServerAliveCountMax=3"

wd="$WORKBASE/rd34-startup"
ev="$REPO_ROOT/build/installed-acceptance/rd34-startup-$(date +%F)"
RUN_LOG="$wd/run.log"

log() { echo "[startup-gate] $*"; }
fail() { log "FAIL: $*"; exit 1; }

ssh_vm() { sshpass -p spaced ssh -p "$SSH_PORT" $SSH_OPTS root@127.0.0.1 "$@"; }
push_vm() { sshpass -p spaced scp -P "$SSH_PORT" $SSH_OPTS "$@"; }

resolve_iso() {
    local candidate
    for candidate in \
        "${RHYDESK_VM_ISO:-}" \
        "/media/rhy/data/spaced-r12-wt/build/iso/spaced-linux-12.26.1-amd64.iso" \
        "/media/rhy/data/spaced-454-wt/build/cache/published-isos/v12.26.1/spaced-linux-12.26.1-amd64.iso"; do
        [ -n "$candidate" ] && [ -f "$candidate" ] && { ISO="$candidate"; return 0; }
    done
    fail "no Spaced 12.26.1 amd64 ISO found (set RHYDESK_VM_ISO)"
}

workspace_version() {
    sed -n 's/^version = "\(.*\)"$/\1/p' "$REPO_ROOT/Cargo.toml" | head -1
}

boot_vm_kernel() {  # boot_vm_kernel disk qmp workdir kernel initrd append
    local disk=$1 qmp=$2 wdir=$3 kernel=$4 initrd=$5 append=$6
    qemu-system-x86_64 -enable-kvm -cpu host -m "$VM_RAM_MB" -smp "$VM_CPUS" \
        -vga std -display none \
        -cdrom "$ISO" \
        -kernel "$kernel" -initrd "$initrd" -append "$append" \
        -drive file="$disk",if=virtio \
        -netdev user,id=wan,hostfwd=tcp:127.0.0.1:$SSH_PORT-:22 \
        -device virtio-net-pci,netdev=wan \
        -qmp unix:"$qmp",server,nowait \
        -serial file:"$wdir/serial-H.log" \
        >>"$wdir/qemu-H.log" 2>&1 &
    QEMU_PID=$!
    log "VM H launched (pid $QEMU_PID, direct kernel boot)"
}

boot_vm_disk() {  # boot_vm_disk disk qmp workdir: boot the installed golden disk
    local disk=$1 qmp=$2 wdir=$3
    qemu-system-x86_64 -enable-kvm -cpu host -m "$VM_RAM_MB" -smp "$VM_CPUS" \
        -vga std -display none -boot order=c \
        -drive file="$disk",if=virtio \
        -netdev user,id=wan,hostfwd=tcp:127.0.0.1:$SSH_PORT-:22 \
        -device virtio-net-pci,netdev=wan \
        -qmp unix:"$qmp",server,nowait \
        -serial file:"$wdir/serial-H.log" \
        >>"$wdir/qemu-H.log" 2>&1 &
    QEMU_PID=$!
    log "VM H launched (pid $QEMU_PID, golden disk boot)"
}

wait_ssh() {
    local _
    for _ in $(seq 1 180); do
        sshpass -p spaced ssh -p "$SSH_PORT" $SSH_OPTS root@127.0.0.1 true >/dev/null 2>&1 && return 0
        sleep 1
    done
    log "VM H: SSH never came up"
    return 1
}

wait_desktop() {
    local _
    for _ in $(seq 1 180); do
        ssh_vm 'pgrep -x mate-panel' >/dev/null 2>&1 && return 0
        sleep 1
    done
    log "VM H: MATE desktop never came up"
    return 1
}

mkdir -p "$wd" "$ev" || fail "cannot create $wd or $ev"
rm -f "$wd/disk.qcow2" "$wd/qmp-h.sock" "$wd/serial-H.log" "$wd/probe-h.ppm"

resolve_iso
log "ISO: $ISO"

# Golden image (task xd4d): one per ISO version. When it exists the VM boots
# an overlay of it; when it does not, the VM boots live and the golden is
# built from that live system, then the gate continues on an overlay.
ISO_BASE=$(basename "$ISO")
GOLDEN_NAME="spaced-$(printf '%s' "$ISO_BASE" | sed -E 's/^spaced-linux-([0-9.]+)-amd64\.iso$/\1/')"
GOLDEN_DISK=$(bash "$GOLDEN" get "$GOLDEN_NAME" 2>/dev/null || true)

if [ -n "$GOLDEN_DISK" ]; then
    log "golden image $GOLDEN_NAME found; VM H boots an overlay of it"
    bash "$GOLDEN" overlay "$GOLDEN_NAME" "$wd/disk.qcow2" >/dev/null || fail "overlay creation failed"
    boot_vm_disk "$wd/disk.qcow2" "$wd/qmp-h.sock" "$wd"
    wait_ssh || fail "VM H never reached SSH on the golden overlay"
    wait_desktop || fail "VM H desktop timeout"
else
    log "no golden image for $ISO_BASE: booting live and building the golden"
    qemu-img create -f qcow2 "$wd/disk.qcow2" "$DISK_SIZE" >>"$RUN_LOG" 2>&1 || fail "disk create failed"

    # The live kernel and initrd straight from the ISO.
    local_kdir="$wd/live"
    rm -rf "$local_kdir"; mkdir -p "$local_kdir"
    7z x -y "$ISO" "live/vmlinuz-*" "live/initrd.img-*" -o"$wd" >>"$RUN_LOG" 2>&1 ||
        fail "could not extract the live kernel from the ISO"
    vmlinuz=$(ls "$local_kdir"/vmlinuz-* 2>/dev/null | head -1)
    initrd=$(ls "$local_kdir"/initrd.img-* 2>/dev/null | head -1)
    [ -n "$vmlinuz" ] && [ -n "$initrd" ] || fail "no live kernel/initrd in the ISO"
    kappend="boot=live components loglevel=7 username=user hostname=spaced console=ttyS0,115200 vt.global_cursor_default=0"

    H_booted=""
    for attempt in 1 2 3; do
        rm -f "$wd/qmp-h.sock"
        boot_vm_kernel "$wd/disk.qcow2" "$wd/qmp-h.sock" "$wd" "$vmlinuz" "$initrd" "$kappend"
        if wait_ssh; then
            H_booted=1
            break
        fi
        log "VM H: boot attempt $attempt never reached SSH, rebooting"
        kill "$QEMU_PID" 2>/dev/null
        sleep 2
    done
    [ -n "$H_booted" ] || fail "VM H never reached SSH after 3 boots"
    wait_desktop || fail "VM H desktop timeout"

    # Build the golden from this live system: install the live root onto the
    # (otherwise unused) disk, stop the VM, save. The gate then continues on
    # an overlay of the golden, like every later run.
    log "building the golden image $GOLDEN_NAME"
    push_vm "$VM_SCRIPTS/spaced-golden-install.sh" root@127.0.0.1:/tmp/ >>"$RUN_LOG" 2>&1 ||
        fail "copying the golden installer failed"
    ssh_vm 'bash /tmp/spaced-golden-install.sh /dev/vda' >"$ev/golden-build.log" 2>&1 || {
        tail -8 "$ev/golden-build.log"; fail "golden build failed"; }
    ssh_vm sync >/dev/null 2>&1 || true
    kill "$QEMU_PID" 2>/dev/null
    sleep 2
    GOLDEN_ISO="$ISO" GOLDEN_STAGE=installed \
        GOLDEN_QEMU_OPTS="ram=${VM_RAM_MB} smp=${VM_CPUS} disk=${DISK_SIZE}" \
        bash "$GOLDEN" save "$GOLDEN_NAME" "$wd/disk.qcow2" || fail "saving the golden failed"
    rm -f "$wd/disk.qcow2"
    bash "$GOLDEN" overlay "$GOLDEN_NAME" "$wd/disk.qcow2" >/dev/null || fail "overlay creation failed"
    boot_vm_disk "$wd/disk.qcow2" "$wd/qmp-h.sock" "$wd"
    wait_ssh || fail "VM H never reached SSH on the golden overlay"
    wait_desktop || fail "VM H desktop timeout"
fi

version=$(workspace_version)
deb_base="rhydesk_${version}_amd64.deb"
deb_path="$REPO_ROOT/build/release/$deb_base"
probe_path="$REPO_ROOT/target/release/examples/startup-probe"
[ -f "$deb_path" ] || fail "no $deb_base in build/release; run scripts/package-linux.sh first"
[ -x "$probe_path" ] || fail "no startup-probe binary; run: cargo build --release -p rhydesk-ffi --example startup-probe"

push_vm "$deb_path" "$VM_SCRIPTS/guest-package-setup.rd30.sh" "$VM_SCRIPTS/xwin-list.py" "$probe_path" root@127.0.0.1:/tmp/ >>"$RUN_LOG" 2>&1 || fail "copy failed"
ssh_vm "chmod +x /tmp/startup-probe" >/dev/null 2>&1 || fail "probe chmod failed"

# The proven rd30 guest setup: installs the .deb, hashes the placement, and
# proves the sysvinit service and the session autostart entry on this package.
# It runs detached inside the guest so it outlives any SSH session; the poll is
# bounded by wall clock and fails fast on FATAL:, like the android mode does.
ssh_vm "rm -f /tmp/setup-rd30.log; setsid nohup bash /tmp/guest-package-setup.rd30.sh none /tmp/$deb_base </dev/null >/tmp/setup-rd30.log 2>&1 &" >/dev/null 2>&1 ||
    fail "could not start the guest setup"
log "guest setup running; waiting for it to complete"
setup_out="" setup_done="" setup_deadline=$(( $(date +%s) + 480 ))
while [ "$(date +%s)" -lt "$setup_deadline" ]; do
    setup_out=$(ssh_vm "cat /tmp/setup-rd30.log 2>/dev/null") || setup_out=""
    grep -q "guest package setup complete" <<<"$setup_out" && { setup_done=1; break; }
    grep -q "FATAL:" <<<"$setup_out" && break
    sleep 5
done
printf '%s\n' "$setup_out" >"$ev/guest-package-setup.log"
if [ -z "$setup_done" ]; then
    tail -8 "$ev/guest-package-setup.log"
    tail -20 "$wd/serial-H.log" >>"$RUN_LOG" 2>&1
    fail "the guest setup did not finish in 8 minutes"
fi
log "guest setup complete"

# The rd34 proof: the real FFI toggle on the real XDG directories.
ssh_vm "/tmp/startup-probe" >"$ev/startup-probe.log" 2>&1
probe_rc=$?
cat "$ev/startup-probe.log"
[ "$probe_rc" = 0 ] || fail "the startup probe failed (rc=$probe_rc)"

sha256sum "$deb_path" >"$ev/artifact-sha256.txt"
log "PASS: the sign-in startup toggle is proven on a Spaced Linux VM; evidence in $ev"

kill "$QEMU_PID" 2>/dev/null
exit 0