#!/bin/bash
# mesh-gate.sh (task rd18): prove the optional managed mesh works end to end on
# two real Spaced 12.26.1 VMs against a pinned Headscale on the owner PC.
#
# The owner PC is the host machine: it runs the pinned Headscale (loopback TLS)
# with no public DERP - only the owner's own embedded DERP region, loopback STUN -
# and a default-deny ACL generated from the rhYdesk directory. Two QEMU guest VMs
# (A and B) pair over a point-to-point LAN exactly like the rd23 two-VM gate, then
# enroll against the owner's Headscale with a Tailscale client. The gate proves,
# in order:
#   - both members register and get a tailnet address;
#   - `tailscale ping` between them reports a DIRECT path (the peer's LAN
#     endpoint), never a DERP relay - the only DERP is the owner's own;
#   - a rhYdesk session runs over the mesh route (the peer's tailnet address)
#     and streams frames;
#   - the default-deny policy holds: the SSH port over the mesh is refused
#     while the desk port is allowed;
#   - packet captures show WireGuard UDP between the members and no traffic to
#     any public DERP or third-party host (no DNS, no IPv6, no non-peer IPs).
#
# Deviations from a pure two-VM run, recorded in docs/GATE.md on PASS:
#   - the owner Headscale runs on the host (loopback TLS), reachable from the
#     guests through the slirp gateway 10.0.2.2; the guests trust its CA via
#     SSL_CERT_FILE;
#   - the Tailscale client binary is fetched at setup time (pinned version,
#     recorded below) - the crate's own tests never touch the network;
#   - the desk session is encapsulated in WireGuard, so the members' LAN capture
#     shows WireGuard UDP only (the endpoint port is picked at random and read
#     from the pong); the session proof is the connect log naming the mesh
#     route plus the streamed frames.
#
# Usage: bash scripts/vm/mesh-gate.sh
set -u

REPO_ROOT=$(cd "$(dirname "$0")/../.." && pwd)
VM_SCRIPTS="$REPO_ROOT/scripts/vm"
EVIDENCE="$REPO_ROOT/build/mesh-gate/$(date +%F)"
WORKDIR="${RHYDESK_MESH_WORKDIR:-/media/rhy/data/rhYdesk-vms/rd18-gate}"
CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-/media/rhy/data/rhydesk-target}"

A_IP=192.168.77.10
B_IP=192.168.77.11
A_SSH_PORT=2270
B_SSH_PORT=2271
LAN_LISTEN_PORT=24445
A_NAME=rd18-a
B_NAME=rd18-b
DESKD_PORT=21001
SHARE_PORT=21000
OWNER_URL="https://10.0.2.2:8443"
VM_RAM_MB=2048
VM_CPUS=2
DISK_SIZE=8G
SSIM_MIN=0.9
# The Tailscale client the members run; pinned so the gate is reproducible.
TAILSCALE_VERSION=1.106.5
TS_ARCH=amd64

A_QEMU_PID=""
B_QEMU_PID=""
OWNER_PID=""
LAST_LOG=""
GUEST_LOG=""

mkdir -p "$EVIDENCE" || { echo "cannot create $EVIDENCE" >&2; exit 1; }
GATE_LOG="$EVIDENCE/gate.log"
: >"$GATE_LOG"

log() { printf '%s %s\n' "$(date +%H:%M:%S)" "$*" | tee -a "$GATE_LOG"; }
fail() { log "FAIL: $*"; exit 1; }

