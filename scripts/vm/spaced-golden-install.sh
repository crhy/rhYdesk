#!/bin/bash
# spaced-golden-install.sh (task xd4d): run INSIDE a booted Spaced live session
# (root, the virtio disk present, the ISO mounted at /run/live/medium). It
# installs the live system onto the disk so the disk boots on its own:
# partition + ext4, the merged live root copied over, kernel and initrd from
# the ISO, fstab, grub for SeaBIOS, and a clean shutdown. The guest is then
# started from an overlay of the saved golden image instead of a live boot.
# Exit 0 when the disk is installed and synced; the caller powers the guest off.
set -u

DISK=${1:-/dev/vda}
TARGET=/mnt/golden-target

log() { echo "[spaced-golden-install] $*"; }
die() { log "FATAL: $*"; exit 1; }

[ -b "$DISK" ] || die "no block device $DISK"
command -v sfdisk >/dev/null || die "sfdisk missing"
command -v tar >/dev/null || die "tar missing"

# One primary ext4 partition covering the disk (MBR, SeaBIOS boots it).
SECTORS=$(blockdev --getsz "$DISK")
[ -n "$SECTORS" ] || die "blockdev --getsz failed on $DISK"
printf 'label: dos\nstart=2048, size=%s, type=83\n' "$((SECTORS - 2048))" \
    | sfdisk --force "$DISK" >/dev/null || die "sfdisk failed"
PART="${DISK}1"
sleep 1
mkfs.ext4 -q -F "$PART" || die "mkfs failed on $PART"

mkdir -p "$TARGET"
mount "$PART" "$TARGET" || die "mount failed"

# The merged live root (squashfs lower + RAM upper) onto the partition.
# Members are named ./x..., so the excludes carry the ./ prefix.
tar -C / \
    --exclude=./run --exclude=./proc --exclude=./sys --exclude=./dev \
    --exclude=./tmp --exclude=./mnt --exclude=./media --exclude=./var/tmp \
    -cf - . | tar -C "$TARGET" -xpf - --same-owner || die "root copy failed"
log "root copied ($(du -sh "$TARGET" 2>/dev/null | cut -f1))"

# Kernel and initrd from the live medium; the initramfs is rebuilt for the
# installed system (no boot=live), so the disk boots without casper.
KVER=$(ls "$TARGET"/lib/modules | head -1)
[ -n "$KVER" ] || die "no /lib/modules in the copied root"
cp /run/live/medium/live/vmlinuz-* "$TARGET/boot/vmlinuz-$KVER" || die "kernel copy failed"
mkdir -p "$TARGET/dev" "$TARGET/proc" "$TARGET/sys" "$TARGET/run" "$TARGET/tmp" "$TARGET/var/tmp"
# The live root's /tmp is a 1777 tmpfs; the copied root needs the same mode or
# the greeter user cannot write to /tmp (no dbus session bus, glycin temp files).
chmod 1777 "$TARGET/tmp" "$TARGET/var/tmp"
mount --bind /dev "$TARGET/dev"
mount -t proc proc "$TARGET/proc"
chroot "$TARGET" update-initramfs -c -k "$KVER" || die "initramfs build failed"
umount "$TARGET/proc" "$TARGET/dev"
log "initramfs built for $KVER"

echo "$PART / ext4 defaults 0 1" > "$TARGET/etc/fstab"
mount --bind /dev "$TARGET/dev"
mount -t proc proc "$TARGET/proc"
chroot "$TARGET" grub-install "$DISK" || die "grub-install failed"
chroot "$TARGET" update-grub || die "update-grub failed"
umount "$TARGET/proc" "$TARGET/dev"
sync
log "golden disk installed on $DISK"