#!/bin/bash
# start-windows-vm.sh (task rd47): boot the Windows 11 Enterprise Evaluation
# VM that is the rhYdesk host under test, and wait until the gate can log in
# over SSH.
#
# The VM runs on bigboy's KVM with SeaBIOS (the evaluation media installs to
# MBR), a swtpm TPM 2.0 over a unix socket (built from source under
# /media/rhy/data, no root needed), an autounattend.xml on a FAT12 seed
# floppy (make-autounattend.sh + make-seed-image.py) and two Intel e1000e
# NICs whose drivers ship with Windows: one on slirp for SSH and the Android
# emulator's desk port (hostfwd), one on the private socket-netdev LAN shared
# with the Spaced VM. The answer file's first-logon script installs OpenSSH
# Server over the slirp WAN and signals the serial line, so on a fresh disk
# this script waits for RD47_WINDOWS_READY, then for RD47_SSHD_UP, then for
# sshd itself; a disk that already holds an installed Windows skips the
# markers and waits for sshd directly. The VM boots order=cd, so the
# post-install reboots continue from the disk and never re-enter winpe.
#
# Idempotent: a live VM is reused; the disk survives a re-run. Env:
# RHYDESK_WIN_WORKDIR (default /media/rhy/data/vm-golden/runs/win-gate),
# RHYDESK_WIN_BOOT_DISK (disk to boot; default $WORKDIR/disk-win.qcow2),
# RHYDESK_WIN_DISK_INSTALLED (1 = skip the first-logon marker wait),
# RHYDESK_WIN_BOOT_ORDER (cd|c, default cd),
# RHYDESK_WIN_TPM_STATE (swtpm state dir; default $WORKDIR/swtpm-tpm),
# RHYDESK_WIN_VARS_FILE (UEFI variable store; empty = SeaBIOS),
# RHYDESK_WIN_ISO, RHYDESK_WIN_SSH_PORT (default 2280),
# RHYDESK_WIN_LAN_PORT (default 24445), KEEP_RUNNING=1 leaves the VM up.
set -u

REPO_ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
VM_WINDOWS="$REPO_ROOT/scripts/vm/windows"
WORKDIR="${RHYDESK_WIN_WORKDIR:-/media/rhy/data/vm-golden/runs/win-gate}"
BOOT_DISK="${RHYDESK_WIN_BOOT_DISK:-$WORKDIR/disk-win.qcow2}"
BOOT_ORDER="${RHYDESK_WIN_BOOT_ORDER:-cd}"
TPM_STATE="${RHYDESK_WIN_TPM_STATE:-$WORKDIR/swtpm-tpm}"
VARS_FILE="${RHYDESK_WIN_VARS_FILE:-}"
OVMF_CODE="${RHYDESK_WIN_OVMF_CODE:-/usr/share/OVMF/OVMF_CODE_4M.fd}"
WIN_ISO="${RHYDESK_WIN_ISO:-/media/rhy/data/rhYdesk-vms/windows/win11-enterprise-eval-enus.iso}"
SWTPM="${RHYDESK_SWTPM:-/media/rhy/data/rhYdesk-vms/windows/swtpm-install/bin/swtpm}"
SSH_PORT="${RHYDESK_WIN_SSH_PORT:-2280}"
LAN_PORT="${RHYDESK_WIN_LAN_PORT:-24445}"
VM_RAM_MB="${RHYDESK_WIN_RAM:-6144}"
DISK_SIZE="${RHYDESK_WIN_DISK:-40G}"

log() { printf '%s %s\n' "$(date +%H:%M:%S)" "$*"; }
die() { log "FATAL: $*"; exit 1; }

[ -f "$WIN_ISO" ] || die "no Windows evaluation ISO at $WIN_ISO"
[ -x "$SWTPM" ] || die "no swtpm at $SWTPM"
mkdir -p "$WORKDIR" || die "cannot create $WORKDIR"

# Reuse a live VM when one is already running.
if [ -f "$WORKDIR/qemu-win.pid" ] && kill -0 "$(cat "$WORKDIR/qemu-win.pid")" 2>/dev/null; then
    log "Windows VM already running (pid $(cat "$WORKDIR/qemu-win.pid"))"
    exit 0
fi