cleanup() {
    if [ "${KEEP_WORKDIR:-0}" = "1" ]; then
        log "KEEP_WORKDIR=1: VMs and owner left running, workdir kept at $WORKDIR"
        return
    fi
    local pid
    for pid in "$A_QEMU_PID" "$B_QEMU_PID" "$OWNER_PID"; do
        [ -n "$pid" ] && kill "$pid" 2>/dev/null
    done
    sleep 1
    for pid in "$A_QEMU_PID" "$B_QEMU_PID" "$OWNER_PID"; do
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
pull_from_b() { sshpass -p spaced scp -P "$B_SSH_PORT" $SSH_OPTS "root@127.0.0.1:$1" "$2"; }
pull_from_a() { sshpass -p spaced scp -P "$A_SSH_PORT" $SSH_OPTS "root@127.0.0.1:$1" "$2"; }

XENV='export DISPLAY=:0 XAUTHORITY=/home/user/.Xauthority'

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
answer_consent() {  # sshfn word
    "$1" "timeout 10 sh -c 'echo $2 > /tmp/rd23-consent-in'" >>"$GATE_LOG" 2>&1
}

# Try a TCP connect to host:port from a guest and print connected/refused.
tcp_probe() {  # sshfn host port logfile
    "$1" "python3 -c 'import socket,sys; s=socket.socket(); s.settimeout(5); s.connect((sys.argv[1],int(sys.argv[2])))' $2 $3 2>/dev/null && echo connected || echo refused" \
        >"$4" 2>&1
}

# ---------------------------------------------------------------- preflight
log "rd18 mesh gate starting"
for tool in qemu-system-x86_64 qemu-img sshpass ssh python3 openssl curl sha256sum tar; do
    command -v "$tool" >/dev/null 2>&1 || fail "missing host tool: $tool"
done
python3 -c "import numpy" 2>/dev/null || fail "host python3 lacks numpy (needed for ssim)"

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

# Build the release binaries (rhydesk, rhydeskd, and the mesh owner CLI).
mkdir -p "$CARGO_TARGET_DIR/release"
RHYDESK_BIN="$CARGO_TARGET_DIR/release/rhydesk"
RHYDESKD_BIN="$CARGO_TARGET_DIR/release/rhydeskd"
MESHD_BIN="$CARGO_TARGET_DIR/release/rhydesk-meshd"
log "building rhydesk, rhydeskd and rhydesk-meshd (release)"
if ! (cd "$REPO_ROOT" && CARGO_TARGET_DIR="$CARGO_TARGET_DIR" cargo build --release --bin rhydesk --bin rhydeskd --bin rhydesk-meshd) \
        >>"$EVIDENCE/build.log" 2>&1; then
    tail -5 "$EVIDENCE/build.log"
    fail "cargo build failed (see $EVIDENCE/build.log)"
fi
[ -x "$RHYDESK_BIN" ] && [ -x "$RHYDESKD_BIN" ] && [ -x "$MESHD_BIN" ] || fail "release binaries missing after build"
log "binaries built"

# Fetch and verify the pinned Headscale (setup-time download only).
log "fetching the pinned Headscale release"
mkdir -p "$WORKDIR" || fail "cannot create $WORKDIR"
if ! bash "$REPO_ROOT/scripts/fetch-headscale.sh" "$WORKDIR/headscale" >>"$EVIDENCE/fetch.log" 2>&1; then
    tail -5 "$EVIDENCE/fetch.log"
    fail "fetch-headscale failed (see $EVIDENCE/fetch.log)"
fi
HS_BIN=$(find "$WORKDIR/headscale" -name 'headscale_*_linux_amd64' -type f | head -1)
[ -n "$HS_BIN" ] && [ -x "$HS_BIN" ] || fail "headscale binary not found after fetch"
"$MESHD_BIN" verify "$HS_BIN" >>"$EVIDENCE/verify.log" 2>&1 || fail "headscale binary failed pin verification"
log "headscale verified: $(basename "$HS_BIN")"

# Fetch the pinned Tailscale client the members run.
log "fetching the Tailscale $TAILSCALE_VERSION client"
TS_TGZ="$WORKDIR/tailscale_${TAILSCALE_VERSION}_${TS_ARCH}.tgz"
TS_URL="https://pkgs.tailscale.com/stable/tailscale_${TAILSCALE_VERSION}_${TS_ARCH}.tgz"
if [ ! -f "$TS_TGZ" ]; then
    for attempt in 1 2 3 4 5; do
        if curl -fL --retry 3 --retry-delay 2 -o "$TS_TGZ" "$TS_URL" >>"$EVIDENCE/fetch.log" 2>&1 \
           && tar -tzf "$TS_TGZ" >/dev/null 2>&1; then
            break
        fi
        rm -f "$TS_TGZ"
        log "Tailscale download attempt $attempt failed; retrying"
        sleep $((attempt * 2))
    done
fi
tar -tzf "$TS_TGZ" >/dev/null 2>&1 || fail "could not download a valid Tailscale client"
mkdir -p "$WORKDIR/tailscale"
tar -xzf "$TS_TGZ" -C "$WORKDIR/tailscale" >>"$EVIDENCE/fetch.log" 2>&1 || fail "could not unpack Tailscale"
TS_DIR="$WORKDIR/tailscale/tailscale_${TAILSCALE_VERSION}_${TS_ARCH}"
[ -x "$TS_DIR/tailscale" ] && [ -x "$TS_DIR/tailscaled" ] || fail "tailscale binaries missing after unpack"
log "tailscale client ready"

# ---------------------------------------------------------------- owner TLS
# A small CA and a server certificate whose names cover the owner URL, so the
# guests can trust the control plane over TLS. The CA is what the members trust.
log "generating the owner TLS material"
mkdir -p "$WORKDIR/owner"
openssl req -x509 -newkey rsa:2048 -nodes -days 2 \
    -keyout "$WORKDIR/owner/ca.key" -out "$WORKDIR/owner/ca.pem" \
    -subj "/CN=rhydesk-mesh-ca" >>"$GATE_LOG" 2>&1 || fail "CA generation failed"
openssl req -newkey rsa:2048 -nodes \
    -keyout "$WORKDIR/owner/key.pem" -out "$WORKDIR/owner/server.csr" \
    -subj "/CN=10.0.2.2" >>"$GATE_LOG" 2>&1 || fail "server CSR failed"
printf 'subjectAltName=IP:10.0.2.2,IP:127.0.0.1,DNS:localhost\n' > "$WORKDIR/owner/san.ext"
openssl x509 -req -in "$WORKDIR/owner/server.csr" \
    -CA "$WORKDIR/owner/ca.pem" -CAkey "$WORKDIR/owner/ca.key" -CAcreateserial \
    -out "$WORKDIR/owner/cert.pem" -days 2 -extfile "$WORKDIR/owner/san.ext" \
    >>"$GATE_LOG" 2>&1 || fail "server certificate signing failed"
log "owner TLS material ready (CA + cert for $OWNER_URL)"

# ---------------------------------------------------------------- VM disks
qemu-img create -f qcow2 "$WORKDIR/disk-a.qcow2" "$DISK_SIZE" >>"$GATE_LOG" 2>&1 || fail "disk-a create failed"
qemu-img create -f qcow2 "$WORKDIR/disk-b.qcow2" "$DISK_SIZE" >>"$GATE_LOG" 2>&1 || fail "disk-b create failed"

# ---------------------------------------------------------------- launch VMs
qemu-system-x86_64 -enable-kvm -cpu host -m "$VM_RAM_MB" -smp "$VM_CPUS" \
    -vga std -display none -boot order=d -cdrom "$ISO" \
    -drive file="$WORKDIR/disk-a.qcow2",if=virtio \
    -netdev user,id=wan,hostfwd=tcp:127.0.0.1:$A_SSH_PORT-:22 \
    -device virtio-net-pci,netdev=wan \
    -netdev socket,id=lan,listen=127.0.0.1:$LAN_LISTEN_PORT \
    -device virtio-net-pci,netdev=lan,mac=52:54:00:18:00:0a \
    -qmp unix:$WORKDIR/qmp-a.sock,server,nowait \
    -serial file:$WORKDIR/serial-a.log \
    >>"$WORKDIR/qemu-a.log" 2>&1 &
A_QEMU_PID=$!
log "VM A launched (pid $A_QEMU_PID, SSH :$A_SSH_PORT)"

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
wait_vm_up "$WORKDIR/qmp-a.sock" "$WORKDIR/probe-a.ppm" "A" || fail "VM A did not come up"

qemu-system-x86_64 -enable-kvm -cpu host -m "$VM_RAM_MB" -smp "$VM_CPUS" \
    -vga std -display none -boot order=d -cdrom "$ISO" \
    -drive file="$WORKDIR/disk-b.qcow2",if=virtio \
    -netdev user,id=wan,hostfwd=tcp:127.0.0.1:$B_SSH_PORT-:22 \
    -device virtio-net-pci,netdev=wan \
    -netdev socket,id=lan,connect=127.0.0.1:$LAN_LISTEN_PORT \
    -device virtio-net-pci,netdev=lan,mac=52:54:00:18:00:0b \
    -qmp unix:$WORKDIR/qmp-b.sock,server,nowait \
    -serial file:$WORKDIR/serial-b.log \
    >>"$WORKDIR/qemu-b.log" 2>&1 &
B_QEMU_PID=$!
log "VM B launched (pid $B_QEMU_PID, SSH :$B_SSH_PORT)"
wait_vm_up "$WORKDIR/qmp-b.sock" "$WORKDIR/probe-b.ppm" "B" || fail "VM B did not come up"

wait_ssh() {  # port name
    local _
    for _ in $(seq 1 180); do
        sshpass -p spaced ssh -p "$1" $SSH_OPTS root@127.0.0.1 true >/dev/null 2>&1 && return 0
        sleep 1
    done
    log "VM $2: SSH never came up"
    return 1
}
wait_ssh "$A_SSH_PORT" "A" || fail "VM A SSH timeout"
wait_ssh "$B_SSH_PORT" "B" || fail "VM B SSH timeout"
log "both VMs SSH up"

wait_desktop() {  # sshfn name
    local _
    for _ in $(seq 1 180); do
        "$1" 'pgrep -x mate-panel >/dev/null 2>&1' && return 0
        sleep 1
    done
    log "VM $2: MATE desktop never came up"
    return 1
}
wait_desktop ssh_a "A" || fail "VM A desktop timeout"
wait_desktop ssh_b "B" || fail "VM B desktop timeout"
log "both desktops up"

# ---------------------------------------------------------------- guest setup
copy_and_setup() {  # sshfn pushfn ip name logname
    "$2" "$RHYDESK_BIN" "$RHYDESKD_BIN" "$VM_SCRIPTS/guest-setup.sh" "$VM_SCRIPTS/guest-pcap.py" \
        root@127.0.0.1:/tmp/ >>"$GATE_LOG" 2>&1 || fail "VM $4: copying files failed"
    if ! "$1" "bash /tmp/guest-setup.sh $3" >"$EVIDENCE/$5" 2>&1; then
        tail -8 "$EVIDENCE/$5"
        fail "VM $4: guest setup failed (see $5)"
    fi
    log "VM $4 guest setup ok"
}
copy_and_setup ssh_a push_to_a "$A_IP" "A" "setup-a.log"
copy_and_setup ssh_b push_to_b "$B_IP" "B" "setup-b.log"

# ---------------------------------------------------------------- isolation + tun
for pair in "A ssh_a" "B ssh_b"; do
    set -- $pair
    name="$1"; sshfn="$2"
    "$sshfn" 'ip -4 route show default' >"$EVIDENCE/isolation-$name.log" 2>&1
    "$sshfn" 'ip -4 route show default 2>/dev/null | grep -q .' && fail "VM $name still has a default route"
    "$sshfn" 'ping -c1 -W2 8.8.8.8 >/dev/null 2>&1' && fail "VM $name can still reach the internet"
    "$sshfn" '[ -e /dev/net/tun ] || modprobe tun 2>/dev/null; true' >/dev/null 2>&1
    "$sshfn" '[ -e /dev/net/tun ]' || fail "VM $name has no /dev/net/tun (Tailscale cannot run)"
    log "VM $name isolated, /dev/net/tun present"
done
ssh_a "ping -c2 -W2 $B_IP" >"$EVIDENCE/lan-a-to-b.log" 2>&1 || fail "VM A cannot reach VM B on the LAN"
log "LAN link A<->B working"

# ---------------------------------------------------------------- pairing
# B shares a protected invitation; A pairs (this creates the grant on B, the
# same rd23 round 1). The mesh policy is generated from this grant.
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
log "B sharing a protected invitation (QR + 12 words)"

ssh_a "rhydesk add '$QR' --words '$WORDS' --host $B_IP:$SHARE_PORT --name $A_NAME" \
    >"$EVIDENCE/pair-a.log" 2>&1 || { tail -4 "$EVIDENCE/pair-a.log"; fail "A could not pair with B"; }
grep -q "paired with" "$EVIDENCE/pair-a.log" || fail "pairing not confirmed"
ssh_b 'cat /tmp/rd-share.log' >"$EVIDENCE/pair-b.log" 2>&1
grep -q "approved" "$EVIDENCE/pair-b.log" || fail "B did not approve A"
ssh_b "pkill -x rhydesk 2>/dev/null; true" >/dev/null 2>&1
log "A paired with B (the grant now lives in B's directory)"

# Start B's LAN capture now (after pairing, so the pairing traffic is not
# captured): it must see only WireGuard between the members during the mesh.
B_LAN_IF=$(ssh_b 'cat /tmp/rd23-lan-if')
[ -n "$B_LAN_IF" ] || fail "VM B did not record its LAN interface"
ssh_b "rm -f /tmp/cap-lan.pcap /tmp/cap-lan.pid; setsid python3 /tmp/guest-pcap.py '$B_LAN_IF' /tmp/cap-lan.pcap 0 /tmp/cap-lan.pid </dev/null >/dev/null 2>&1 &" >/dev/null 2>&1
for _ in $(seq 1 20); do
    ssh_b '[ -f /tmp/cap-lan.pid ]' >/dev/null 2>&1 && break
    sleep 0.5
done
ssh_b '[ -f /tmp/cap-lan.pid ]' >/dev/null 2>&1 || fail "LAN capture did not start on VM B"
log "LAN capture running on VM B interface $B_LAN_IF"

# ---------------------------------------------------------------- owner setup
# Pull B's rhYdesk directory, generate the default-deny policy from its grant,
# and start the pinned Headscale on the host (loopback TLS, no public DERP).
mkdir -p "$WORKDIR/directory"
pull_from_b /root/.local/share/rhydesk/access.json "$WORKDIR/directory/access.json" \
    || fail "could not pull B's access.json"
A_DEV=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["grants"][0]["subject"])' "$WORKDIR/directory/access.json")
B_DEV=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["grants"][0]["issuer"])' "$WORKDIR/directory/access.json")
[ -n "$A_DEV" ] && [ -n "$B_DEV" ] || fail "could not read the grant device IDs from access.json"
A_USER="dev-$(tr 'A-Z' 'a-z' <<<"$A_DEV")"
B_USER="dev-$(tr 'A-Z' 'a-z' <<<"$B_DEV")"
log "grant: subject $A_DEV -> $A_USER, issuer $B_DEV -> $B_USER"

