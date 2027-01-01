#!/bin/bash
# netlab.sh — unprivileged network lab for rhYdesk (task rz1, issue #41).
#
# Builds host, client and phone — each behind its own router — out of user
# namespaces (unshare -Urnm), veth and nftables. No sudo, nothing of the real
# network touched. Router kinds: cone, address-restricted, port-restricted,
# symmetric, double NAT, UDP blocked, IPv6 on one or both sides, UPnP/PCP on
# or off. Every kind is proved by its own check (probe.py classification).
#
# Usage:
#   bash scripts/netlab.sh --selftest   prove every router kind (fast)
#   bash scripts/netlab.sh --table      real rhYdesk runs per scenario
#   bash scripts/netlab.sh --keep       leave the namespaces alive for poking
#
# Logs land in build/netlab/. The CLI binary is built first if missing.
set -euo pipefail

# Run the whole lab inside one user+net namespace so every child namespace is
# owned by the same user ns and nsenter works unprivileged. Nested children
# then use `unshare -nm` (no -U) to stay in this user ns.
if [ "${NETLAB_INSIDE:-}" != "1" ]; then
  export NETLAB_INSIDE=1
  exec unshare -Urnm bash ${NETLAB_TRACE:+-x} "$0" "$@"
fi

REPO=$(cd "$(dirname "$0")/.." && pwd)
BUILD="$REPO/build/netlab"
NETLAB="$REPO/scripts/netlab"
NFT=/usr/sbin/nft
CLI="$REPO/target/debug/rhydesk"
DAEMON="$REPO/target/debug/rhydeskd"
PIDS="$BUILD/pids"
LOGS="$BUILD/logs"
mkdir -p "$PIDS" "$LOGS" "$BUILD/data" "$BUILD/home"

if [ ! -x "$CLI" ]; then
  RUSTC=/usr/bin/rustc RUSTDOC=/usr/bin/rustdoc /usr/bin/cargo build -p rhydesk-cli
fi
if [ ! -x "$DAEMON" ]; then
  RUSTC=/usr/bin/rustc RUSTDOC=/usr/bin/rustdoc /usr/bin/cargo build -p rhydesk-daemon
fi
# The private DHT for the meeting scenario (task dp5 step 5): a bench binary of
# N frostwire nodes, seeded from each other, never from the public DHT.
DHTNET="$REPO/target/debug/rhydesk-dht-net"
if [ ! -x "$DHTNET" ]; then
  RUSTC=/usr/bin/rustc RUSTDOC=/usr/bin/rustdoc /usr/bin/cargo build -p rhydesk-meeting --bin rhydesk-dht-net
fi
PROBE="$REPO/target/debug/rhydesk-meeting-probe"
if [ ! -x "$PROBE" ]; then
  RUSTC=/usr/bin/rustc RUSTDOC=/usr/bin/rustdoc /usr/bin/cargo build -p rhydesk-meeting --bin rhydesk-meeting-probe
fi

# ---------------------------------------------------------------- namespaces
ns_start() {
  local name=$1
  # unshare creates the net ns first, then bash records its pid, so nsx never
  # enters a half-created namespace.
  setsid -f unshare -nm bash -c "echo \$\$ > '$PIDS/$name'; exec sleep infinity" </dev/null >/dev/null 2>&1
  local t=0
  while [ ! -s "$PIDS/$name" ] && [ "$t" -lt 150 ]; do sleep 0.1; t=$((t+1)); done
  [ -s "$PIDS/$name" ] || { echo "netlab: namespace $name failed to start" >&2; exit 1; }
  # Gate on the net ns actually being enterable before the caller configures it.
  t=0
  while ! nsenter -t "$(cat "$PIDS/$name")" -n true 2>/dev/null && [ "$t" -lt 50 ]; do sleep 0.1; t=$((t+1)); done
}

nsx() {
  local name=$1; shift
  nsenter -t "$(cat "$PIDS/$name")" -n -- bash -c "$*"
}