# The seed floppy: the answer file the installer finds on removable media,
# plus the first-logon script the answer file calls (the SMI rejects the
# OpenSSH chain as an answer-file value; see make-autounattend.sh).
UNATTEND="$WORKDIR/autounattend.xml"
FIRSTLOGON="$WORKDIR/rd47set.cmd"
SEED="$WORKDIR/seed.img"
bash "$VM_WINDOWS/make-autounattend.sh" "$UNATTEND" "$FIRSTLOGON" >/dev/null || die "autounattend generation failed"
python3 "$VM_WINDOWS/make-seed-image.py" "$UNATTEND" "$SEED" "$FIRSTLOGON" >/dev/null || die "seed image generation failed"
log "seed floppy: $SEED"

# The TPM: QEMU's "tpmdev emulator" backend speaks the swtpm control protocol
# over its chardev and receives the data channel as a passed file descriptor
# (CMD_SET_DATAFD), so swtpm runs with a ctrl socket only -- no --server --
# and the chardev below points at that ctrl socket. A stale socket from a
# previous run would confuse QEMU, so any leftover state is removed first.
# A stale swtpm from a previous run keeps its state dir and pid; kill it so the
# new one binds cleanly.
if [ -f "$WORKDIR/swtpm.pid" ] && kill -0 "$(cat "$WORKDIR/swtpm.pid")" 2>/dev/null; then
    kill "$(cat "$WORKDIR/swtpm.pid")" 2>/dev/null || true
    sleep 0.5
fi
rm -f "$WORKDIR/swtpm-ctrl.sock"
# An external TPM state (the run's own copy of the saved golden state) keeps
# its content; only the workdir default starts empty.
if [ "$TPM_STATE" = "$WORKDIR/swtpm-tpm" ]; then
    rm -rf "$TPM_STATE"
fi
mkdir -p "$TPM_STATE"
"$SWTPM" socket --tpm2 \
    --tpmstate "dir=$TPM_STATE" \
    --ctrl "type=unixio,path=$WORKDIR/swtpm-ctrl.sock" \
    --daemon --pid "file=$WORKDIR/swtpm.pid" --log "file=$WORKDIR/swtpm.log" \
    || die "swtpm failed to start (see $WORKDIR/swtpm.log)"
for _ in $(seq 1 40); do
    [ -S "$WORKDIR/swtpm-ctrl.sock" ] && break
    sleep 0.25
done
[ -S "$WORKDIR/swtpm-ctrl.sock" ] || die "swtpm socket never appeared"
log "swtpm TPM 2.0 listening on $WORKDIR/swtpm-ctrl.sock"

[ -f "$BOOT_DISK" ] || qemu-img create -f qcow2 "$BOOT_DISK" "$DISK_SIZE" >/dev/null \
    || die "qcow2 creation failed"
# A disk that already holds an installed Windows boots straight toward sshd;
# the first-logon markers below only fire on a fresh install's first logon,
# so a re-run against an installed disk skips that wait. An overlay of an
# installed base is small on its own, so the caller states its installed state.
DISK_INSTALLED="${RHYDESK_WIN_DISK_INSTALLED:-0}"
if [ "$DISK_INSTALLED" != 1 ] && [ "$(stat -c%s "$BOOT_DISK" 2>/dev/null || echo 0)" -gt 4194304 ]; then
    DISK_INSTALLED=1
    log "disk already holds an installed Windows; skipping the first-logon marker wait"
fi
rm -f "$WORKDIR/serial-win.log"

# SeaBIOS (the default) boots the evaluation media; the ahci controller and
# the e1000e NICs are covered by Windows' own drivers, so no virtio-win ISO
# is needed. order=cd boots the media first (a fresh install); order=c boots
# the installed disk first (a golden overlay), so the post-install reboots
# continue from the disk and never re-enter winpe. A saved UEFI variable store
# (RHYDESK_WIN_VARS_FILE) switches the run to OVMF firmware. QMP drives the
# screendumps, HMP is kept for sendkey debugging.
FIRMWARE_ARGS=()
if [ -n "$VARS_FILE" ]; then
    [ -f "$VARS_FILE" ] || die "UEFI variable store not found: $VARS_FILE"
    [ -f "$OVMF_CODE" ] || die "no OVMF firmware at $OVMF_CODE"
    FIRMWARE_ARGS=(-bios "$OVMF_CODE" -drive "if=pflash,format=raw,file=$VARS_FILE")