log "starting the owner Headscale"
setsid "$MESHD_BIN" owner \
    --binary "$HS_BIN" \
    --data-dir "$WORKDIR/owner" \
    --server-url "$OWNER_URL" \
    --directory "$WORKDIR/directory" \
    >"$WORKDIR/owner.log" 2>&1 &
OWNER_PID=$!
HS_CLI() { "$HS_BIN" -c "$WORKDIR/owner/config.yaml" "$@"; }
OWNER_READY=""
for _ in $(seq 1 60); do
    HS_CLI users list -o json >/dev/null 2>&1 && { OWNER_READY=1; break; }
    sleep 1
done
[ -n "$OWNER_READY" ] || { tail -10 "$WORKDIR/owner.log" >>"$GATE_LOG" 2>&1; fail "the owner Headscale never became ready"; }
log "owner Headscale ready (default-deny policy from B's grant)"

# One user and one preauth key per member.
A_USER_ID=$(HS_CLI -o json users create "$A_USER" | python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])')
B_USER_ID=$(HS_CLI -o json users create "$B_USER" | python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])')
[ -n "$A_USER_ID" ] && [ -n "$B_USER_ID" ] || fail "could not create the mesh users"
A_KEY=$(HS_CLI -o json preauthkeys create --user "$A_USER_ID" --expiration 24h | python3 -c 'import json,sys; print(json.load(sys.stdin)["key"])')
B_KEY=$(HS_CLI -o json preauthkeys create --user "$B_USER_ID" --expiration 24h | python3 -c 'import json,sys; print(json.load(sys.stdin)["key"])')
[ -n "$A_KEY" ] && [ -n "$B_KEY" ] || fail "could not create the preauth keys"
log "mesh users: $A_USER (id $A_USER_ID), $B_USER (id $B_USER_ID)"

