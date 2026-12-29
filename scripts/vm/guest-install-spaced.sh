#!/bin/bash
# guest-install-spaced.sh (task rk12): install Spaced Linux once onto the VM's
# virtio disk from inside the live ISO session, so the gate can keep that disk
# read-only and boot every machine as a fresh overlay of it.
#
# Runs on the guest as root over SSH while the live ISO is booted. It replays
# the Calamares exec sequence of the release image's settings.conf against
# /dev/vda (the same recipe crhy/spaced's footprint rig uses): GPT with a
# 300 MiB EFI partition and one ext4 root, the whole squashfs unpacked, a fresh
# machine-id, UUID fstab, the live account removed and the gate's account
# created, the EFI bootloader, the packages module's removals, the firmware
# prune, postinstall and cleanup hooks verbatim, then an initramfs pass.
#
# Three deliberate deviations, recorded in docs/REINSTALL.md:
#   - openssh-server stays and ssh is enabled (the rig reaches every machine
#     over SSH; the footprint rig removes it because it measures a desktop);
#   - root stays unlocked with the password the live session uses, so the
#     installer's own SSH login survives the installed boot;
#   - LightDM autologins the account and a serial getty answers ttyS0, the
#     unattended equivalent of signing in and of a console.
# The run ends with a poweroff either way; the host tells success from failure
# by the installed system itself.
set -euo pipefail

DISK=${RK12_DISK:-/dev/vda}
TARGET=/mnt/target
USER_NAME=${RK12_USER:-user}
USER_PASSWORD=${RK12_PASSWORD:-spaced}
DONE=0

[ -b "$DISK" ] || { echo "no disk at $DISK" >&2; exit 1; }

LIVE_MEDIUM=''
for candidate in /run/live/medium /lib/live/mount/medium; do
    if [ -f "$candidate/live/filesystem.squashfs" ]; then
        LIVE_MEDIUM=$candidate
        break
    fi
done
[ -n "$LIVE_MEDIUM" ] || { echo "the live medium is not mounted; boot the ISO" >&2; exit 1; }

# The log outlives the poweroff: it is copied onto the installed disk in
# finish(), where the gate reads it back from the first overlay.
exec > >(tee -a /tmp/rk12-install.log) 2>&1

finish() {
    local rc=$?
    trap - EXIT
    sync
    cp /tmp/rk12-install.log "$TARGET/var/log/rk12-install.log" 2>/dev/null || true
    umount -R "$TARGET" 2>/dev/null || true
    echo "== rk12 install finished (done=$DONE rc=$rc); powering off"
    sync
    /sbin/poweroff 2>/dev/null || /sbin/poweroff -f 2>/dev/null \
        || /sbin/shutdown -P now 2>/dev/null \
        || echo o > /proc/sysrq-trigger || true
    exit "$rc"
}
trap finish EXIT

# --- partition + mount (Calamares: partition, mount) -------------------------
wipefs -a "$DISK" >/dev/null 2>&1 || true
sfdisk "$DISK" <<'EOF'
label: gpt
start=2048, size=614400, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B
start=616448, type=0FC63DAF-8483-4772-8E79-3D69D8477DE4
EOF
partprobe "$DISK" 2>/dev/null || sleep 3
EFI_PART="${DISK}1"
ROOT_PART="${DISK}2"
mkfs.fat -F32 -n EFI "$EFI_PART" >/dev/null
ROOT_MOUNT_OPTIONS=defaults,noatime
rotational_file="/sys/block/$(basename "$DISK")/queue/rotational"
if [ "$(cat "$rotational_file" 2>/dev/null || echo 0)" = 0 ]; then
    ROOT_MOUNT_OPTIONS=$ROOT_MOUNT_OPTIONS,discard
fi
mkfs.ext4 -F -L rootfs "$ROOT_PART" >/dev/null

mkdir -p "$TARGET"
mount "$ROOT_PART" "$TARGET"
mkdir -p "$TARGET/boot/efi"
mount "$EFI_PART" "$TARGET/boot/efi"
mkdir -p "$TARGET/proc" "$TARGET/sys" "$TARGET/dev" "$TARGET/run"
mount -t proc proc "$TARGET/proc"
mount -t sysfs sys "$TARGET/sys"
mount --rbind /dev "$TARGET/dev"
mount --make-rslave "$TARGET/dev"
mount -t tmpfs tmpfs "$TARGET/run"
mkdir -p "$TARGET/run/udev"
mount --rbind /run/udev "$TARGET/run/udev" 2>/dev/null || true
if [ -d /sys/firmware/efi ]; then
    mount -t efivarfs efivarfs "$TARGET/sys/firmware/efi/efivars"
fi

# --- unpackfs (the whole squashfs) ------------------------------------------
echo "== unpackfs $LIVE_MEDIUM/live/filesystem.squashfs"
unsquashfs -f -d "$TARGET" "$LIVE_MEDIUM/live/filesystem.squashfs" >/dev/null

chroot_target() { chroot "$TARGET" /bin/bash -c "$1"; }

# --- machineid hook ----------------------------------------------------------
chroot_target 'mkdir -p /var/lib/dbus
rm -f /var/lib/dbus/machine-id /etc/machine-id
dbus-uuidgen --ensure=/var/lib/dbus/machine-id
ln -s /var/lib/dbus/machine-id /etc/machine-id'

