#!/bin/bash
# win-mesh-proof.sh (task rk3m, issue #5): prove the Windows half of the
# embedded mesh client against a real loopback Headscale. The owner's
# Headscale runs here (the pinned binary, sha256-verified), the two mesh nodes
# run as the 32-bit Windows proof program under wine, and they exchange bytes
# over the tailnet through the tailscale.dll the installer ships.
#
# The proof is the shipped binary: it links tailscale.dll by the exports the
# Rust crate uses, so a pass means the DLL rhYdesk ships really joins, listens,
# dials, accepts and closes on Windows.
#
# Usage: bash scripts/win-mesh-proof.sh [--keep]
set -eu

REPO_ROOT=$(cd "$(dirname "$0")/.." && pwd)
GO="${RHYDESK_GO:-/media/rhy/data/go-1.27.5/bin/go}"
CACHE="${RHYDESK_TSNET_CACHE:-/media/rhy/data/rhYdesk-tsnet}"
WIN_CC="${RHYDESK_WIN_CC_X86:-i686-w64-mingw32-gcc}"
DLLTOOL="${WIN_CC%gcc}dlltool"
WORK="$REPO_ROOT/target/rk3m-win-proof"
KEEP=0
[ "${1:-}" = "--keep" ] && KEEP=1

[ -x "$GO" ] || { echo "win-mesh-proof: no Go toolchain at $GO" >&2; exit 1; }
command -v "$WIN_CC" >/dev/null 2>&1 || { echo "win-mesh-proof: no $WIN_CC" >&2; exit 1; }
command -v wine >/dev/null 2>&1 || { echo "win-mesh-proof: no wine on PATH" >&2; exit 1; }
command -v openssl >/dev/null 2>&1 || { echo "win-mesh-proof: no openssl on PATH" >&2; exit 1; }

# The Windows ABI must exist first (scripts/build-tsnet.sh --only i686-windows).
ABI="$REPO_ROOT/build/tsnet/i686-windows"
[ -f "$ABI/tailscale.dll" ] || {
    echo "win-mesh-proof: no $ABI/tailscale.dll - run scripts/build-tsnet.sh --only i686-windows" >&2
    exit 1
}

# ---------------------------------------------------------------- the owner
rm -rf "$WORK"
mkdir -p "$WORK/owner/tls" "$WORK/state-a" "$WORK/state-b" "$WORK/bin"
OWNER="$WORK/owner"
TLS="$OWNER/tls"
CONTROL_PORT=18463
GRPC_PORT=18464
TEST_PORT=24593

openssl req -x509 -newkey rsa:2048 -nodes -days 2 \
    -keyout "$TLS/ca.key" -out "$TLS/ca.pem" -subj "/CN=rhydesk-mesh-ca" >/dev/null 2>&1
openssl req -newkey rsa:2048 -nodes -keyout "$TLS/key.pem" -out "$TLS/server.csr" \
    -subj "/CN=127.0.0.1" >/dev/null 2>&1
printf 'subjectAltName=IP:127.0.0.1,DNS:localhost\n' > "$TLS/san.ext"
openssl x509 -req -in "$TLS/server.csr" -CA "$TLS/ca.pem" -CAkey "$TLS/ca.key" \
    -CAcreateserial -out "$TLS/cert.pem" -days 2 -extfile "$TLS/san.ext" >/dev/null 2>&1
cp "$TLS/cert.pem" "$OWNER/cert.pem"
cp "$TLS/key.pem" "$OWNER/key.pem"

cat > "$OWNER/config.yaml" <<EOF
server_url: "https://127.0.0.1:$CONTROL_PORT"
listen_addr: "127.0.0.1:$CONTROL_PORT"
grpc_listen_addr: "127.0.0.1:$GRPC_PORT"
unix_socket: "$OWNER/headscale.sock"
noise:
  private_key_path: "$OWNER/noise.key"
prefixes:
  v4: 100.64.0.0/10
  v6: fd7a:115c:a1e0::/48
derp:
  server:
    enabled: true
    region_id: 999
    region_code: "rhydesk"
    region_name: "rhYdesk owner DERP"
    verify_clients: true
    stun_listen_addr: "127.0.0.1:13488"
    private_key_path: "$OWNER/derp_server_private.key"
    automatically_add_embedded_derp_region: true
dns:
  magic_dns: false
  override_local_dns: false
database:
  type: sqlite
  sqlite:
    path: "$OWNER/headscale.db"
policy:
  path: "$OWNER/policy.hujson"
tls_cert_path: "$OWNER/cert.pem"
tls_key_path: "$OWNER/key.pem"
EOF