# ---------------------------------------------------------------- enrollment
# Push the Tailscale client and the CA, start tailscaled trusting the CA, and
# enroll each member against the owner. WAN captures start first so enrollment
# and the session are both covered.
B_WAN_IF=$(ssh_b 'ip -4 -o addr show | awk "\$4 ~ /^10\.0\.2\./ {print \$2; exit}"')
A_WAN_IF=$(ssh_a 'ip -4 -o addr show | awk "\$4 ~ /^10\.0\.2\./ {print \$2; exit}"')
[ -n "$B_WAN_IF" ] && [ -n "$A_WAN_IF" ] || fail "could not determine the WAN interfaces"
ssh_a "rm -f /tmp/cap-wan.pcap /tmp/cap-wan.pid; setsid python3 /tmp/guest-pcap.py '$A_WAN_IF' /tmp/cap-wan.pcap 0 /tmp/cap-wan.pid </dev/null >/dev/null 2>&1 &" >/dev/null 2>&1
ssh_b "rm -f /tmp/cap-wan.pcap /tmp/cap-wan.pid; setsid python3 /tmp/guest-pcap.py '$B_WAN_IF' /tmp/cap-wan.pcap 0 /tmp/cap-wan.pid </dev/null >/dev/null 2>&1 &" >/dev/null 2>&1
for _ in $(seq 1 20); do
    ssh_a '[ -f /tmp/cap-wan.pid ]' >/dev/null 2>&1 && ssh_b '[ -f /tmp/cap-wan.pid ]' >/dev/null 2>&1 && break
    sleep 0.5