# --- fstab module: UUID entries ----------------------------------------------
EFI_UUID=$(blkid -s UUID -o value "$EFI_PART")
ROOT_UUID=$(blkid -s UUID -o value "$ROOT_PART")
cat > "$TARGET/etc/fstab" <<EOF
UUID=$EFI_UUID	/boot/efi	vfat	defaults,noatime	0	1
UUID=$ROOT_UUID	/	ext4	$ROOT_MOUNT_OPTIONS	0	1
EOF

# --- remove-live-user hook, then the users module ----------------------------
# shellcheck disable=SC2016  # the script runs in the chroot
chroot_target 'if id user >/dev/null 2>&1; then
    if [ "$(stat -c %d /)" = "$(stat -c %d /home)" ]; then userdel -r user; else userdel user; fi
fi
if getent group user >/dev/null 2>&1; then groupdel user; fi'

USER_GROUPS=$(for group in cdrom floppy sudo audio dip video plugdev; do
    if chroot_target "getent group $group >/dev/null"; then
        printf '%s,' "$group" || true
    fi
done)
USER_GROUPS=${USER_GROUPS%,}
if [ -n "$USER_GROUPS" ]; then
    chroot_target "useradd -m -u 1000 -g users -G '$USER_GROUPS' -s /bin/bash $USER_NAME"
else
    chroot_target "useradd -m -u 1000 -g users -s /bin/bash $USER_NAME"
fi
chroot_target "echo '$USER_NAME:$USER_PASSWORD' | chpasswd"

# --- bootloader (the image's EFI bootloader, plus the fallback path) --------
chroot_target "/usr/sbin/grub-install --target=x86_64-efi --efi-directory=/boot/efi \
    --bootloader-id=Spaced_Linux --force"
mkdir -p "$TARGET/boot/efi/EFI/boot"
cp "$TARGET/boot/efi/EFI/Spaced_Linux/grubx64.efi" "$TARGET/boot/efi/EFI/boot/bootx64.efi"

# --- packages module: the lean installed system's removals ------------------
# openssh-server stays (deviation): the rig administers the machine over SSH.
chroot_target "DEBIAN_FRONTEND=noninteractive apt-get remove -y \
    live-boot live-config live-config-sysvinit calamares calamares-settings-debian \
    squashfs-tools gddrescue exfatprogs smartmontools testdisk photorec gparted"

# --- firmware prune hook (verbatim) -----------------------------------------
chroot_target '/usr/lib/spaced-linux/spaced-firmware-prune || true'

# --- postinstall hook (verbatim, plus ssh kept enabled) ----------------------
chroot_target 'find /etc/skel -type d -exec chmod 0755 {} +
find /etc/skel -type f -exec chmod u+rw,go+r {} +
/usr/lib/spaced-linux/spaced-remove-lvm2 || true
update-rc.d spaced-peers defaults
update-rc.d chrony defaults || true
update-rc.d chrony enable || true
/usr/local/sbin/spaced-finalize-timezone
/usr/lib/spaced-linux/spaced-home-traverse
/usr/lib/spaced-linux/spaced-testpage-select || true
update-initramfs -c -k all || true
update-grub || true
update-rc.d ssh enable || true
service ssh start || true'

# --- cleanup hook (verbatim, minus the root lock and the ssh disable) -------
chroot_target 'rm -f /etc/sudoers.d/spaced-live /etc/polkit-1/rules.d/49-spaced-live-gparted.rules /etc/lightdm/lightdm.conf.d/50-spaced.conf /etc/ssh/sshd_config.d/10-spaced.conf
rm -f /etc/modprobe.d/spaced-live-nvidia.conf
rm -f /etc/ssh/ssh_host_*
rm -f /etc/xdg/autostart/spaced-live-session.desktop
rm -f /etc/skel/Desktop/install-spaced-linux.desktop /home/*/Desktop/install-spaced-linux.desktop
rm -f /home/*/Desktop/'"'"'Live session passwords.txt'"'"'
rm -f /usr/share/spaced-themes/cairo-dock/launchers/04-install.desktop /etc/skel/.config/cairo-dock/current_theme/launchers/04-install.desktop /home/*/.config/cairo-dock/current_theme/launchers/04-install.desktop
rm -f /usr/local/bin/install-spaced-linux
rm -f /usr/local/bin/spaced-reboot-after-install
install -d -m 0755 /var/lib/spaced-linux/first-boot-snapshot && touch /var/lib/spaced-linux/first-boot-snapshot/pending
test ! -x /usr/bin/calamares'

# --- the rig's own SSH access (deviation): the live image's permit-root config
# is removed by the cleanup hook, and Debian's default denies a root password,
# so the installed system gets its own drop-in and ssh enabled at boot.
chroot_target 'mkdir -p /etc/ssh/sshd_config.d
cat > /etc/ssh/sshd_config.d/10-rk12.conf <<EOF
PermitRootLogin yes
PasswordAuthentication yes
EOF
update-rc.d ssh enable || true'

# --- initramfs module --------------------------------------------------------
chroot_target "update-initramfs -u -k all"

# --- rig additions: serial console and autologin -----------------------------
if ! grep -q '^S0:23:respawn:/sbin/getty -L ttyS0' "$TARGET/etc/inittab"; then
    echo 'S0:23:respawn:/sbin/getty -L ttyS0 115200 vt100' >> "$TARGET/etc/inittab"
fi
cat > "$TARGET/etc/lightdm/lightdm.conf.d/70-spaced-rk12.conf" <<'EOF'
[Seat:*]
autologin-user=user
autologin-user-timeout=0
EOF

DONE=1
echo "== rk12 install complete"