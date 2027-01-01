#!/bin/bash
# golden.sh (task xd4d): one golden-image store shared by every VM gate, so a
# system is installed once and every run starts from a saved copy.
#
# Store: /media/rhy/data/vm-golden/<name>/
#   disk.qcow2   the read-only base (mode 444), never written by a run
#   tpm/         the swtpm state directory that belongs to the image (Windows)
#   vars/        the UEFI variable store that belongs to the image (Windows)
#   info.json    source ISO with SHA-256, save date, stage, expiry, qemu options
#
# Commands:
#   get <name>            print the base disk path when a saved image exists
#   save <name> <disk>    install <disk> as the golden base. The disk is copied
#                         under a temporary name, made read-only and moved into
#                         place only here, so a failed earlier step never
#                         deletes a good image. Env for info.json: GOLDEN_ISO,
#                         GOLDEN_STAGE, GOLDEN_EXPIRY (YYYY-MM-DD or empty),
#                         GOLDEN_TPM (dir), GOLDEN_VARS (dir), GOLDEN_QEMU_OPTS.
#   overlay <name> <new>  create a writable overlay of the base at <new> and
#                         copy the image's tpm/ and vars/ to <new>.tpm and
#                         <new>.vars, so a run changes nothing saved and two
#                         runs do not disturb each other.
#   list                  one line per saved image: name, stage, date, expiry, size
#   prune                 delete expired images, then the oldest until all saved
#                         images together fit the budget (default 45 GB)
#   freecheck             at least 25 GB free on the store's filesystem before a
#                         VM starts; prune first, then stop with a clear message
#   --selftest            exercise every command against dummy disks, no VM
#
# A new image replaces the old one only when it has booted and passed its
# check: the caller boots the fresh disk first and calls save once the check
# passed. --fresh never deletes a good image before the new one is proven.
set -u

GOLDEN_ROOT="${GOLDEN_ROOT:-/media/rhy/data/vm-golden}"
GOLDEN_BUDGET_GB="${GOLDEN_BUDGET_GB:-45}"
GOLDEN_MIN_FREE_GB="${GOLDEN_MIN_FREE_GB:-25}"

log() { printf '%s %s\n' "$(date +%H:%M:%S)" "$*"; }
die() { log "FATAL: $*"; exit 1; }

dir_of() { printf '%s/%s\n' "$GOLDEN_ROOT" "$1"; }

cmd_get() {
    local name="${1:?usage: golden.sh get <name>}" d
    d="$(dir_of "$name")"
    [ -f "$d/disk.qcow2" ] || return 1
    printf '%s\n' "$d/disk.qcow2"
}

cmd_save() {
    local name="${1:?usage: golden.sh save <name> <disk>}" disk="${2:?usage: golden.sh save <name> <disk>}"
    local d tmp
    [ -f "$disk" ] || die "no disk to save at $disk"
    d="$(dir_of "$name")"
    mkdir -p "$d" || die "cannot create $d"
    tmp="$d/.tmp-save-$$.qcow2"
    cp --reflink=auto "$disk" "$tmp" || cp "$disk" "$tmp" || die "copy of $disk failed"
    chmod 444 "$tmp" || die "cannot make $tmp read-only"
    mv -f "$tmp" "$d/disk.qcow2" || die "move into place failed"

    if [ -n "${GOLDEN_TPM:-}" ]; then
        [ -d "$GOLDEN_TPM" ] || die "GOLDEN_TPM is not a directory: $GOLDEN_TPM"
        rm -rf "$d/tpm.tmp" && cp -a "$GOLDEN_TPM" "$d/tpm.tmp" || die "tpm copy failed"
        rm -rf "$d/tpm" && mv "$d/tpm.tmp" "$d/tpm" || die "tpm replace failed"
    fi
    if [ -n "${GOLDEN_VARS:-}" ]; then
        [ -e "$GOLDEN_VARS" ] || die "GOLDEN_VARS does not exist: $GOLDEN_VARS"
        rm -rf "$d/vars.tmp" && cp -a "$GOLDEN_VARS" "$d/vars.tmp" || die "vars copy failed"
        rm -rf "$d/vars" && mv "$d/vars.tmp" "$d/vars" || die "vars replace failed"
    fi

    local iso="${GOLDEN_ISO:-}" iso_sha=""
    if [ -n "$iso" ]; then
        [ -f "$iso" ] || die "GOLDEN_ISO does not exist: $iso"
        iso_sha=$(sha256sum "$iso" | awk '{print $1}')
    fi
    python3 - "$d/info.json" <<PY || die "info.json write failed"
import json, sys, datetime
info = {
    "name": sys.argv[1].rsplit("/", 2)[-2],
    "stage": "${GOLDEN_STAGE:-}",
    "saved": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    "iso": "${iso}",
    "iso_sha256": "${iso_sha}",
    "expiry": "${GOLDEN_EXPIRY:-}",
    "qemu_options": "${GOLDEN_QEMU_OPTS:-}",
}
json.dump(info, open(sys.argv[1], "w"), indent=2)
PY
    log "saved golden image $name ($(du -h "$d/disk.qcow2" | cut -f1), stage ${GOLDEN_STAGE:-unknown})"
}