done
log "WAN captures running (A $A_WAN_IF, B $B_WAN_IF)"

enroll() {  # side auth-key
    local side="$1" key="$2" name
    local sshfn="ssh_$side" pushfn="push_to_$side"
    name=$(tr a-z A-Z <<<"$side")
    "$pushfn" "$TS_DIR/tailscale" "$TS_DIR/tailscaled" "$WORKDIR/owner/ca.pem" \
        root@127.0.0.1:/tmp/ >>"$GATE_LOG" 2>&1 || fail "VM $name: could not copy Tailscale"
    "$sshfn" 'install -m 0755 /tmp/tailscale /usr/local/bin/tailscale; install -m 0755 /tmp/tailscaled /usr/local/bin/tailscaled; cp /tmp/ca.pem /tmp/mesh-ca.pem; [ -f /etc/ssl/certs/ca-certificates.crt ] && cat /tmp/ca.pem >> /etc/ssl/certs/ca-certificates.crt; true' \
        >/dev/null 2>&1 || fail "VM $name: could not install Tailscale"
    "$sshfn" 'rm -f /tmp/tailscaled.log /tmp/ts.state /tmp/ts.sock /tmp/ts-up.log; setsid env SSL_CERT_FILE=/tmp/mesh-ca.pem TS_NO_LOGS_NO_REPORT=true tailscaled --state=/tmp/ts.state --socket=/tmp/ts.sock >/tmp/tailscaled.log 2>&1 &' \
        >/dev/null 2>&1
    for _ in $(seq 1 30); do
        "$sshfn" '[ -S /tmp/ts.sock ]' >/dev/null 2>&1 && break
        sleep 0.5
    done
    "$sshfn" '[ -S /tmp/ts.sock ]' >/dev/null 2>&1 \
        || { "$sshfn" 'cat /tmp/tailscaled.log' >>"$GATE_LOG" 2>&1; fail "VM $name: tailscaled did not start"; }
    "$sshfn" "timeout 90 tailscale --socket=/tmp/ts.sock up --login-server=$OWNER_URL --auth-key=$key --hostname=rd18-$side >/tmp/ts-up.log 2>&1" \
        >>"$GATE_LOG" 2>&1
    local ip
    ip=$("$sshfn" 'tailscale --socket=/tmp/ts.sock ip -4 2>/dev/null' | tr -d '[:space:]')
    case "$ip" in
        100.*) log "VM $name enrolled (mesh $ip)" ;;
        *) "$sshfn" 'cat /tmp/ts-up.log' >>"$GATE_LOG" 2>&1
           "$sshfn" 'cat /tmp/tailscaled.log' >>"$GATE_LOG" 2>&1
           fail "VM $name: enrollment did not produce a tailnet address ($ip)" ;;
    esac
}
enroll a "$A_KEY"
enroll b "$B_KEY"