fi
qemu-system-x86_64 -enable-kvm -cpu host -m "$VM_RAM_MB" -smp 4 \
    -vga std -display none \
    -cdrom "$WIN_ISO" -boot "order=$BOOT_ORDER" \
    "${FIRMWARE_ARGS[@]}" \
    -drive file="$BOOT_DISK",format=qcow2,if=none,id=winroot \
    -device ich9-ahci,id=sata \
    -device ide-hd,bus=sata.0,drive=winroot \
    -drive file="$SEED",format=raw,if=floppy \
    -netdev user,id=wan,hostfwd=tcp:127.0.0.1:$SSH_PORT-:22,hostfwd=tcp:127.0.0.1:2281-:21001 \
    -device e1000e,netdev=wan \
    -netdev socket,id=lan,listen=127.0.0.1:$LAN_PORT \
    -device e1000e,netdev=lan,mac=52:54:00:47:00:0c \
    -chardev socket,id=chrtpm,path="$WORKDIR/swtpm-ctrl.sock" \
    -tpmdev emulator,id=tpm0,chardev=chrtpm \
    -device tpm-crb,tpmdev=tpm0 \
    -serial "file:$WORKDIR/serial-win.log" \
    -monitor "unix:$WORKDIR/hmp-win.sock,server,nowait" \
    -qmp "unix:$WORKDIR/qmp-win.sock,server,nowait" \
    -pidfile "$WORKDIR/qemu-win.pid" -daemonize \
    || die "QEMU failed to start"
log "Windows VM booting (pid $(cat "$WORKDIR/qemu-win.pid"), $VM_RAM_MB MB)"

# The answer file's first logon signals the serial line; wait for the two
# markers, then for sshd behind the hostfwd. An already-installed disk never
# re-runs the first-logon commands, so there the wait goes straight to sshd.
marker_wait() {  # marker seconds
    local _
    for _ in $(seq 1 "$2"); do
        grep -q "$1" "$WORKDIR/serial-win.log" 2>/dev/null && return 0
        sleep 1
    done
    return 1
}
if [ "$DISK_INSTALLED" -eq 0 ]; then
    if ! marker_wait RD47_WINDOWS_READY 2700; then
        log "no RD47_WINDOWS_READY on the serial line within 45 min; last screen:"
        python3 "$REPO_ROOT/scripts/vm/qmp-screendump.py" "$WORKDIR/qmp-win.sock" "$WORKDIR/screen-fail.ppm" 2>&1 || true
        tail -5 "$WORKDIR/serial-win.log" 2>/dev/null || true
        die "the Windows VM never reached its first logon"
    fi
    log "Windows desktop logged in (RD47_WINDOWS_READY)"
    if ! marker_wait RD47_SSHD_UP 900; then
        log "no RD47_SSHD_UP within 15 min; OpenSSH install log:"
        sshpass -p "Rd47-gate-Passw0rd" ssh -p "$SSH_PORT" -o StrictHostKeyChecking=no \
            -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o ConnectTimeout=10 \
            rd47@127.0.0.1 'cat C:/rd47/firstlogon.log 2>/dev/null' 2>&1 | tail -20 || true
        die "OpenSSH Server never came up"
    fi
    log "OpenSSH Server installed (RD47_SSHD_UP)"
fi

SSH_OPTS="-o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o ConnectTimeout=10"
for _ in $(seq 1 120); do
    sshpass -p "Rd47-gate-Passw0rd" ssh -p "$SSH_PORT" $SSH_OPTS rd47@127.0.0.1 'exit 0' >/dev/null 2>&1 && break
    sleep 2
done
sshpass -p "Rd47-gate-Passw0rd" ssh -p "$SSH_PORT" $SSH_OPTS rd47@127.0.0.1 'exit 0' >/dev/null 2>&1 \
    || die "ssh on 127.0.0.1:$SSH_PORT never answered (if the disk holds a partial install, delete $BOOT_DISK and re-run for a clean one)"
log "SSH is up: sshpass -p <password> ssh -p $SSH_PORT rd47@127.0.0.1"