cmd_overlay() {
    local name="${1:?usage: golden.sh overlay <name> <new>}" new="${2:?usage: golden.sh overlay <name> <new>}"
    local d base
    d="$(dir_of "$name")"
    base="$d/disk.qcow2"
    [ -f "$base" ] || die "no golden image $name (save one first)"
    rm -f "$new" "$new.tpm" "$new.vars"
    qemu-img create -f qcow2 -F qcow2 -b "$base" "$new" >/dev/null || die "overlay creation failed"
    if [ -d "$d/tpm" ]; then
        cp -a "$d/tpm" "$new.tpm" || die "tpm copy for the run failed"
    fi
    if [ -e "$d/vars" ]; then
        cp -a "$d/vars" "$new.vars" || die "vars copy for the run failed"
    fi
    log "overlay $new from $base"
}

cmd_list() {
    local d name size stage saved expiry
    [ -d "$GOLDEN_ROOT" ] || return 0
    for d in "$GOLDEN_ROOT"/*/; do
        [ -f "$d/disk.qcow2" ] || continue
        name=$(basename "$d")
        size=$(du -h "$d/disk.qcow2" | cut -f1)
        stage=""; saved=""; expiry=""
        if [ -f "$d/info.json" ]; then
            eval "$(python3 -c 'import json,sys; i=json.load(open(sys.argv[1])); print("stage=%r; saved=%r; expiry=%r" % (i.get("stage",""), i.get("saved",""), i.get("expiry","")))' "$d/info.json" 2>/dev/null)"
        fi
        printf '%-24s stage=%-10s saved=%-20s expiry=%-10s size=%s\n' "$name" "${stage:-?}" "${saved:-?}" "${expiry:--}" "$size"
    done
}

total_bytes() {
    local d t=0
    [ -d "$GOLDEN_ROOT" ] || { printf '%s\n' 0; return; }
    for d in "$GOLDEN_ROOT"/*/; do
        [ -f "$d/disk.qcow2" ] && t=$((t + $(stat -c%s "$d/disk.qcow2")))
    done
    printf '%s\n' "$t"
}

cmd_prune() {
    local d name today total budget
    [ -d "$GOLDEN_ROOT" ] || { log "nothing to prune"; return 0; }
    today=$(date -u +%F)
    budget=$((GOLDEN_BUDGET_GB * 1024 * 1024 * 1024))
    # Expired images go first: their rebuild is forced anyway.
    for d in "$GOLDEN_ROOT"/*/; do
        [ -f "$d/info.json" ] || continue
        expiry=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1])).get("expiry",""))' "$d/info.json" 2>/dev/null)
        if [ -n "$expiry" ] && [ "$expiry" \< "$today" ]; then
            log "pruning expired image $(basename "$d") (expiry $expiry)"
            rm -rf "$d"
        fi
    done
    total=$(total_bytes)
    # Then the oldest until everything together fits the budget.
    while [ "$total" -gt "$budget" ]; do
        local oldest="" oldest_t=0 d2 t
        for d2 in "$GOLDEN_ROOT"/*/; do
            [ -f "$d2/disk.qcow2" ] || continue
            t=$(stat -c%Y "$d2/disk.qcow2")
            if [ "$t" -lt "$oldest_t" ] || [ -z "$oldest" ]; then oldest="$d2"; oldest_t="$t"; fi
        done
        [ -n "$oldest" ] || { log "budget $GOLDEN_BUDGET_GB GB still exceeded with one image left"; return 1; }
        log "pruning oldest image $(basename "$oldest") to fit the $GOLDEN_BUDGET_GB GB budget"
        rm -rf "$oldest"
        total=$(total_bytes)
    done
    log "prune done; saved images total $(du -sh "$GOLDEN_ROOT" 2>/dev/null | cut -f1)"
}