A_MESH_IP=$(ssh_a 'tailscale --socket=/tmp/ts.sock ip -4' | tr -d '[:space:]')
B_MESH_IP=$(ssh_b 'tailscale --socket=/tmp/ts.sock ip -4' | tr -d '[:space:]')
log "tailnet addresses: A $A_MESH_IP, B $B_MESH_IP"

# ---------------------------------------------------------------- direct proof
# The gate accepts only the direct WireGuard path over the LAN: tailscale ping
# must name B's LAN endpoint and never a DERP relay. The owner's embedded DERP
# exists to help negotiate that direct path, not to carry traffic.
ssh_a "timeout 25 tailscale --socket=/tmp/ts.sock ping $B_MESH_IP" >"$EVIDENCE/ping-a-to-b.log" 2>&1 || true
grep -q "via $B_IP:" "$EVIDENCE/ping-a-to-b.log" \
    || { cat "$EVIDENCE/ping-a-to-b.log" >>"$GATE_LOG" 2>&1; fail "the ping did not report a direct path via $B_IP"; }
grep -qi "derp" "$EVIDENCE/ping-a-to-b.log" && fail "the ping reported a DERP relay (the mesh must hold a direct LAN path)"
log "direct WireGuard path proven: $(grep 'pong' "$EVIDENCE/ping-a-to-b.log" | head -1)"
# tailscaled picks its UDP endpoint port at random, so the LAN capture rule reads
# the port from the pong instead of assuming a fixed one.
WG_PORT=$(sed -n "s/.*via ${B_IP}:\([0-9]*\).*/\1/p" "$EVIDENCE/ping-a-to-b.log" | head -1)
[ -n "$WG_PORT" ] || fail "the direct-path proof named no WireGuard port"
log "WireGuard endpoint port on the LAN: $WG_PORT"

