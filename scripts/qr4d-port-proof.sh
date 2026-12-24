#!/bin/bash
# qr4d-port-proof.sh (task qr4d, issue #40 step 3): prove no test, example or
# tool dials the real rhYdesk ports. Inside a network namespace with loopback
# and a LAN address (so lan_ipv4 has a real interface), listeners on
# 127.0.0.1:21001 (sessions) and 127.0.0.1:21002 (the app's control channel)
# count every connection made during the whole workspace test run. Zero means
# every test dials an injected ephemeral port; a nonzero count names the port
# something reached.
#
# Usage: bash scripts/qr4d-port-proof.sh
set -eu

REPO_ROOT=$(cd "$(dirname "$0")/.." && pwd)
COUNT_DIR="$REPO_ROOT/target/qr4d-port-proof"
rm -rf "$COUNT_DIR"
mkdir -p "$COUNT_DIR"

cat > "$COUNT_DIR/listen.py" <<'EOF'
import socket, sys, threading, time

port = int(sys.argv[1])
count_file = sys.argv[2]
peer_file = sys.argv[3]
sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
sock.bind(("127.0.0.1", port))
sock.listen(128)
count = 0
lock = threading.Lock()


def accept_loop():
    global count
    while True:
        try:
            conn, peer = sock.accept()
        except OSError:
            return
        with lock:
            count += 1
            n = count
        conn.close()
        with open(count_file, "w") as f:
            f.write(str(n))
        with open(peer_file, "a") as f:
            f.write(f"{peer[0]}:{peer[1]}\n")


threading.Thread(target=accept_loop, daemon=True).start()
while True:
    time.sleep(1)
EOF

unshare -Urn bash -c "
ip link set lo up
ip addr add 10.0.0.5/24 dev lo
python3 '$COUNT_DIR/listen.py' 21001 '$COUNT_DIR/count-21001' '$COUNT_DIR/peers-21001' &
python3 '$COUNT_DIR/listen.py' 21002 '$COUNT_DIR/count-21002' '$COUNT_DIR/peers-21002' &
sleep 1
cd '$REPO_ROOT'
RHYDESK_REQUIRE_XVFB=1 RUSTC=/usr/bin/rustc RUSTDOC=/usr/bin/rustdoc /usr/bin/cargo test --workspace
"
TEST_EXIT=$?

C1=$(cat "$COUNT_DIR/count-21001" 2>/dev/null || echo missing)
C2=$(cat "$COUNT_DIR/count-21002" 2>/dev/null || echo missing)
echo "connections to 127.0.0.1:21001 during the whole test run: $C1"
echo "connections to 127.0.0.1:21002 during the whole test run: $C2"
[ "$C1" = "0" ] && [ "$C2" = "0" ] || { echo "qr4d-port-proof: a real port was dialled" >&2; exit 1; }
echo "qr4d-port-proof: zero connections, every test dials an injected port"
exit "$TEST_EXIT"