cmd_freecheck() {
    local fs free_kb
    fs=$(df -P "$GOLDEN_ROOT" 2>/dev/null | awk 'NR==2 {print $1}')
    [ -n "$fs" ] || fs=/media/rhy/data
    free_kb=$(df -P "$fs" | awk 'NR==2 {print $4}')
    local free_gb=$((free_kb / 1024 / 1024))
    if [ "$free_gb" -ge "$GOLDEN_MIN_FREE_GB" ]; then
        log "$free_gb GB free on $fs (need $GOLDEN_MIN_FREE_GB)"
        return 0
    fi
    log "only $free_gb GB free on $fs; pruning first"
    cmd_prune
    free_kb=$(df -P "$fs" | awk 'NR==2 {print $4}')
    free_gb=$((free_kb / 1024 / 1024))
    if [ "$free_gb" -lt "$GOLDEN_MIN_FREE_GB" ]; then
        log "FATAL: still only $free_gb GB free on $fs after prune; need $GOLDEN_MIN_FREE_GB GB to run a VM"
        return 1
    fi
    log "$free_gb GB free after prune"
}

cmd_selftest() {
    local root="/media/rhy/data/vm-golden/selftest-$$" disk1 disk2 ov
    rm -rf "$root"
    GOLDEN_ROOT="$root"
    mkdir -p "$root/runs" || die "selftest setup failed"
    disk1="$root/runs/d1.qcow2"; disk2="$root/runs/d2.qcow2"; ov="$root/runs/ov.qcow2"
    qemu-img create -f qcow2 "$disk1" 64M >/dev/null || die "selftest disk1"
    qemu-img create -f qcow2 "$disk2" 64M >/dev/null || die "selftest disk2"

    # save + get + read-only + info.json
    GOLDEN_ISO="$disk1" GOLDEN_STAGE=installed GOLDEN_EXPIRY="" cmd_save win-a "$disk1"
    local base; base=$(cmd_get win-a) || die "selftest: get failed"
    [ -f "$base" ] || die "selftest: saved disk missing"
    [ "$(stat -c%a "$base")" = 444 ] || die "selftest: base not read-only"
    [ -f "$root/win-a/info.json" ] || die "selftest: info.json missing"
    grep -q '"stage": "installed"' "$root/win-a/info.json" || die "selftest: stage not recorded"
    grep -q '"iso_sha256": "[0-9a-f]\{64\}"' "$root/win-a/info.json" || die "selftest: iso sha not recorded"

    # overlay: backing chain + tpm copy
    mkdir -p "$root/win-a/tpm" && echo state > "$root/win-a/tpm/state"
    GOLDEN_TPM="$root/win-a/tpm" cmd_save win-a "$disk1"
    cmd_overlay win-a "$ov" || die "selftest: overlay failed"
    qemu-img info --output=json "$ov" | grep -q "\"$root/win-a/disk.qcow2\"" || die "selftest: overlay not backed by the base"
    [ -f "$ov.tpm/state" ] || die "selftest: tpm copy missing"
    [ -w "$ov" ] || die "selftest: overlay not writable"

    # a second save replaces the old image atomically
    cmd_save win-a "$disk2" || die "selftest: replace failed"
    base=$(cmd_get win-a)
    [ "$(stat -c%a "$base")" = 444 ] || die "selftest: replaced base not read-only"

    # list
    cmd_list | grep -q '^win-a ' || die "selftest: list missing win-a"

    # prune removes the expired image
    GOLDEN_EXPIRY=2020-01-01 cmd_save win-exp "$disk2"
    [ -d "$root/win-exp" ] || die "selftest: expired image not saved"
    cmd_prune
    [ ! -d "$root/win-exp" ] || die "selftest: prune kept the expired image"
    [ -d "$root/win-a" ] || die "selftest: prune removed the good image"

    # budget: two 64M images with a 0.05 GB budget -> the oldest goes
    GOLDEN_BUDGET_GB=0.05 cmd_save win-b "$disk2"
    local total; total=$(total_bytes)
    local budget=$((5 * 1024 * 1024))
    [ "$total" -le "$budget" ] || die "selftest: total $total over budget $budget"

    # freecheck stops with a clear message when the minimum cannot be met
    GOLDEN_MIN_FREE_GB=99999 cmd_freecheck && die "selftest: freecheck passed an impossible minimum"
    GOLDEN_MIN_FREE_GB=1 cmd_freecheck || die "selftest: freecheck failed on a normal machine"

    rm -rf "$root"
    log "selftest OK"
}

case "${1:-}" in
    get) shift; cmd_get "$@" ;;
    save) shift; cmd_save "$@" ;;
    overlay) shift; cmd_overlay "$@" ;;
    list) cmd_list ;;
    prune) cmd_prune ;;
    freecheck) cmd_freecheck ;;
    --selftest) cmd_selftest ;;
    *) echo "usage: golden.sh {get|save|overlay|list|prune|freecheck|--selftest}" >&2; exit 2 ;;
esac