# ---------------------------------------------------------------- mesh session
# A manual route to B's tailnet address is the only candidate (remembered
# routes cleared, mDNS blocked), so the session must run over the mesh.
ssh_a "rhydesk route add $B_NAME $B_MESH_IP:$DESKD_PORT" >"$EVIDENCE/route-add.log" 2>&1 \
    || { cat "$EVIDENCE/route-add.log"; fail "route add failed"; }
ssh_a "python3 -c 'import json; p=\"/root/.local/share/rhydesk/computers.json\"; d=json.load(open(p)); hit=[q for q in d[\"peers\"] if q[\"alias\"]==\"$B_NAME\"]; assert len(hit)==1; n=len(hit[0][\"routes\"]); hit[0][\"routes\"]=[]; json.dump(d, open(p,\"w\")); print(\"cleared\", n)'" \
    >"$EVIDENCE/route-clear.log" 2>&1 || { cat "$EVIDENCE/route-clear.log"; fail "could not clear the remembered routes"; }
grep -q "^cleared [1-9]" "$EVIDENCE/route-clear.log" || { cat "$EVIDENCE/route-clear.log"; fail "no remembered routes were cleared"; }

ssh_a 'rm -f /tmp/rd18-frame.ppm /tmp/rd18-connect.log /tmp/rd18-connect.pid' >/dev/null 2>&1
ssh_a "setsid sh -c 'echo \$\$ >/tmp/rd18-connect.pid; $XENV; exec rhydesk connect $B_NAME --save-frame /tmp/rd18-frame.ppm' </dev/null >/tmp/rd18-connect.log 2>&1 &" \
    >/dev/null 2>&1
B_OFF=$(daemon_offset ssh_b)
wait_daemon_log ssh_b "$B_OFF" "Allow $A_NAME" 60 \
    || { daemon_since ssh_b "$B_OFF" >>"$GATE_LOG" 2>&1; fail "no consent prompt on B"; }
answer_consent ssh_b y
wait_guest_log ssh_a /tmp/rd18-connect.log "connected to" 80 \
    || { ssh_a 'cat /tmp/rd18-connect.log' >>"$GATE_LOG" 2>&1; fail "A did not connect to B over the mesh"; }
grep -qF "route: $B_MESH_IP:$DESKD_PORT" <<<"$GUEST_LOG" \
    || { cat <<<"$GUEST_LOG" >>"$GATE_LOG" 2>&1; fail "the session did not name the mesh route"; }
log "mesh session: $(grep 'connected to' <<<"$GUEST_LOG" | head -1)"

python3 "$VM_SCRIPTS/qmp-screendump.py" "$WORKDIR/qmp-b.sock" "$EVIDENCE/desktop-b.ppm" \
    >>"$GATE_LOG" 2>&1 || fail "QMP screendump of B failed"
sleep 3
ssh_a 'kill -9 "$(cat /tmp/rd18-connect.pid)"' >/dev/null 2>&1
wait_daemon_log ssh_b "$B_OFF" "session with $A_NAME" 30 \
    || { daemon_since ssh_b "$B_OFF" >>"$GATE_LOG" 2>&1; fail "B's session did not end"; }
SESS=$(grep "session with $A_NAME" <<<"$LAST_LOG" | tail -1)
FRAMES=$(grep -oE '[0-9]+ frames streamed' <<<"$SESS" | head -1 | awk '{print $1}')
[ "${FRAMES:-0}" -ge 1 ] || fail "no frames streamed over the mesh ($SESS)"
log "mesh session streamed frames: $SESS"