ns_kill_all() {
  local f alive t
  for f in "$PIDS"/*; do
    [ -f "$f" ] && kill "$(cat "$f")" 2>/dev/null || true
  done
  # The daemons and share listeners are started as children of this shell, so
  # they outlive their namespace and keep the ports and the daemon's single
  # instance lock; they are killed here so the next run starts clean.
  pkill -x rhydeskd 2>/dev/null || true
  pkill -x rhydesk 2>/dev/null || true
  # Wait for the old namespace holders to actually exit before rebuilding.
  t=0
  while [ "$t" -lt 50 ]; do
    alive=0
    for f in "$PIDS"/*; do
      [ -f "$f" ] && kill -0 "$(cat "$f")" 2>/dev/null && alive=1
    done
    [ "$alive" -eq 0 ] && break
    sleep 0.1; t=$((t+1))
  done
  rm -f "$PIDS"/*
}

# wire <nsA> <ifA-created-in-A> <nsB> <ifB-moved-to-B> [extra ignored]
wire() {
  nsx "$1" "ip link add $2 type veth peer name $4"
  nsx "$1" "ip link set $4 netns $(cat "$PIDS/$3")"
  nsx "$3" "ip link set $4 up"
}

# ---------------------------------------------------------------- topology
# internet: 10.77.0.0/24 (gw .1), servers S1 .10 S2 .11 S3 .12, v6 fd77::/64
# host:     router WAN 10.77.0.2, LAN 10.10.1.0/24 (host .5), v6 fd10::/64
# client:   router WAN 10.77.0.3, LAN 10.20.1.0/24 (client .5), v6 fd20::/64
# phone:    router WAN 10.77.0.4, LAN 10.30.1.0/24 (phone .5)
# provider: WAN 10.77.0.5, LAN 10.21.1.0/24 (home router WAN .2)

setup_internet() {
  [ -s "$PIDS/internet" ] || ns_start internet
  nsx internet "
    ip link set lo up
    ip link add br0 type bridge
    ip link set br0 up
    ip addr add 10.77.0.1/24 dev br0
    ip addr add 10.77.0.10/32 dev br0
    ip addr add 10.77.0.11/32 dev br0
    ip addr add 10.77.0.12/32 dev br0
    ip -6 addr add fd77::1/64 dev br0 nodad
    ip -6 route add fd10::/64 via fd77::2
    ip -6 route add fd20::/64 via fd77::3
    /sbin/sysctl -w net.ipv4.ip_forward=1 net.ipv6.conf.all.forwarding=1 net.ipv4.conf.all.rp_filter=0
    nohup python3 $NETLAB/probe.py --role server --bind 10.77.0.10 --udp 5000 --tcp 7000 >$LOGS/server-s1.log 2>&1 &
    nohup python3 $NETLAB/probe.py --role server --bind 10.77.0.11 --udp 5000 --tcp 7001 >$LOGS/server-s2.log 2>&1 &
    nohup python3 $NETLAB/probe.py --role server --bind 10.77.0.12 --udp 5000 --tcp 7002 >$LOGS/server-s3.log 2>&1 &
  "
  # Wait until S1 actually answers, so the first probe never races startup.
  local t=0
  while [ "$t" -lt 40 ]; do
    nsx internet "python3 -c \"import socket;s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM);s.settimeout(0.3);s.sendto(b'PING',('10.77.0.10',5000));s.recvfrom(64)\"" >/dev/null 2>&1 && break
    sleep 0.1; t=$((t+1))
  done
  return 0
}

# wan_link <internet_if> <router_ns>: veth from internet's br0 to the router's weth.
wan_link() {
  nsx internet "ip link add $1 type veth peer name weth"
  nsx internet "ip link set weth netns $(cat "$PIDS/$2")"
  nsx internet "ip link set $1 master br0; ip link set $1 up"
  nsx "$2" "ip link set weth up"
}

# router_base <ns> <wan_ip> <wan_v6|-> <lan_ip> <lan_v6|-> <node_default_gw>
router_base() {
  local ns=$1 wan=$2 wv6=$3 lan=$4 lv6=$5
  nsx "$ns" "
    ip link set lo up
    ip addr add $wan/24 dev weth
    if [ '$wv6' != '-' ]; then ip -6 addr add $wv6/64 dev weth nodad; fi
    ip addr add $lan/24 dev leth
    if [ '$lv6' != '-' ]; then ip -6 addr add $lv6/64 dev leth nodad; fi
    ip link set weth up; ip link set leth up
    if [ '$wv6' != '-' ]; then ip -6 route add default via fd77::1; fi
    /sbin/sysctl -w net.ipv4.ip_forward=1 net.ipv6.conf.all.forwarding=1 net.ipv4.conf.all.rp_filter=0
    $NFT add table inet r
    $NFT add chain inet r nat \"{ type nat hook postrouting priority 0; }\"
    $NFT add chain inet r prt \"{ type nat hook prerouting priority 0; }\"
    $NFT add chain inet r fw \"{ type filter hook forward priority 0; }\"
  "
}

node_base() {
  local ns=$1 ip=$2 gw=$3 v6=$4 v6gw=${5:--}
  nsx "$ns" "
    ip link set lo up
    ip addr add $ip/24 dev eth0
    if [ '$v6' != '-' ]; then ip -6 addr add $v6/64 dev eth0 nodad; fi
    ip link set eth0 up
    ip route add default via $gw
    if [ '$v6' != '-' ] && [ '$v6gw' != '-' ]; then ip -6 route add default via $v6gw; fi
  "
}

nat_base_rules() {
  local ns=$1 wanip=$2 nodeip=$3 no_share=${4:-0}
  local share_rule=""
  # The honest case: no home router forwards anything, so the WAN port stays
  # closed and a dial from the internet times out. The forwarded case
  # (NETLAB_FORWARD=1) is the separate "router forwards the port" table: what
  # rung 3 (the router opening the way itself) builds towards.
  if [ "$no_share" != "1" ] && [ "${NETLAB_FORWARD:-0}" = "1" ]; then
    # 21000 is the one-use pairing (share) listener, 21001 the daemon that
    # serves sessions (what `connect` speaks). Both must reach the node.
    share_rule="$NFT add rule inet r prt iifname weth tcp dport 21000 dnat ip to $nodeip:21000
    $NFT add rule inet r prt iifname weth tcp dport 21001 dnat ip to $nodeip:21001"
  fi
  nsx "$ns" "
    $NFT add rule inet r nat oifname weth ip protocol udp snat ip to $wanip:41000
    $NFT add rule inet r nat oifname weth masquerade
    $NFT add rule inet r prt iifname weth udp dport 41000 dnat ip to $nodeip:40000
    $share_rule
    $NFT add rule inet r fw iifname leth oifname weth accept
    $NFT add rule inet r fw iifname weth oifname leth accept
  "
}

# ---------------------------------------------------------------- scenarios
sc_cone() {
  for n in internet rhost rclient rphone host client phone; do ns_start "$n"; done
  setup_internet
  wan_link veth-ir rhost
  wire rhost leth host eth0
  wan_link veth-cr rclient
  wire rclient leth client eth0
  wan_link veth-pr rphone
  wire rphone leth phone eth0
  router_base rhost 10.77.0.2 - 10.10.1.1 -
  router_base rclient 10.77.0.3 - 10.20.1.1 -
  router_base rphone 10.77.0.4 - 10.30.1.1 -
  nat_base_rules rhost 10.77.0.2 10.10.1.5
  nat_base_rules rclient 10.77.0.3 10.20.1.5
  nat_base_rules rphone 10.77.0.4 10.30.1.5
  node_base host 10.10.1.5 10.10.1.1 -
  node_base client 10.20.1.5 10.20.1.1 -
  node_base phone 10.30.1.5 10.30.1.1 -
}

sc_restricted() {
  sc_cone
  # Rebuild rclient's forward chain so the filter precedes the blanket accept.
  nsx rclient "
    $NFT flush chain inet r fw
    $NFT add rule inet r fw iifname weth oifname leth udp dport 40000 ip saddr { 10.77.0.10, 10.77.0.11 } accept
    $NFT add rule inet r fw iifname weth oifname leth udp dport 40000 drop
    $NFT add rule inet r fw iifname leth oifname weth accept
    $NFT add rule inet r fw iifname weth oifname leth accept
  "
}

sc_port_restricted() {
  sc_cone
  nsx rclient "
    $NFT flush chain inet r fw
    $NFT add rule inet r fw iifname weth oifname leth udp dport 40000 ip saddr 10.77.0.10 udp sport 5000 accept
    $NFT add rule inet r fw iifname weth oifname leth udp dport 40000 ip saddr 10.77.0.11 udp sport 5000 accept
    $NFT add rule inet r fw iifname weth oifname leth udp dport 40000 drop
    $NFT add rule inet r fw iifname leth oifname weth accept
    $NFT add rule inet r fw iifname weth oifname leth accept
  "
}

sc_symmetric() {
  for n in internet rhost rclient rphone host client phone; do ns_start "$n"; done
  setup_internet
  wan_link veth-ir rhost
  wire rhost leth host eth0
  wan_link veth-cr rclient
  wire rclient leth client eth0
  wan_link veth-pr rphone
  wire rphone leth phone eth0
  router_base rhost 10.77.0.2 - 10.10.1.1 -
  router_base rphone 10.77.0.4 - 10.30.1.1 -
  nsx rclient "
    ip link set lo up
    ip addr add 10.77.0.3/24 dev weth
    ip addr add 10.20.1.1/24 dev leth
    ip link set weth up; ip link set leth up
    /sbin/sysctl -w net.ipv4.ip_forward=1 net.ipv4.conf.all.rp_filter=0
    $NFT add table inet r
    $NFT add chain inet r nat \"{ type nat hook postrouting priority 0; }\"
    $NFT add chain inet r prt \"{ type nat hook prerouting priority 0; }\"
    $NFT add chain inet r fw \"{ type filter hook forward priority 0; }\"
    $NFT add rule inet r nat oifname weth ip protocol udp ip daddr 10.77.0.10 snat ip to 10.77.0.3:30001
    $NFT add rule inet r nat oifname weth ip protocol udp ip daddr 10.77.0.11 snat ip to 10.77.0.3:30002
    $NFT add rule inet r nat oifname weth masquerade
    $NFT add rule inet r fw iifname weth oifname leth udp dport 40000 ip saddr 10.77.0.10 udp sport 5000 accept
    $NFT add rule inet r fw iifname weth oifname leth udp dport 40000 ip saddr 10.77.0.11 udp sport 5000 accept
    $NFT add rule inet r fw iifname weth oifname leth udp dport 40000 drop
    $NFT add rule inet r fw iifname leth oifname weth accept
    $NFT add rule inet r fw iifname weth oifname leth accept
  "
  nat_base_rules rhost 10.77.0.2 10.10.1.5
  node_base host 10.10.1.5 10.10.1.1 -
  node_base client 10.20.1.5 10.20.1.1 -
  node_base phone 10.30.1.5 10.30.1.1 -
}

sc_double_nat() {
  for n in internet rhost rclient rphone provider host client phone; do ns_start "$n"; done
  setup_internet
  wan_link veth-ir rhost
  wire rhost leth host eth0
  wire provider leth rclient weth
  wan_link veth-pv provider
  wire rclient leth client eth0
  wan_link veth-pr rphone
  wire rphone leth phone eth0
  router_base rhost 10.77.0.2 - 10.10.1.1 -
  router_base rphone 10.77.0.4 - 10.30.1.1 -
  router_base provider 10.77.0.5 - 10.21.1.1 -
  # home (client) router sits on the provider's LAN
  nsx rclient "
    ip link set lo up
    ip addr add 10.21.1.2/24 dev weth
    ip addr add 10.20.1.1/24 dev leth
    ip link set weth up; ip link set leth up
    /sbin/sysctl -w net.ipv4.ip_forward=1 net.ipv4.conf.all.rp_filter=0
    ip route add default via 10.21.1.1
    $NFT add table inet r
    $NFT add chain inet r nat \"{ type nat hook postrouting priority 0; }\"
    $NFT add chain inet r prt \"{ type nat hook prerouting priority 0; }\"
    $NFT add chain inet r fw \"{ type filter hook forward priority 0; }\"
    $NFT add rule inet r nat oifname weth masquerade
    $NFT add rule inet r prt iifname weth udp dport 40000 dnat ip to 10.20.1.5:40000
    $NFT add rule inet r fw iifname weth oifname leth udp dport 40000 accept
    $NFT add rule inet r fw iifname leth oifname weth accept
    $NFT add rule inet r fw iifname weth oifname leth accept
  "
  nsx provider "
    $NFT add rule inet r nat oifname weth masquerade
    $NFT add rule inet r prt iifname weth udp dport 40000 dnat ip to 10.21.1.2:40000
    $NFT add rule inet r fw iifname weth oifname leth udp dport 40000 accept
    $NFT add rule inet r fw iifname leth oifname weth accept
    $NFT add rule inet r fw iifname weth oifname leth accept
    ip route add 10.20.1.0/24 via 10.21.1.2
  "
  nat_base_rules rhost 10.77.0.2 10.10.1.5
  node_base host 10.10.1.5 10.10.1.1 -
  node_base client 10.20.1.5 10.20.1.1 -
  node_base phone 10.30.1.5 10.30.1.1 -
}

sc_udp_blocked() {
  sc_cone
  nsx rclient "
    $NFT flush chain inet r fw
    $NFT add rule inet r fw iifname leth oifname weth meta l4proto udp drop
    $NFT add rule inet r fw iifname weth oifname leth meta l4proto udp drop
    $NFT add rule inet r fw iifname leth oifname weth accept
    $NFT add rule inet r fw iifname weth oifname leth accept
  "
}

sc_ipv6_one() {
  for n in internet rhost rclient rphone host client phone; do ns_start "$n"; done
  setup_internet
  wan_link veth-ir rhost
  wire rhost leth host eth0
  wan_link veth-cr rclient
  wire rclient leth client eth0
  wan_link veth-pr rphone
  wire rphone leth phone eth0
  router_base rhost 10.77.0.2 fd77::2 10.10.1.1 fd10::1
  router_base rclient 10.77.0.3 - 10.20.1.1 -
  router_base rphone 10.77.0.4 - 10.30.1.1 -
  nat_base_rules rhost 10.77.0.2 10.10.1.5
  nat_base_rules rclient 10.77.0.3 10.20.1.5
  nat_base_rules rphone 10.77.0.4 10.30.1.5
  node_base host 10.10.1.5 10.10.1.1 fd10::5 fd10::1
  node_base client 10.20.1.5 10.20.1.1 - -
  node_base phone 10.30.1.5 10.30.1.1 - -
}

sc_ipv6_both() {
  for n in internet rhost rclient rphone host client phone; do ns_start "$n"; done
  setup_internet
  wan_link veth-ir rhost
  wire rhost leth host eth0
  wan_link veth-cr rclient
  wire rclient leth client eth0
  wan_link veth-pr rphone
  wire rphone leth phone eth0
  router_base rhost 10.77.0.2 fd77::2 10.10.1.1 fd10::1
  router_base rclient 10.77.0.3 fd77::3 10.20.1.1 fd20::1
  router_base rphone 10.77.0.4 - 10.30.1.1 -
  nat_base_rules rhost 10.77.0.2 10.10.1.5
  nat_base_rules rclient 10.77.0.3 10.20.1.5
  nat_base_rules rphone 10.77.0.4 10.30.1.5
  node_base host 10.10.1.5 10.10.1.1 fd10::5 fd10::1
  node_base client 10.20.1.5 10.20.1.1 fd20::5 fd20::1
  node_base phone 10.30.1.5 10.30.1.1 - -
}

sc_upnp_on() {
  sc_cone
  # The stand-in routers (WAN addresses passed so their PCP answers carry the
  # right external address). The app asks them itself — `share` opens 21000 and
  # the daemon opens 21001 on its tick (task rz2 step 4) — so no manual PCP
  # packet here; the stand-in log proves the app's request really landed.
  nsx rhost "nohup python3 $NETLAB/upnp-standin.py 10.10.1.1 10.77.0.2 $NFT >$LOGS/upnp-host.log 2>&1 &"
  nsx rclient "nohup python3 $NETLAB/upnp-standin.py 10.20.1.1 10.77.0.3 $NFT >$LOGS/upnp-client.log 2>&1 &"
  sleep 0.5
}

# upnp-off: cone NAT, no UPnP/PCP daemon, no manual mapping -> WAN 21000 stays closed.
sc_upnp_off() {
  for n in internet rhost rclient rphone host client phone; do ns_start "$n"; done
  setup_internet
  wan_link veth-ir rhost
  wire rhost leth host eth0
  wan_link veth-cr rclient
  wire rclient leth client eth0
  wan_link veth-pr rphone
  wire rphone leth phone eth0
  router_base rhost 10.77.0.2 - 10.10.1.1 -
  router_base rclient 10.77.0.3 - 10.20.1.1 -
  router_base rphone 10.77.0.4 - 10.30.1.1 -
  nat_base_rules rhost 10.77.0.2 10.10.1.5 1
  nat_base_rules rclient 10.77.0.3 10.20.1.5 1
  nat_base_rules rphone 10.77.0.4 10.30.1.5 1
  node_base host 10.10.1.5 10.10.1.1 -
  node_base client 10.20.1.5 10.20.1.1 -
  node_base phone 10.30.1.5 10.30.1.1 -
}

sc_same_lan() {
  for n in internet rlan host client phone; do ns_start "$n"; done
  setup_internet
  nsx rlan "
    ip link set lo up
    ip link add br0 type bridge
    ip link set br0 up
    ip addr add 10.10.1.1/24 dev br0
    ip link add veth-h type veth peer name hostv
    ip link add veth-c type veth peer name clientv
    ip link add veth-p type veth peer name phonev
    ip link set veth-h up; ip link set veth-c up; ip link set veth-p up
    ip link set veth-h master br0; ip link set veth-c master br0; ip link set veth-p master br0
    /sbin/sysctl -w net.ipv4.ip_forward=1 net.ipv4.conf.all.rp_filter=0
    $NFT add table inet r
    $NFT add chain inet r nat \"{ type nat hook postrouting priority 0; }\"
    $NFT add chain inet r prt \"{ type nat hook prerouting priority 0; }\"
    $NFT add chain inet r fw \"{ type filter hook forward priority 0; }\"
    $NFT add rule inet r nat oifname weth masquerade
    $NFT add rule inet r fw iifname br0 oifname weth accept
    $NFT add rule inet r fw iifname weth oifname br0 accept
  "
  nsx rlan "ip link set hostv netns $(cat "$PIDS/host"); ip link set clientv netns $(cat "$PIDS/client"); ip link set phonev netns $(cat "$PIDS/phone")"
  nsx host "ip link set lo up; ip link set hostv name eth0; ip link set eth0 up; ip addr add 10.10.1.5/24 dev eth0; ip route add default via 10.10.1.1"
  nsx client "ip link set lo up; ip link set clientv name eth0; ip link set eth0 up; ip addr add 10.10.1.6/24 dev eth0; ip route add default via 10.10.1.1"
  nsx phone "ip link set lo up; ip link set phonev name eth0; ip link set eth0 up; ip addr add 10.10.1.7/24 dev eth0; ip route add default via 10.10.1.1"
  wan_link veth-ir rlan
  nsx rlan "ip addr add 10.77.0.6/24 dev weth; ip link set weth up"
}

# ---------------------------------------------------------------- checks
check_probe() { # check_probe <ns> <expect-class> [extra args]
  local ns=$1 expect=$2; shift 2
  local out class t=0
  # Warm ARP + the NAT mapping so the first real probe never races.
  nsx "$ns" "python3 -c \"import socket;s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM);s.sendto(b'PING',('10.77.0.10',5000))\"" >/dev/null 2>&1 || true
  sleep 0.2
  while [ "$t" -lt 3 ]; do
    out=$(nsx "$ns" "python3 $NETLAB/probe.py --role node --server 10.77.0.10:5000 --server 10.77.0.11:5000 --server 10.77.0.12:5000 --local-port 40000 $*")
    class=$(echo "$out" | sed -n 's/^CLASS //p')
    [ "$class" = "$expect" ] && { echo "$out"; return 0; }
    sleep 0.5; t=$((t+1))
  done
  echo "$out"
  return 1
}

check_selftest() {
  local fail=0
  run_case() {
    local name=$1; shift
    ns_kill_all
    echo "== $name"
    if "$@"; then echo "PASS $name"; else echo "FAIL $name"; fail=1; fi
  }

  run_case cone sc_cone
  check_probe client cone || fail=1

  run_case restricted sc_restricted
  check_probe client restricted || fail=1

  run_case port-restricted sc_port_restricted
  check_probe client port-restricted || fail=1

  run_case symmetric sc_symmetric
  check_probe client symmetric || fail=1

  run_case double-nat sc_double_nat
  local out; out=$(nsx client "python3 $NETLAB/probe.py --role node --server 10.77.0.10:5000 --server 10.77.0.11:5000 --server 10.77.0.12:5000 --local-port 40000") || true
  echo "$out"
  echo "$out" | grep -q "MAP1 10.77.0.5:" && echo "$out" | grep -q "CLASS cone" || { echo "FAIL double-nat (source not provider WAN)"; fail=1; }

  run_case udp-blocked sc_udp_blocked
  local out; out=$(nsx client "python3 $NETLAB/probe.py --role node --server 10.77.0.10:5000 --server 10.77.0.11:5000 --server 10.77.0.12:5000 --local-port 40000 --tcp-check 10.77.0.10:7000 --udp-dead 10.77.0.10:5000") || true
  echo "$out"
  echo "$out" | grep -q "UDP DEAD" && echo "$out" | grep -q "TCP OK" || { echo "FAIL udp-blocked"; fail=1; }

  run_case ipv6-one sc_ipv6_one
  nsx host "nohup python3 -c \"import socket; s=socket.socket(socket.AF_INET6, socket.SOCK_DGRAM); s.bind(('::',40000)); d,a=s.recvfrom(100); open('$LOGS/v6-one.txt','w').write(d.decode())\" >/dev/null 2>&1 &"
  sleep 0.5
  local v6t=0
  while [ ! -s "$LOGS/v6-one.txt" ] && [ "$v6t" -lt 6 ]; do
    nsx internet "python3 -c \"import socket; s=socket.socket(socket.AF_INET6, socket.SOCK_DGRAM); s.sendto(b'v6probe', ('fd10::5',40000))\"" >/dev/null 2>&1
    sleep 0.4; v6t=$((v6t+1))
  done
  grep -q v6probe "$LOGS/v6-one.txt" 2>/dev/null && echo "PASS ipv6-one (internet reaches host v6)" || { echo "FAIL ipv6-one"; fail=1; }
  nsx client "ip -6 addr show scope global" | grep -q fd20 && { echo "FAIL ipv6-one (client should have no global v6)"; fail=1; }

  run_case ipv6-both sc_ipv6_both
  nsx host "nohup python3 -c \"import socket; s=socket.socket(socket.AF_INET6, socket.SOCK_DGRAM); s.bind(('::',40000)); d,a=s.recvfrom(100); open('$LOGS/v6-both.txt','w').write(d.decode())\" >/dev/null 2>&1 &"
  sleep 0.5
  v6t=0
  while [ ! -s "$LOGS/v6-both.txt" ] && [ "$v6t" -lt 6 ]; do
    nsx client "python3 -c \"import socket; s=socket.socket(socket.AF_INET6, socket.SOCK_DGRAM); s.sendto(b'v6probe', ('fd10::5',40000))\"" >/dev/null 2>&1
    sleep 0.4; v6t=$((v6t+1))
  done
  grep -q v6probe "$LOGS/v6-both.txt" 2>/dev/null && echo "PASS ipv6-both (client reaches host v6 direct)" || { echo "FAIL ipv6-both"; fail=1; }

  run_case upnp-on sc_upnp_on
  # No app runs in the self-test: send the PCP request the app would send —
  # the RFC 6887 60-byte MAP packet (issue #44): 24-byte header (version,
  # opcode, reserved, lifetime, the client's IPv4-mapped address), then the
  # 12-byte nonce, protocol + reserved, the two ports and the 16-byte
  # suggested external address.
  nsx host "python3 - <<'EOF'
import socket, struct
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
pkt = bytes([2,1,0,0]) + struct.pack('>I',3600) + b'\x00'*10 + b'\xff\xff' + socket.inet_aton('10.10.1.5') + b'\x00'*12 + bytes([6,0,0,0]) + struct.pack('>H',21000) + struct.pack('>H',21000) + b'\x00'*16
assert len(pkt) == 60
s.sendto(pkt, ('10.10.1.1', 5351))
EOF"
  nsx client "python3 - <<'EOF'
import socket, struct
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
pkt = bytes([2,1,0,0]) + struct.pack('>I',3600) + b'\x00'*10 + b'\xff\xff' + socket.inet_aton('10.20.1.5') + b'\x00'*12 + bytes([6,0,0,0]) + struct.pack('>H',21000) + struct.pack('>H',21000) + b'\x00'*16
assert len(pkt) == 60
s.sendto(pkt, ('10.20.1.1', 5351))
EOF"
  sleep 0.5
  grep -q "PCP MAPPING ext=21000" "$LOGS/upnp-host.log" && grep -q "PCP MAPPING ext=21000" "$LOGS/upnp-client.log" || { echo "FAIL upnp-on (no mapping added)"; fail=1; }
  nsx host "nohup python3 -c \"import socket; s=socket.socket(); s.bind(('0.0.0.0',21000)); s.listen(1); c,_=s.accept(); c.sendall(b'HERE')\" >/dev/null 2>&1 &"
  nsx client "nohup python3 -c \"import socket; s=socket.socket(); s.bind(('0.0.0.0',21000)); s.listen(1); c,_=s.accept(); c.sendall(b'HERE')\" >/dev/null 2>&1 &"
  sleep 0.3
  nsx internet "python3 -c \"import socket; s=socket.create_connection(('10.77.0.2',21000),3); print(s.recv(8))\"" | grep -q HERE && echo "PASS upnp-on (host WAN port open)" || { echo "FAIL upnp-on host"; fail=1; }
  nsx internet "python3 -c \"import socket; s=socket.create_connection(('10.77.0.3',21000),3); print(s.recv(8))\"" | grep -q HERE && echo "PASS upnp-on (client WAN port open)" || { echo "FAIL upnp-on client"; fail=1; }

  run_case upnp-off sc_upnp_off
  nsx host "nohup python3 -c \"import socket; s=socket.socket(); s.bind(('0.0.0.0',21000)); s.listen(1); c,_=s.accept(); c.sendall(b'HERE')\" >/dev/null 2>&1 &"
  sleep 0.3
  nsx internet "python3 -c \"import socket; s=socket.create_connection(('10.77.0.2',21000),2)\"" 2>/dev/null && { echo "FAIL upnp-off (port should be closed)"; fail=1; } || echo "PASS upnp-off (no mapping, port closed)"

  run_case same-lan sc_same_lan
  nsx host "nohup python3 -c \"import socket; s=socket.socket(); s.bind(('0.0.0.0',21000)); s.listen(1); c,_=s.accept(); c.sendall(b'HERE')\" >/dev/null 2>&1 &"
  sleep 0.3
  nsx client "python3 -c \"import socket; s=socket.create_connection(('10.10.1.5',21000),3); print(s.recv(8))\"" | grep -q HERE && echo "PASS same-lan" || { echo "FAIL same-lan"; fail=1; }

  ns_kill_all
  return $fail
}

# ---------------------------------------------------------------- table (real runs)
HOST_NAME=hostpc
CLIENT_NAME=clientpc

run_table() {
  local scen=$1 addr=$2
  ns_kill_all
  "sc_$scen"
  # Clean the host's AND the client's data dirs so every run starts from an
  # empty store. Without this the client keeps one hostpc record per run (each
  # host is a fresh identity with the same display name) and the name is
  # ambiguous — a bench artifact, not an app fault.
  rm -rf "$BUILD/data/$scen" "$BUILD/home/$scen" "$BUILD/data/$scen-client" "$BUILD/home/$scen-client"
  mkdir -p "$BUILD/data/$scen" "$BUILD/home/$scen" "$BUILD/data/$scen-client" "$BUILD/home/$scen-client" "$BUILD/home/$scen/rt" "$BUILD/home/$scen-client/rt"
  local DH="$BUILD/data/$scen" HH="$BUILD/home/$scen"
  local CD="$BUILD/data/$scen-client" CH="$BUILD/home/$scen-client"
  # upnp_on turns the router-opening setting on: the app asks the stand-in
  # router itself (task rz2 step 4). Other scenarios keep the default (off).
  # The app's data dir is $XDG_DATA_HOME/rhydesk, so the setting goes there.
  if [ "$scen" = "upnp_on" ]; then
    mkdir -p "$DH/rhydesk"
    echo '{"opening": true}' > "$DH/rhydesk/router.json"
  fi

  # A fresh runtime dir per run: the daemon's single-instance lock lives there,
  # so a leftover daemon from the previous run would make this one exit.
  nsx host "env XDG_DATA_HOME=$DH HOME=$HH XDG_RUNTIME_DIR=$HH/rt $CLI init" > "$LOGS/$scen-init-host.log" 2>&1
  nsx client "env XDG_DATA_HOME=$CD HOME=$CH XDG_RUNTIME_DIR=$CH/rt $CLI init" > "$LOGS/$scen-init-client.log" 2>&1

  nsx host "env XDG_DATA_HOME=$DH HOME=$HH XDG_RUNTIME_DIR=$HH/rt $CLI share --port 21000 --name $HOST_NAME --timeout 300" > "$LOGS/$scen-share.log" 2>&1 &
  # The daemon serves sessions (what `connect` speaks); `share` is the one-use
  # pairing listener. Both share the identity and access list via XDG_DATA_HOME.
  # Headless consent is answered by StdioHostUi reading stdin: `yes y` approves.
  nsx host "yes y | env XDG_DATA_HOME=$DH HOME=$HH XDG_RUNTIME_DIR=$HH/rt $DAEMON --port 21001" > "$LOGS/$scen-daemon.log" 2>&1 &
  local t=0
  while ! grep -q "listening on" "$LOGS/$scen-share.log" 2>/dev/null && [ $t -lt 100 ]; do sleep 0.2; t=$((t+1)); done
  sleep 1

  local qr
  qr=$(sed -n 's/^qr: //p' "$LOGS/$scen-share.log" | head -1)

  local add_rc=0
  nsx client "env XDG_DATA_HOME=$CD HOME=$CH XDG_RUNTIME_DIR=$CH/rt $CLI add '$qr' --host $addr --name $CLIENT_NAME" > "$LOGS/$scen-add.log" 2>&1 || add_rc=$?
  # Connect by the device id the pairing produced — the way the app does after a
  # scan — never by display name.
  local dev_id target
  dev_id=$(sed -n 's/^paired with .* (\(.*\))/\1/p' "$LOGS/$scen-add.log" | head -1)
  target=${dev_id:-$HOST_NAME}
  # NETLAB_SNIFF=1 watches the host's and the client's own interface during the
  # connect, so the way a run actually went (UDP or TCP) is visible.
  if [ "${NETLAB_SNIFF:-0}" = 1 ]; then
    nsx host "nohup python3 $NETLAB/sniffer.py --iface eth0 --out $LOGS/$scen-sniff-host.log 2>$LOGS/$scen-sniff-host.err &" >/dev/null 2>&1 || true
    nsx client "nohup python3 $NETLAB/sniffer.py --iface eth0 --out $LOGS/$scen-sniff-client.log 2>$LOGS/$scen-sniff-client.err &" >/dev/null 2>&1 || true
  fi
  nsx client "env XDG_DATA_HOME=$CD HOME=$CH XDG_RUNTIME_DIR=$CH/rt $CLI connect $target" > "$LOGS/$scen-connect.log" 2>&1 &
  local ct=0
  while ! grep -qE "connected to|error" "$LOGS/$scen-connect.log" 2>/dev/null && [ $ct -lt 60 ]; do sleep 0.5; ct=$((ct+1)); done
  pkill -f "connect $target" 2>/dev/null || true
  if [ "${NETLAB_SNIFF:-0}" = 1 ]; then
    nsx host "pkill -f 'sniff[e]r\.py'" >/dev/null 2>&1 || true
    nsx client "pkill -f 'sniff[e]r\.py'" >/dev/null 2>&1 || true
    echo "== host eth0 =="; { sort "$LOGS/$scen-sniff-host.log" 2>/dev/null | uniq -c | sort -rn | head -6; } || true
    echo "== client eth0 =="; { sort "$LOGS/$scen-sniff-client.log" 2>/dev/null | uniq -c | sort -rn | head -6; } || true
    echo "== host sockets =="; nsx host "ss -lnup" || true
  fi

  local conn_out
  if grep -q "connected to" "$LOGS/$scen-connect.log" 2>/dev/null; then
    conn_out="connected"
  else
    conn_out=$(tail -1 "$LOGS/$scen-connect.log" 2>/dev/null)
  fi
  echo "| $scen | $addr | $(tail -1 "$LOGS/$scen-add.log") | $conn_out |"
}

run_table_all() {
  # The honest case first: nothing forwarded at any router, nothing set up.
  # Every kind fails except the same network. Then the separate forwarded case:
  # the router does forward the port (what rung 3 builds towards).
  echo "## honest — no forwarding, nothing set up"
  echo "| scenario | dial address | pairing (add) | connect |"
  echo "|---|---|---|---|---|"
  NETLAB_FORWARD=0
  run_table same_lan 10.10.1.5:21000
  run_table cone 10.77.0.2:21000
  run_table restricted 10.77.0.2:21000
  run_table port_restricted 10.77.0.2:21000
  run_table symmetric 10.77.0.2:21000
  run_table double_nat 10.77.0.2:21000
  run_table udp_blocked 10.77.0.2:21000
  run_table ipv6_one [fd10::5]:21000
  run_table ipv6_both [fd10::5]:21000
  run_table upnp_on 10.77.0.2:21000
  run_table upnp_off 10.77.0.2:21000
  echo "## forwarded — the router forwards port 21000"
  echo "| scenario | dial address | pairing (add) | connect |"
  echo "|---|---|---|---|---|"
  NETLAB_FORWARD=1
  run_table cone 10.77.0.2:21000
  run_table restricted 10.77.0.2:21000
  run_table port_restricted 10.77.0.2:21000
  run_table symmetric 10.77.0.2:21000
  run_table double_nat 10.77.0.2:21000
  run_table udp_blocked 10.77.0.2:21000
  ns_kill_all
}

# ---------------------------------------------------------------- p2p matrix (task dp2 steps 6-8)
# The design table separates two things a home router does, on each side
# independently, with nothing forwarded:
#   mapping   fixed   = one outside port: every outbound UDP leaves as wanip:41000,
#                       and inbound wanip:41000 is DNAT'd to the node's 41000.
#             perdest = a new outside port per destination (masquerade only, the
#                       return path rides conntrack).
#   filtering open    = any source may reach the node's 41000.
#             strict  = only the exact address and port conntrack established.
P2P_PORT=41000

# The share port (TCP 21000) is the one-time pairing setup and is always reachable:
# every router DNATs it to the node and accepts it inbound. The UDP mapping and
# filtering vary by the combination, which is what the matrix measures.
P2P_SHARE_PORT=21000

p2p_router() { # p2p_router <ns> <wanip> <nodeip> <mapping> <filtering>
  local ns=$1 wan=$2 node=$3 map=$4 filt=$5
  local lan=${node%.*}.1
  nsx "$ns" "
    ip link set lo up
    ip addr add $wan/24 dev weth
    ip addr add $lan/24 dev leth
    ip link set weth up; ip link set leth up
    /sbin/sysctl -w net.ipv4.ip_forward=1 net.ipv4.conf.all.rp_filter=0
    $NFT flush table inet r 2>/dev/null || true
    $NFT add table inet r
    $NFT add chain inet r nat \"{ type nat hook postrouting priority 0; }\"
    $NFT add chain inet r prt \"{ type nat hook prerouting priority 0; }\"
    $NFT add chain inet r fw \"{ type filter hook forward priority 0; }\"
    $NFT add rule inet r prt iifname weth tcp dport $P2P_SHARE_PORT dnat ip to $node:$P2P_SHARE_PORT
    $NFT add rule inet r fw iifname weth oifname leth tcp dport $P2P_SHARE_PORT accept
  "
  if [ "$map" = fixed ]; then
    nsx "$ns" "
      $NFT add rule inet r nat oifname weth ip protocol udp snat ip to $wan
      $NFT add rule inet r nat oifname weth masquerade
      $NFT add rule inet r prt iifname weth udp dport $P2P_PORT dnat ip to $node:$P2P_PORT
    "
  else
    # perdest: UDP leaves on a new outside port per destination, so the node's own
    # port is not what the peer sees and no inbound DNAT exists - only the return
    # path of a flow the node started carries traffic in. Other protocols (the
    # pairing TCP) are masqueraded as before.
    nsx "$ns" "
      $NFT add rule inet r nat oifname weth meta l4proto udp snat ip to $wan:40000-40999
      $NFT add rule inet r nat oifname weth masquerade
    "
  fi
  # Filtering, per design direct-p2p.md §5: "open" lets in any port of an address
  # already contacted, which is the conntrack established state; "strict" lets in
  # only the exact address and port that state pins. The established rule carries
  # no dport qualifier on either, because the reply to a node's own outbound UDP
  # arrives on the port that outbound happened to take, not on the service port.
  if [ "$filt" = open ]; then
    nsx "$ns" "
      $NFT add rule inet r fw iifname weth oifname leth ct state established,related accept
      $NFT add rule inet r fw iifname weth oifname leth udp dport $P2P_PORT accept
      $NFT add rule inet r fw iifname leth oifname weth accept
    "
  else
    # strict: only the exact address and port conntrack established gets in. A
    # fresh inbound is dropped even on the fixed mapping, whose one outside port
    # is a mapping fact, not an opened one - that is what makes the table's "no"
    # cells "no" (design direct-p2p.md §5).
    nsx "$ns" "
      $NFT add rule inet r fw iifname weth oifname leth ct state established,related accept
      $NFT add rule inet r fw iifname weth oifname leth drop
      $NFT add rule inet r fw iifname leth oifname weth accept
    "
  fi
}

# sc_p2p <host_map> <host_filt> <client_map> <client_filt>: host and client each
# behind their own router, nothing forwarded, the phone on a third router so the
# pairing handshake has a path. The middle network is `internet`.
sc_p2p() {
  local hm=$1 hf=$2 cm=$3 cf=$4
  for n in internet rhost rclient rphone host client phone; do ns_start "$n"; done
  setup_internet
  wan_link veth-ir rhost
  wire rhost leth host eth0
  wan_link veth-cr rclient
  wire rclient leth client eth0
  wan_link veth-pr rphone
  wire rphone leth phone eth0
  p2p_router rhost 10.77.0.2 10.10.1.5 "$hm" "$hf"
  p2p_router rclient 10.77.0.3 10.20.1.5 "$cm" "$cf"
  router_base rphone 10.77.0.4 - 10.30.1.1 -
  nat_base_rules rphone 10.77.0.4 10.30.1.5 1
  node_base host 10.10.1.5 10.10.1.1 -
  node_base client 10.20.1.5 10.20.1.1 -
  node_base phone 10.30.1.5 10.30.1.1 -
}

# sc_p2p_double <host_map> <host_filt>: the client sits behind two routers in a
# row (its home router on a provider's LAN), the host behind its own. The client's
# UDP crosses the provider and its home router before reaching the host's router.
# Both routers open; the host router uses the given mapping/filtering.
sc_p2p_double() {
  local hm=$1 hf=$2
  for n in internet rhost rclient rphone provider host client phone; do ns_start "$n"; done
  setup_internet
  wan_link veth-ir rhost
  wire rhost leth host eth0
  wire provider leth rclient weth
  wan_link veth-pv provider
  wire rclient leth client eth0
  wan_link veth-pr rphone
  wire rphone leth phone eth0
  p2p_router rhost 10.77.0.2 10.10.1.5 "$hm" "$hf"
  nsx provider "
    ip link set lo up
    ip addr add 10.77.0.5/24 dev weth
    ip addr add 10.21.1.1/24 dev leth
    ip link set weth up; ip link set leth up
    /sbin/sysctl -w net.ipv4.ip_forward=1 net.ipv4.conf.all.rp_filter=0
    ip route add 10.20.1.0/24 via 10.21.1.2
    $NFT flush table inet r 2>/dev/null || true
    $NFT add table inet r
    $NFT add chain inet r nat \"{ type nat hook postrouting priority 0; }\"
    $NFT add chain inet r prt \"{ type nat hook prerouting priority 0; }\"
    $NFT add chain inet r fw \"{ type filter hook forward priority 0; }\"
    $NFT add rule inet r nat oifname weth masquerade
    $NFT add rule inet r prt iifname weth udp dport $P2P_PORT dnat ip to 10.21.1.2:$P2P_PORT
    $NFT add rule inet r fw iifname weth oifname leth accept
    $NFT add rule inet r fw iifname leth oifname weth accept
  "
  nsx rclient "
    ip link set lo up
    ip addr add 10.21.1.2/24 dev weth
    ip addr add 10.20.1.1/24 dev leth
    ip link set weth up; ip link set leth up
    /sbin/sysctl -w net.ipv4.ip_forward=1 net.ipv4.conf.all.rp_filter=0
    ip route add default via 10.21.1.1
    $NFT flush table inet r 2>/dev/null || true
    $NFT add table inet r
    $NFT add chain inet r nat \"{ type nat hook postrouting priority 0; }\"
    $NFT add chain inet r prt \"{ type nat hook prerouting priority 0; }\"
    $NFT add chain inet r fw \"{ type filter hook forward priority 0; }\"
    $NFT add rule inet r nat oifname weth masquerade
    $NFT add rule inet r prt iifname weth udp dport $P2P_PORT dnat ip to 10.20.1.5:$P2P_PORT
    $NFT add rule inet r fw iifname weth oifname leth accept
    $NFT add rule inet r fw iifname leth oifname weth accept
  "
  router_base rphone 10.77.0.4 - 10.30.1.1 -
  nat_base_rules rphone 10.77.0.4 10.30.1.5 1
  node_base host 10.10.1.5 10.10.1.1 -
  node_base client 10.20.1.5 10.20.1.1 -
  node_base phone 10.30.1.5 10.30.1.1 -
}

# sc_p2p_udp_blocked: the fixed/open topology with every UDP dropped on the client
# router, both ways, so nothing reaches the host on UDP and the TCP way has no
# forwarding either.
sc_p2p_udp_blocked() {
  sc_p2p fixed open fixed open
  nsx rclient "
    $NFT flush chain inet r fw
    $NFT add rule inet r fw iifname leth oifname weth meta l4proto udp drop
    $NFT add rule inet r fw iifname weth oifname leth meta l4proto udp drop
    $NFT add rule inet r fw iifname leth oifname weth accept
    $NFT add rule inet r fw iifname weth oifname leth accept
  "
}

# One connect attempt: pair once, then dial the host's WAN over QUIC and time it.
# Prints "yes <secs>" when it connects within 3 s, "no <secs>" when it ends
# within 10 s with the plain sentence.
p2p_attempt() {
  local DH="$BUILD/data/p2p" HH="$BUILD/home/p2p"
  local CD="$BUILD/data/p2p-client" CH="$BUILD/home/p2p-client"
  rm -rf "$DH" "$HH" "$CD" "$CH"
  mkdir -p "$DH/rhydesk" "$HH/rt" "$CD" "$CH/rt"
  # A clean slate per attempt: the previous daemon and share still hold the ports,
  # and the daemon's single-instance lock lives in XDG_RUNTIME_DIR, so each attempt
  # gets a fresh runtime dir and the old processes are killed first.
  nsx host "pkill -x rhydeskd 2>/dev/null; pkill -x rhydesk 2>/dev/null; true" >/dev/null 2>&1
  nsx client "pkill -x rhydesk 2>/dev/null; true" >/dev/null 2>&1
  # The killed listeners release their ports a moment after the signal, and a new
  # daemon or share that cannot bind is silently absent, so the wait is for the
  # ports themselves, not for the processes.
  nsx host "for i in \$(seq 1 100); do ss -lntu | grep -qE ':($P2P_SHARE_PORT|$P2P_PORT) ' || break; sleep 0.1; done" >/dev/null 2>&1
  nsx host "env XDG_DATA_HOME=$DH HOME=$HH XDG_RUNTIME_DIR=$HH/rt $CLI init" >/dev/null 2>&1
  nsx client "env XDG_DATA_HOME=$CD HOME=$CH XDG_RUNTIME_DIR=$CH/rt $CLI init" >/dev/null 2>&1
  nsx host "yes y | env XDG_DATA_HOME=$DH HOME=$HH XDG_RUNTIME_DIR=$HH/rt $DAEMON --port $P2P_PORT" >"$LOGS/p2p-daemon.log" 2>&1 &
  nsx host "env XDG_DATA_HOME=$DH HOME=$HH XDG_RUNTIME_DIR=$HH/rt $CLI share --port $P2P_SHARE_PORT --name hostpc --timeout 300" >"$LOGS/p2p-share.log" 2>&1 &
  local t=0
  while ! grep -q "listening on" "$LOGS/p2p-share.log" 2>/dev/null && [ $t -lt 100 ]; do sleep 0.2; t=$((t+1)); done
  sleep 0.5
  local qr
  qr=$(sed -n 's/^qr: //p' "$LOGS/p2p-share.log" | head -1)
  # Pair over the WAN share port (TCP), which the router DNATs to the host.
  nsx client "env XDG_DATA_HOME=$CD HOME=$CH XDG_RUNTIME_DIR=$CH/rt $CLI add '$qr' --host 10.77.0.2:$P2P_SHARE_PORT --name clientpc" >"$LOGS/p2p-add.log" 2>&1
  local dev_id
  dev_id=$(sed -n 's/^paired with .* (\(.*\))/\1/p' "$LOGS/p2p-add.log" | head -1)
  local target=${dev_id:-hostpc}
  local start=$SECONDS
  # The service is the daemon's UDP port on the host's WAN, which is what the
  # matrix measures; the pairing above used the share port only to trade keys.
  nsx client "env XDG_DATA_HOME=$CD HOME=$CH XDG_RUNTIME_DIR=$CH/rt $CLI connect $target --host 10.77.0.2:$P2P_PORT --port $P2P_PORT" >"$LOGS/p2p-connect.log" 2>&1 &
  local ct=0 secs=0
  while [ $ct -lt 120 ]; do
    if grep -q "connected to" "$LOGS/p2p-connect.log" 2>/dev/null; then
      secs=$((SECONDS-start)); echo "yes $secs"; pkill -x rhydesk 2>/dev/null || true; return 0
    fi
    if grep -qiE "cannot|no route|unable|error|fail|could not reach" "$LOGS/p2p-connect.log" 2>/dev/null; then
      secs=$((SECONDS-start)); echo "no $secs"; pkill -x rhydesk 2>/dev/null || true; return 0
    fi
    sleep 0.25; ct=$((ct+1))
  done
  secs=$((SECONDS-start)); echo "no $secs"
  pkill -x rhydesk 2>/dev/null || true
}

# Run one combination twenty times and classify it against the design table.
p2p_combo() { # p2p_combo <label> <topo> <host_map> <host_filt> <client_map> <client_filt> <expect>
  local label=$1 topo=$2 hm=$3 hf=$4 cm=$5 cf=$6 expect=$7
  ns_kill_all
  case "$topo" in
    double) sc_p2p_double "$hm" "$hf" ;;
    udpblocked) sc_p2p_udp_blocked ;;
    *) sc_p2p "$hm" "$hf" "$cm" "$cf" ;;
  esac
  local yes=0 no=0 i res
  for i in $(seq 1 20); do
    res=$(p2p_attempt)
    case "$res" in yes*) yes=$((yes+1));; no*) no=$((no+1));; esac
  done
  local verdict
  if [ "$expect" = yes ]; then
    [ $yes -eq 20 ] && verdict="yes (20/20)" || verdict="MIXED ($yes yes / $no no)"
  else
    [ $no -eq 20 ] && verdict="no (20/20)" || verdict="MIXED ($yes yes / $no no)"
  fi
  echo "| $label | $hm/$hf | $cm/$cf | $expect | $verdict |"
  ns_kill_all
}

# Step 8: one open/open attempt with a raw sniffer on the middle network's bridge.
# Prints the addresses that actually talked and flags any pair other than the two
# routers' WANs (10.77.0.2 <-> 10.77.0.3).
p2p_capture() {
  ns_kill_all
  sc_p2p fixed open fixed open
  rm -f "$LOGS"/p2p-capture-*.log "$LOGS/p2p-capture.log"
  # The middle network is what the two routers share: each router's WAN side is
  # one end of it, so the two WAN links are watched there. The bridge inside the
  # internet namespace sees nothing until it has to flood, and a sniffer on it
  # captures an empty file. Each sniffer writes its own file - two writers on one
  # file truncate each other - and the two are joined before the pairs are counted.
  nsx rhost "nohup python3 $NETLAB/sniffer.py --iface weth --out $LOGS/p2p-capture-rhost.log 2>$LOGS/p2p-capture-rhost.err >/dev/null 2>&1 &" >/dev/null 2>&1
  nsx rclient "nohup python3 $NETLAB/sniffer.py --iface weth --out $LOGS/p2p-capture-rclient.log 2>$LOGS/p2p-capture-rclient.err >/dev/null 2>&1 &" >/dev/null 2>&1
  local res
  res=$(p2p_attempt)
  sleep 0.5
  nsx rhost "pkill -f 'sniff[e]r\.py'" >/dev/null 2>&1 || true
  nsx rclient "pkill -f 'sniff[e]r\.py'" >/dev/null 2>&1 || true
  sleep 0.3
  cat "$LOGS/p2p-capture-rhost.log" "$LOGS/p2p-capture-rclient.log" >"$LOGS/p2p-capture.log" 2>/dev/null || true
  echo "### step 8 — middle-network capture during the attempt (connect: $res)"
  echo "captured: $(wc -l <"$LOGS/p2p-capture.log" 2>/dev/null || echo 0) packets"
  local out
  out=$(python3 - <<PY
import collections
pairs = collections.Counter()
for line in open('$LOGS/p2p-capture.log'):
    parts = line.split()
    if len(parts) >= 2:
        pairs[(parts[0], parts[2])] += 1
allowed = {('10.77.0.2', '10.77.0.3'), ('10.77.0.3', '10.77.0.2')}
unexpected = []
for (a, b), n in sorted(pairs.items()):
    print(f'{a} -> {b}: {n}')
    if (a, b) not in allowed:
        unexpected.append(f'{a}->{b}')
print('unexpected:', ', '.join(unexpected) if unexpected else 'none')
print('FAIL' if unexpected or not pairs else 'PASS')
PY
)
  echo "$out"
  case "$out" in
    *FAIL*) ns_kill_all; return 1 ;;
  esac
  ns_kill_all
}

run_p2p() {
  echo "## p2p matrix — mapping × filtering, nothing forwarded (task dp2 steps 6-8)"
  echo "| combination | host router | client router | expected | measured (20 runs) |"
  echo "|---|---|---|---|---|"
  p2p_combo "open/open"        single fixed   open    fixed   open    yes
  p2p_combo "open/strict"      single fixed   open    fixed   strict  yes
  p2p_combo "open/perdest"     single fixed   open    perdest open    yes
  p2p_combo "strict/open"      single fixed   strict  fixed   open    yes
  p2p_combo "strict/strict"    single fixed   strict  fixed   strict  yes
  p2p_combo "strict/perdest"   single fixed   strict  perdest open    no
  p2p_combo "perdest/open"     single perdest open    fixed   open    yes
  p2p_combo "perdest/strict"   single perdest strict  fixed   strict  no
  p2p_combo "perdest/perdest"  single perdest open    perdest open    no
  echo "## two routers in a row (client behind a provider too) and UDP blocked"
  echo "| combination | host router | client router | expected | measured (20 runs) |"
  echo "|---|---|---|---|---|"
  # Two routers in a row: the client's traffic crosses its home router and a
  # provider router before reaching the host's router.
  p2p_combo "double/open"      double fixed   open    fixed   open    yes
  # UDP blocked on the client router: nothing gets through on UDP.
  p2p_combo "udp-blocked"      udpblocked fixed open   fixed   open    no
  p2p_capture || exit 1
  ns_kill_all
}

# Set up open/open, pair, then send a raw knock-shaped UDP packet from the client
# to the host's WAN and print whatever comes back, plus the routers' counters, to
# see exactly where the UDP path breaks.
p2p_probe() {
  ns_kill_all
  sc_p2p fixed open fixed open
  local DH="$BUILD/data/p2p" HH="$BUILD/home/p2p"
  local CD="$BUILD/data/p2p-client" CH="$BUILD/home/p2p-client"
  rm -rf "$DH" "$HH" "$CD" "$CH"; mkdir -p "$DH/rhydesk" "$HH/rt" "$CD" "$CH/rt"
  nsx host "env XDG_DATA_HOME=$DH HOME=$HH XDG_RUNTIME_DIR=$HH/rt $CLI init" >/dev/null 2>&1
  nsx client "env XDG_DATA_HOME=$CD HOME=$CH XDG_RUNTIME_DIR=$CH/rt $CLI init" >/dev/null 2>&1
  nsx host "yes y | env XDG_DATA_HOME=$DH HOME=$HH XDG_RUNTIME_DIR=$HH/rt $DAEMON --port $P2P_PORT" >"$LOGS/p2p-daemon.log" 2>&1 &
  nsx host "env XDG_DATA_HOME=$DH HOME=$HH XDG_RUNTIME_DIR=$HH/rt $CLI share --port $P2P_SHARE_PORT --name hostpc --timeout 300" >"$LOGS/p2p-share.log" 2>&1 &
  local t=0
  while ! grep -q "listening on" "$LOGS/p2p-share.log" 2>/dev/null && [ $t -lt 100 ]; do sleep 0.2; t=$((t+1)); done
  sleep 0.5
  local qr; qr=$(sed -n 's/^qr: //p' "$LOGS/p2p-share.log" | head -1)
  nsx client "env XDG_DATA_HOME=$CD HOME=$CH XDG_RUNTIME_DIR=$CH/rt $CLI add '$qr' --host 10.77.0.2:$P2P_SHARE_PORT --name clientpc" >"$LOGS/p2p-add.log" 2>&1
  echo "== pair =="; tail -1 "$LOGS/p2p-add.log"
  local target
  target=$(sed -n 's/^paired with .* (\(.*\))/\1/p' "$LOGS/p2p-add.log" | head -1)
  target=${target:-hostpc}
  # Watch the connect on both routers' WAN and LAN sides and on the host's own
  # interface, so the hop where the QUIC Initial dies is the one that is missing.
  for side in "rhost weth" "rhost leth" "rclient weth" "rclient leth" "host eth0" "internet br0"; do
    set -- $side
    nsx "$1" "nohup python3 $NETLAB/sniffer.py --iface $2 --out $LOGS/probe-$1-$2.log 2>$LOGS/probe-$1-$2.err &" >/dev/null 2>&1 || true
  done
  sleep 0.5
  echo "== connect =="
  nsx client "env XDG_DATA_HOME=$CD HOME=$CH XDG_RUNTIME_DIR=$CH/rt $CLI connect $target --host 10.77.0.2:$P2P_PORT --port $P2P_PORT" >"$LOGS/probe-connect.log" 2>&1 &
  local ct=0
  while [ $ct -lt 40 ]; do grep -q "connected to" "$LOGS/probe-connect.log" 2>/dev/null && break; sleep 0.25; ct=$((ct+1)); done
  echo "connect log: $(head -3 "$LOGS/probe-connect.log" 2>/dev/null | tr '\n' ' ')"
  sleep 0.5
  nsx host "pkill -f 'sniff[e]r\.py'" >/dev/null 2>&1 || true
  nsx internet "pkill -f 'sniff[e]r\.py'" >/dev/null 2>&1 || true
  nsx rclient "pkill -f 'sniff[e]r\.py'" >/dev/null 2>&1 || true
  for side in rhost-weth rhost-leth rclient-weth rclient-leth host-eth0 internet-br0; do
    echo "== $side =="; { cat "$LOGS/probe-$side.log" 2>/dev/null | sort | uniq -c | head -6; echo "err: $(head -2 "$LOGS/probe-$side.err" 2>/dev/null)"; } || true
  done
  echo "== rhost sockets =="; nsx host "ss -lnup 2>/dev/null | head" || true
  echo "== rclient conntrack =="; nsx rclient "cat /proc/net/nf_conntrack | head; $NFT list chain inet r fw" || true
  ns_kill_all
}

# ---------------------------------------------------------------- meeting point (task dp5 step 5)
# Twenty private DHT nodes on five networks (four each), so the outside-address
# quorum - three different networks agreeing - can be met inside the bench. The
# hosts seed their meeting clients from these and never touch the public DHT.
DHT_NODES="10.77.0.20:6881,10.77.0.21:6881,10.77.0.22:6881,10.77.0.23:6881,10.78.0.20:6881,10.78.0.21:6881,10.78.0.22:6881,10.78.0.23:6881,10.79.0.20:6881,10.79.0.21:6881,10.79.0.22:6881,10.79.0.23:6881,10.80.0.20:6881,10.80.0.21:6881,10.80.0.22:6881,10.80.0.23:6881,10.81.0.20:6881,10.81.0.21:6881,10.81.0.22:6881,10.81.0.23:6881"
MEET_PORT=41000
MEET_SHARE_PORT=21000

# sc_meeting: host and client each behind their own closed ordinary router (one
# outside port, strict filtering, nothing forwarded), no phone, no helper. The
# private DHT sits in the internet namespace; the routers reach its subnets
# through the internet gateway.
sc_meeting() {
  for n in internet rhost rclient host client; do ns_start "$n"; done
  setup_internet
  # The DHT nodes bind their own addresses, so every one of them is assigned to
  # the internet bridge; the four extra /24s put them on five different networks,
  # which is what the outside-address quorum counts.
  local node_addrs
  node_addrs=$(printf '%s' "$DHT_NODES" | tr ',' '\n' | cut -d: -f1 | sed 's|$|/32 dev br0|;s|^|ip addr add |')
  nsx internet "
    ip addr add 10.78.0.1/24 dev br0
    ip addr add 10.79.0.1/24 dev br0
    ip addr add 10.80.0.1/24 dev br0
    ip addr add 10.81.0.1/24 dev br0
    $node_addrs
  "
  wan_link veth-ir rhost
  wire rhost leth host eth0
  wan_link veth-cr rclient
  wire rclient leth client eth0
  p2p_router rhost 10.77.0.2 10.10.1.5 fixed strict
  p2p_router rclient 10.77.0.3 10.20.1.5 fixed strict
  nsx rhost "ip route replace default via 10.77.0.1"
  nsx rclient "ip route replace default via 10.77.0.1"
  node_base host 10.10.1.5 10.10.1.1 -
  node_base client 10.20.1.5 10.20.1.1 -
  nsx internet "nohup $DHTNET $DHT_NODES >$LOGS/dht-net.log 2>&1 &"
  sleep 1
}

# renumber_wan <ns> <newwan> <nodeip> <map> <filt>: give a router a new outside
# address after pairing, so the pair's remembered routes go stale and the
# meeting note is what finds them again.
renumber_wan() {
  local ns=$1 wan=$2 node=$3 map=$4 filt=$5
  nsx "$ns" "ip addr flush dev weth; ip addr flush dev leth"
  p2p_router "$ns" "$wan" "$node" "$map" "$filt"
  nsx "$ns" "ip route replace default via 10.77.0.1"
}

# run_meeting: pair once, change both addresses, then connect through the
# meeting note within fifteen seconds. Prints the connect time and the idle cost
# (traffic per day, CPU) of the meeting point.
run_meeting() {
  ns_kill_all
  sc_meeting
  local DH="$BUILD/data/meeting" HH="$BUILD/home/meeting"
  local CD="$BUILD/data/meeting-client" CH="$BUILD/home/meeting-client"
  rm -rf "$DH" "$HH" "$CD" "$CH"
  mkdir -p "$DH/rhydesk" "$HH/rt" "$CD/rhydesk" "$CH/rt"
  # The meeting setting on for both sides; the private DHT is the routers.
  echo '{"meeting": true}' > "$DH/rhydesk/router.json"
  echo '{"meeting": true}' > "$CD/rhydesk/router.json"
  local ENV="RHYDESK_DHT_ROUTERS=$DHT_NODES"

  nsx host "env $ENV XDG_DATA_HOME=$DH HOME=$HH XDG_RUNTIME_DIR=$HH/rt $CLI init" >/dev/null 2>&1
  nsx client "env $ENV XDG_DATA_HOME=$CD HOME=$CH XDG_RUNTIME_DIR=$CH/rt $CLI init" >/dev/null 2>&1
  nsx host "env $ENV XDG_DATA_HOME=$DH HOME=$HH XDG_RUNTIME_DIR=$HH/rt $CLI share --port $MEET_SHARE_PORT --name hostpc --timeout 300" >"$LOGS/meeting-share.log" 2>&1 &
  local t=0
  while ! grep -q "listening on" "$LOGS/meeting-share.log" 2>/dev/null && [ $t -lt 100 ]; do sleep 0.2; t=$((t+1)); done
  sleep 0.5
  local qr
  qr=$(sed -n 's/^qr: //p' "$LOGS/meeting-share.log" | head -1)
  nsx client "env $ENV XDG_DATA_HOME=$CD HOME=$CH XDG_RUNTIME_DIR=$CH/rt $CLI add '$qr' --host 10.77.0.2:$MEET_SHARE_PORT --name clientpc" >"$LOGS/meeting-add.log" 2>&1
  local dev_id
  dev_id=$(sed -n 's/^paired with .* (\(.*\))/\1/p' "$LOGS/meeting-add.log" | head -1)
  local target=${dev_id:-hostpc}

  # The host daemon serves, with its meeting client on; its first refresh lands
  # the note in the private DHT at once.
  nsx host "env $ENV XDG_DATA_HOME=$DH HOME=$HH XDG_RUNTIME_DIR=$HH/rt $DAEMON --port $MEET_PORT" >"$LOGS/meeting-daemon.log" 2>&1 &
  sleep 4
  # What the host's own meeting client sees: the outside address the nodes agree
  # on, and whether a peer's note is there yet.
  nsx host "env $ENV $PROBE $DHT_NODES $MEET_PORT" >"$LOGS/meeting-probe-host.log" 2>&1

  # Both addresses change: the host and the client each get a new outside
  # address, and the host daemon restarts so its meeting client republishes the
  # note under the new address. The remembered routes are now stale.
  renumber_wan rhost 10.77.0.8 10.10.1.5 fixed strict
  renumber_wan rclient 10.77.0.9 10.20.1.5 fixed strict
  nsx host "pkill -x rhydeskd 2>/dev/null; true" >/dev/null 2>&1
  nsx host "for i in \$(seq 1 100); do ss -lnup | grep -q ':$MEET_PORT ' || break; sleep 0.1; done" >/dev/null 2>&1
  nsx host "env $ENV XDG_DATA_HOME=$DH HOME=$HH XDG_RUNTIME_DIR=$HH/rt $DAEMON --port $MEET_PORT" >"$LOGS/meeting-daemon2.log" 2>&1 &
  sleep 4
  nsx client "env $ENV $PROBE $DHT_NODES $MEET_PORT" >"$LOGS/meeting-probe-client.log" 2>&1

  # Connect by device id, no --host: the stale remembered route and the meeting
  # note's candidate are raced; the note is what finds the new address.
  local start=$SECONDS
  nsx client "env $ENV XDG_DATA_HOME=$CD HOME=$CH XDG_RUNTIME_DIR=$CH/rt $CLI connect $target --port $MEET_PORT" >"$LOGS/meeting-connect.log" 2>&1 &
  local ct=0
  while ! grep -qE "connected to|error|Could not reach" "$LOGS/meeting-connect.log" 2>/dev/null && [ $ct -lt 40 ]; do sleep 0.5; ct=$((ct+1)); done
  local secs=$((SECONDS - start))
  if grep -q "connected to" "$LOGS/meeting-connect.log" 2>/dev/null; then
    echo "meeting: connected in ${secs}s (budget 15s)"
  else
    echo "meeting: FAILED in ${secs}s - $(tail -1 "$LOGS/meeting-connect.log" 2>/dev/null)"
  fi

  # Idle cost: leave the pair connected and idle for 130 s - one whole refresh
  # cycle - count the bytes each side's interface moved and the daemon's CPU,
  # then scale to a day.
  local IDLE=130
  local hb0 hc0
  hb0=$(nsx host "cat /sys/class/net/eth0/statistics/tx_bytes" 2>/dev/null || echo 0)
  hc0=$(nsx client "cat /sys/class/net/eth0/statistics/tx_bytes" 2>/dev/null || echo 0)
  local hp
  hp=$(nsx host "pgrep -x rhydeskd | head -1" 2>/dev/null || echo "")
  local hc0u=0 hc0s=0
  if [ -n "$hp" ]; then
    read -r _ _ _ _ _ _ _ _ _ _ _ _ hc0u hc0s _ < <(nsx host "cat /proc/$hp/stat" 2>/dev/null) || true
  fi
  sleep $IDLE
  local hb1 hc1
  hb1=$(nsx host "cat /sys/class/net/eth0/statistics/tx_bytes" 2>/dev/null || echo 0)
  hc1=$(nsx client "cat /sys/class/net/eth0/statistics/tx_bytes" 2>/dev/null || echo 0)
  local htx=$((hb1 - hb0)) ctx=$((hc1 - hc0))
  echo "meeting idle ${IDLE}s: host tx ${htx}B, client tx ${ctx}B -> per day $(( (htx + ctx) * 86400 / IDLE ))B"
  if [ -n "$hp" ]; then
    local hc1u hc1s
    read -r _ _ _ _ _ _ _ _ _ _ _ _ hc1u hc1s _ < <(nsx host "cat /proc/$hp/stat" 2>/dev/null) || true
    local ticks=$(( (hc1u + hc1s) - (hc0u + hc0s) ))
    # ${IDLE} s of wall time at 100 Hz: ticks are hundredths of a second of CPU.
    echo "meeting idle CPU: ${ticks} ticks / $((IDLE * 100)) = $(( ticks * 100 / (IDLE * 100) ))% of one core"
  fi
  ns_kill_all
}

# ---------------------------------------------------------------- main
case "${1:-}" in
  --selftest) check_selftest ;;
  --meeting) run_meeting ;;
  --table) run_table_all ;;
  --p2p) run_p2p ;;
  --p2p-one)
    # One open/open attempt for fast iteration on the connect wiring.
    ns_kill_all
    sc_p2p fixed open fixed open
    p2p_attempt
    ns_kill_all
    ;;
  --p2p-tri)
    # One attempt on an arbitrary combination, printing the connect log and the
    # client router's conntrack, to tell a broken path from a broken handshake.
    ns_kill_all
    sc_p2p "${2:-fixed}" "${3:-open}" "${4:-fixed}" "${5:-open}"
    p2p_attempt
    echo "== connect log"; cat "$LOGS/p2p-connect.log" 2>/dev/null
    echo "== client conntrack"; nsx rclient "cat /proc/net/nf_conntrack" 2>/dev/null
    echo "== host conntrack"; nsx rhost "cat /proc/net/nf_conntrack" 2>/dev/null
    echo "== client daemon socket"; nsx client "ss -lnup" 2>/dev/null
    ns_kill_all
    ;;
  --p2p-probe) p2p_probe ;;
  --p2p-udp)
    # Plain UDP path check with no rhYdesk in the way: an echo socket on the
    # host's 41000, one datagram and a size sweep from the client to the host's
    # WAN, so a broken NAT path is told apart from a broken handshake.
    ns_kill_all
    sc_p2p fixed open fixed open
    nsx host "nohup python3 -u -c \"
import socket
s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM); s.bind(('0.0.0.0',41000)); print('listening',flush=True)
while True:
    d,a=s.recvfrom(2048); print('got',len(d),'from',a,flush=True); s.sendto(d,a)
\" > $LOGS/echo.log 2>&1 &" >/dev/null 2>&1
    sleep 0.5
    echo "== ping client -> host wan"; nsx client "ping -c2 -W1 10.77.0.2" || true
    echo "== udp client -> host wan:41000"
    nsx client "python3 -c \"
import socket
s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM); s.settimeout(4)
s.sendto(b'hello',('10.77.0.2',41000))
try: print('reply',s.recvfrom(2048))
except socket.timeout: print('NO REPLY')
\"" || true
    echo "== size sweep client -> host wan:41000 (ephemeral source ports)"
    nsx client "python3 -c \"
import socket
for size in (5,100,500,1000,1200,1242,1400,1472):
    s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM); s.settimeout(0.6)
    s.sendto(bytes(size),('10.77.0.2',41000))
    try:
        s.recvfrom(2048); r='ok'
    except socket.timeout: r='LOST'
    s.close(); print(size, r)
\"" || true
    echo "== host echo log"; nsx host "cat $LOGS/echo.log" || true
    ns_kill_all
    ;;
  --p2p-loop)
    # n attempts in one namespace setup, printing each result and why the pairing
    # failed, to tell a flaky bench from a broken path.
    attempts=${2:-5}
    ns_kill_all
    sc_p2p fixed open fixed open
    for i in $(seq 1 "$attempts"); do
      res=$(p2p_attempt)
      echo "attempt $i: $res | add: $(tail -1 "$LOGS/p2p-add.log" 2>/dev/null) | share: $(tail -1 "$LOGS/p2p-share.log" 2>/dev/null)"
    done
    ns_kill_all
    ;;
  --p2p-keep)
    # Set up open/open and leave the namespaces alive so the path can be poked by
    # hand: nsenter -t $(cat build/netlab/pids/<ns>) -n -- <cmd>.
    ns_kill_all
    sc_p2p fixed open fixed open
    echo "namespaces alive: $(ls "$PIDS")"
    ;;
  --one)
    # --one <scenario> [addr] [forward]: a single run_table for fast iteration.
    scen=${2:-same_lan}
    addr=${3:-10.10.1.5:21000}
    NETLAB_FORWARD=${4:-0}
    run_table "$scen" "$addr"
    ns_kill_all
    ;;
  --keep)
    sc_cone
    echo "namespaces alive: $(ls "$PIDS")"
    ;;
  --dbg-restricted)
    sc_restricted
    echo "=== rclient nat/prt/fw ==="
    nsx rclient "$NFT list ruleset"
    echo "=== client -> S1 single PING ==="
    nsx client "python3 -c \"import socket;s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM);s.settimeout(2);s.bind(('0.0.0.0',40000));s.sendto(b'PING',('10.77.0.10',5000));print('REPLY',s.recvfrom(64))\"" || true
    echo "=== conntrack rclient ==="
    nsx rclient "cat /proc/net/nf_conntrack" || true
    echo "=== client routes ==="
    nsx client "ip route; ip -s link show eth0" || true
    echo "=== rclient routes ==="
    nsx rclient "ip route" || true
    echo "=== internet: did S1 get it? ==="
    nsx internet "cat $LOGS/server-s1.log" || true
    echo "=== internet neigh + br0 ==="
    nsx internet "ip neigh; ip -s link show br0" || true
    echo "=== internet ping S1 and rclient ==="
    nsx internet "ping -c1 -W1 10.77.0.10; ping -c1 -W1 10.77.0.3" || true
    echo "=== rclient ping S1 ==="
    nsx rclient "ping -c1 -W1 10.77.0.10" || true
    echo "=== full probe ==="
    nsx client "python3 $NETLAB/probe.py --role node --server 10.77.0.10:5000 --server 10.77.0.11:5000 --server 10.77.0.12:5000 --local-port 40000" || true
    ;;
  --dbg-upnp)
    sc_upnp_on
    echo "=== rhost ruleset ==="
    nsx rhost "$NFT list ruleset"
    echo "=== host listener on 21000 ==="
    nsx host "nohup python3 -c \"import socket; s=socket.socket(); s.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1); s.bind(('0.0.0.0',21000)); s.listen(8);
while True:
    c,a=s.accept(); c.sendall(b'HERE'); print('accepted from',a,flush=True)\" >$LOGS/dbg-upnp-listen.log 2>&1 &"
    sleep 0.5
    echo "=== client dial 10.77.0.2:21000 (via rhost DNAT) ==="
    nsx client "python3 -c \"import socket; s=socket.create_connection(('10.77.0.2',21000),3); print('OK', s.recv(8))\"" || echo "client dial FAILED"
    echo "=== rhost conntrack ==="
    nsx rhost "cat /proc/net/nf_conntrack" || true
    echo "=== rclient conntrack ==="
    nsx rclient "cat /proc/net/nf_conntrack" || true
    echo "=== client dial 10.77.0.2:2222 (closed on rhost, expect RST) ==="
    nsx client "python3 -c \"import socket; s=socket.create_connection(('10.77.0.2',2222),2); print('connected')\"" 2>&1 | tail -1
    echo "=== internet dial 10.77.0.2:21000 ==="
    nsx internet "python3 -c \"import socket; s=socket.create_connection(('10.77.0.2',21000),3); print('OK', s.recv(8))\"" 2>&1 | tail -1
    echo "=== listener accepts ==="
    cat "$LOGS/dbg-upnp-listen.log" 2>/dev/null || echo "listener never accepted"
    ns_kill_all
    ;;
  --dbg-ipv6one)
    sc_ipv6_one
    echo "=== client ip -6 addr ==="
    nsx client "ip -6 addr show" || true
    echo "=== client scope global ==="
    nsx client "ip -6 addr show scope global" || true
    echo "=== rclient ip -6 addr ==="
    nsx rclient "ip -6 addr show" || true
    echo "=== host ip -6 addr ==="
    nsx host "ip -6 addr show; ip -6 route" || true
    echo "=== rhost ip -6 addr + route ==="
    nsx rhost "ip -6 addr show; ip -6 route; /sbin/sysctl net.ipv6.conf.all.forwarding" || true
    echo "=== internet ip -6 route ==="
    nsx internet "ip -6 route" || true
    echo "=== host v6 listener + internet probe ==="
    nsx host "nohup python3 -c \"import socket; s=socket.socket(socket.AF_INET6, socket.SOCK_DGRAM); s.bind(('::',40000)); d,a=s.recvfrom(100); open('$LOGS/v6-one.txt','w').write(d.decode())\" >/dev/null 2>&1 &"
    sleep 0.3
    nsx internet "python3 -c \"import socket; s=socket.socket(socket.AF_INET6, socket.SOCK_DGRAM); s.sendto(b'v6probe', ('fd10::5',40000))\"" || true
    sleep 0.5
    echo "v6-one.txt: $(cat "$LOGS/v6-one.txt" 2>/dev/null || echo MISSING)"
    ;;
  --dbg-doublenat)
    sc_double_nat
    echo "=== client -> S1 single PING (bound 40000) ==="
    nsx client "python3 -c \"import socket;s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM);s.settimeout(3);s.bind(('0.0.0.0',40000));s.sendto(b'PING',('10.77.0.10',5000));print('REPLY',s.recvfrom(64))\"" || true
    echo "=== client routes ==="
    nsx client "ip route" || true
    echo "=== rclient conntrack ==="
    nsx rclient "cat /proc/net/nf_conntrack" || true
    echo "=== provider conntrack ==="
    nsx provider "cat /proc/net/nf_conntrack" || true
    echo "=== provider routes ==="
    nsx provider "ip route" || true
    echo "=== rclient ping S1 ==="
    nsx rclient "ping -c1 -W1 10.77.0.10" || true
    echo "=== provider ping S1 ==="
    nsx provider "ping -c1 -W1 10.77.0.10" || true
    echo "=== S1 log ==="
    nsx internet "cat $LOGS/server-s1.log" || true
    echo "=== full probe ==="
    nsx client "python3 $NETLAB/probe.py --role node --server 10.77.0.10:5000 --server 10.77.0.11:5000 --server 10.77.0.12:5000 --local-port 40000" || true
    ;;
  *) echo "usage: netlab.sh --selftest|--table|--keep" >&2; exit 2 ;;
esac