cat > "$OWNER/policy.hujson" <<EOF
{
  "acls": [
    { "action": "accept", "proto": "tcp", "src": ["mesh-a@"], "dst": ["mesh-b@:$TEST_PORT"] },
    { "action": "accept", "proto": "tcp", "src": ["mesh-b@"], "dst": ["mesh-a@:$TEST_PORT"] }
  ]
}
EOF

HEADSCALE_DIR="$REPO_ROOT/target/headscale"
bash "$REPO_ROOT/scripts/fetch-headscale.sh" "$HEADSCALE_DIR" >/dev/null 2>&1
ASSET=$(sed -n 's/^asset = //p' "$REPO_ROOT/crates/rhydesk-mesh/headscale.pin" | head -1)
HEADSCALE="$HEADSCALE_DIR/$ASSET"
[ -f "$HEADSCALE" ] || { echo "win-mesh-proof: no $HEADSCALE" >&2; exit 1; }

"$HEADSCALE" -c "$OWNER/config.yaml" serve > "$WORK/headscale.log" 2>&1 &
HEADSCALE_PID=$!
cleanup() {
    kill "$HEADSCALE_PID" 2>/dev/null || true
    wait "$HEADSCALE_PID" 2>/dev/null || true
    [ "$KEEP" = "1" ] || rm -rf "$WORK"
}
trap cleanup EXIT

for _ in $(seq 1 120); do
    "$HEADSCALE" -c "$OWNER/config.yaml" -o json users list >/dev/null 2>&1 && break
    sleep 0.5
done

cli() { "$HEADSCALE" -c "$OWNER/config.yaml" -o json "$@"; }
user_id() { cli users create "$1" | sed -n 's/.*"id":[[:space:]]*\([0-9]*\).*/\1/p' | head -1; }
preauth() { cli preauthkeys create --user "$(user_id "$1")" --expiration 24h | sed -n 's/.*"key":[[:space:]]*"\([^"]*\)".*/\1/p' | head -1; }
KEY_A=$(preauth mesh-a)
KEY_B=$(preauth mesh-b)
[ -n "$KEY_A" ] && [ -n "$KEY_B" ] || { echo "win-mesh-proof: no preauth keys" >&2; exit 1; }

# ---------------------------------------------------------------- the proof
PROOF="$WORK/bin/proof"
cp "$ABI/tailscale.dll" "$ABI/tailscale.lib" "$ABI/tailscale.h" "$WORK/bin/"
# Wine's iphlpapi lacks the MIB entry points tsnet's monitor needs; the shim
# beside the program stands in for them (real Windows needs none of this).
env GOTOOLCHAIN=local GOPATH="$CACHE/gopath" GOMODCACHE="$CACHE/gomodcache" \
    GOCACHE="$CACHE/gocache-win-proof" CGO_ENABLED=1 GOOS=windows GOARCH=386 \
    CC="$WIN_CC" "$WIN_CC" -shared -o "$WORK/bin/iphlpapi.dll" \
    "$REPO_ROOT/crates/rhydesk-tsnet/windows/proof/iphlpapi.def" \
    "$REPO_ROOT/crates/rhydesk-tsnet/windows/proof/iphlpapi_shim.c" -liphlpapi -lkernel32 -lws2_32
# The c-shared build's own header carries the exports the proof calls; the
# pinned source's tailscale.h only describes the Unix C wrapper.
cp "$ABI/tailscale.dll.h" "$WORK/bin/proof.h"
mkdir -p "$WORK/src"
cp "$REPO_ROOT/crates/rhydesk-tsnet/windows/proof/main.go" "$WORK/src/"
cat > "$WORK/src/go.mod" <<EOF
module rhydeskwinproof

go 1.27
EOF
(
    cd "$WORK/src"
    env GOTOOLCHAIN=local GOPATH="$CACHE/gopath" GOMODCACHE="$CACHE/gomodcache" \
        GOCACHE="$CACHE/gocache-win-proof" CGO_ENABLED=1 GOOS=windows GOARCH=386 \
        CC="$WIN_CC" CGO_CFLAGS="-I$WORK/bin" CGO_LDFLAGS="-L$WORK/bin -ltailscale" \
        "$GO" build -o "$PROOF.exe" .
)
cp "$ABI/tailscale.dll" "$WORK/bin/"

export SSL_CERT_FILE="$TLS/ca.pem"
# Wine's iphlpapi has no InitializeIpInterfaceEntry, which tsnet's logtail
# transport pulls in through netmon; the knob skips that transport. Real Windows
# has the procedure, so this only stands in for the wine proof.
export TS_NO_LOGS_NO_SUPPORT=1
export WINEDEBUG=-all
export WINEDLLOVERRIDES="mscoree,mshtml="
wine "$WORK/bin/proof.exe" "$WORK/state-a" "$WORK/state-b" "https://127.0.0.1:$CONTROL_PORT" \
    "$KEY_A" "$KEY_B" "$TEST_PORT"