# ---------------------------------------------------------------- default deny
# The policy allows only the desk port over the mesh: SSH is refused, the desk
# port connects.
tcp_probe ssh_a "$B_MESH_IP" 22 "$EVIDENCE/deny-ssh.log"
grep -q "refused" "$EVIDENCE/deny-ssh.log" || { cat "$EVIDENCE/deny-ssh.log"; fail "SSH over the mesh was NOT refused (default-deny broken)"; }
tcp_probe ssh_a "$B_MESH_IP" "$DESKD_PORT" "$EVIDENCE/allow-desk.log"
grep -q "connected" "$EVIDENCE/allow-desk.log" || { cat "$EVIDENCE/allow-desk.log"; fail "the desk port over the mesh was refused"; }
log "default-deny holds: SSH refused, desk port allowed over the mesh"

# ---------------------------------------------------------------- pcap check
cap_stop() {  # sshfn pidfile
    local pid
    pid=$("$1" "cat $2 2>/dev/null")
    [ -n "$pid" ] && "$1" "kill '$pid' 2>/dev/null; true" >/dev/null 2>&1
    for _ in $(seq 1 20); do
        "$1" "kill -0 '$pid' 2>/dev/null" >/dev/null 2>&1 || break
        sleep 0.5
    done
}
cap_stop ssh_b /tmp/cap-lan.pid
cap_stop ssh_b /tmp/cap-wan.pid
cap_stop ssh_a /tmp/cap-wan.pid
pull_from_b /tmp/cap-lan.pcap "$EVIDENCE/lan.pcap" || fail "could not pull the LAN pcap"
python3 "$VM_SCRIPTS/mesh-pcap-check.py" "$EVIDENCE/lan.pcap" --mode mesh-lan \
    --ips "$A_IP" "$B_IP" --require-udp "$WG_PORT" >"$EVIDENCE/pcap-lan.log" 2>&1 \
    || { cat "$EVIDENCE/pcap-lan.log"; fail "LAN pcap rules violated"; }
log "LAN pcap: $(head -1 "$EVIDENCE/pcap-lan.log")"

pull_from_b /tmp/cap-wan.pcap "$EVIDENCE/wan-b.pcap" || fail "could not pull B's WAN pcap"
pull_from_a /tmp/cap-wan.pcap "$EVIDENCE/wan-a.pcap" || fail "could not pull A's WAN pcap"
python3 "$VM_SCRIPTS/mesh-pcap-check.py" "$EVIDENCE/wan-b.pcap" --mode mesh-wan >"$EVIDENCE/pcap-wan-b.log" 2>&1 \
    || { cat "$EVIDENCE/pcap-wan-b.log"; fail "B's WAN pcap rules violated"; }
python3 "$VM_SCRIPTS/mesh-pcap-check.py" "$EVIDENCE/wan-a.pcap" --mode mesh-wan >"$EVIDENCE/pcap-wan-a.log" 2>&1 \
    || { cat "$EVIDENCE/pcap-wan-a.log"; fail "A's WAN pcap rules violated"; }
log "WAN pcap: B $(head -1 "$EVIDENCE/pcap-wan-b.log"), A $(head -1 "$EVIDENCE/pcap-wan-a.log")"

# ---------------------------------------------------------------- PASS
{
    echo "rd18 mesh gate PASS"
    echo "date: $(date -Is)"
    echo "ISO: $ISO"
    echo "owner: pinned Headscale $(basename "$HS_BIN") on $OWNER_URL (loopback TLS, no public DERP - owner's embedded DERP only)"
    echo "members: A $A_IP (mesh $A_MESH_IP), B $B_IP (mesh $B_MESH_IP)"
    echo "policy: default-deny ACL from B's grant - $A_USER -> $B_USER:$DESKD_PORT only"
    echo "direct path: $(grep 'pong' "$EVIDENCE/ping-a-to-b.log" | head -1)"
    echo "mesh session: $SESS"
    echo "default-deny: SSH over the mesh refused, desk port allowed"
    echo "LAN pcap: $(head -1 "$EVIDENCE/pcap-lan.log")"
    echo "WAN pcap: B $(head -1 "$EVIDENCE/pcap-wan-b.log"), A $(head -1 "$EVIDENCE/pcap-wan-a.log")"
} >"$EVIDENCE/PASS"

log "ALL CHECKS PASSED - PASS written to $EVIDENCE/PASS"
exit 0