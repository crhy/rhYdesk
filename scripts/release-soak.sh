#!/usr/bin/env bash
# release-soak.sh: the soak of the rhYdesk release build.
#
# A host daemon and the window viewer on two private Xvfb displays, inside one
# network namespace with only loopback up - no external network, nothing touching
# rhY's real displays. Over SOAK_DURATION seconds: typing, clicks and scrolling
# on a schedule, window resizes, disconnect and reconnect cycles, one host
# restart and one stretch without network. Memory and CPU are sampled on the
# same schedule; stuck keys are checked on the host display after every
# reconnect and at the end; panics are counted from both logs. Two proofs run at
# the end: a typing burst on the viewer display must arrive on the host display
# (scripts/vm/xkey-listen.py counts the XTEST keys), and text put on the host
# display's clipboard must reach the viewer display.
#
# Every step of the schedule is relative to SOAK_DURATION, so a ten-minute run
# exercises all of them (reconnect, outage, clipboard, restart) and the 7200 s
# run does the same with many more cycles.
#
# Usage: bash scripts/release-soak.sh [payload-tar.gz]
# The payload is the release tree (build/release/rhydesk-0.1.0-linux-x86_64.tar.gz);
# the binaries under its usr/bin are the ones soaked. SOAK_DURATION overrides the
# default 7200 s for a short smoke run.
set -u

REPO_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$REPO_ROOT" || exit

PAYLOAD="${1:-build/release/rhydesk-0.1.0-linux-x86_64.tar.gz}"
SOAK="$REPO_ROOT/build/release-soak"

if [ "${RELEASE_SOAK_INNER:-0}" != 1 ]; then
    if [ ! -f "$PAYLOAD" ]; then
        echo "release-soak: no payload at $PAYLOAD; run scripts/package-linux.sh first" >&2
        exit 1
    fi
    rm -rf "$SOAK"
    mkdir -p "$SOAK/nogen" "$SOAK/data"
    tar -xzf "$PAYLOAD" -C "$SOAK"
    TREE="$SOAK/$(tar -tzf "$PAYLOAD" | head -1 | cut -d/ -f1)"
    BIN="$TREE/usr/bin"
    if [ ! -x "$BIN/rhydeskd" ] || [ ! -x "$BIN/rhydesk" ]; then
        echo "release-soak: the payload has no usr/bin/rhydeskd or usr/bin/rhydesk" >&2
        exit 1
    fi
    XCLIP="$REPO_ROOT/build/rk5-xclip/usr/bin/xclip"
    if [ ! -x "$XCLIP" ]; then
        echo "release-soak: xclip missing (apt-get download xclip && dpkg -x xclip*.deb build/rk5-xclip)" >&2
        exit 1
    fi
    # Fresh identity for the soak, plus a peer record so the viewer can resolve
    # "hostbox" and a self-grant so the daemon accepts it; the host prompts once
    # for the session itself (yes y).
    XDG_DATA_HOME="$SOAK" "$BIN/rhydesk" init >/dev/null 2>&1
    python3 - "$SOAK/rhydesk" <<'EOF'
import base64, hashlib, json, os, sys
from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat

d = sys.argv[1]
data = open(os.path.join(d, "identity.bin"), "rb").read()
static = X25519PrivateKey.from_private_bytes(data[33:65]).public_key().public_bytes(Encoding.Raw, PublicFormat.Raw).hex()
ed = Ed25519PrivateKey.from_private_bytes(data[1:33]).public_key().public_bytes(Encoding.Raw, PublicFormat.Raw).hex()
digest = hashlib.sha256(b"rhYdesk device id v1" + bytes.fromhex(ed)).digest()[:20]
device_id = "-".join(base64.b32encode(digest).decode().rstrip("=")[i:i+4] for i in range(0, 32, 4))

path = os.path.join(d, "computers.json")
c = json.load(open(path)) if os.path.exists(path) else {"version": 2, "peers": []}
c["peers"] = [p for p in c["peers"] if p.get("alias") != "hostbox"]
c["peers"].append({"device_id": device_id, "public_key": ed,
                   "static_key": static, "alias": "hostbox", "advertised_name": "hostbox",
                   "platform": "linux", "pinned": False, "routes": [], "manual_routes": [],
                   "last_authenticated": 0, "grant_ref": None, "identity_changed": False})
json.dump(c, open(path, "w"), indent=1)

apath = os.path.join(d, "access.json")
a = json.load(open(apath)) if os.path.exists(apath) else {"version": 2, "generation": 1, "grants": []}
a["grants"].append({"issuer": device_id, "subject": device_id, "subject_name": "hostbox",
                    "scope": ["view", "control", "clipboard"], "expiry": None,
                    "revoked": False, "unattended_until": None})
json.dump(a, open(apath, "w"), indent=1)
EOF
    # One namespace with only loopback: the whole soak has no external network.
    exec env RELEASE_SOAK_INNER=1 \
        SOAK="$SOAK" TREE="$TREE" BIN="$BIN" XCLIP="$XCLIP" \
        REPO_ROOT="$REPO_ROOT" PAYLOAD="$PAYLOAD" \
        unshare -rn bash "$0" "$PAYLOAD"
fi

HOST_DISPLAY="" VIEWER_DISPLAY="" HOST_NUM=0
PORT=21201
DATA="$SOAK/rhydesk"
LOG="$SOAK/soak.log"
HOST_LOG="$SOAK/host.log"
VIEWER_LOG="$SOAK/viewer.log"
XVFB_LOG="$SOAK/xvfb.log"
METRICS="$SOAK/metrics.csv"
DURATION="${SOAK_DURATION:-7200}"

# The schedule: reconnect cycles, samples, the outage, the restart and the
# clipboard proof all follow from SOAK_DURATION.
CYCLE=$((DURATION / 22)); [ "$CYCLE" -lt 25 ] && CYCLE=25
SAMPLE_EVERY=$((DURATION / 24)); [ "$SAMPLE_EVERY" -lt 5 ] && SAMPLE_EVERY=5
OUTAGE_AT=$((DURATION * 70 / 100))
OUTAGE_LEN=$((DURATION / 10)); [ "$OUTAGE_LEN" -lt 30 ] && OUTAGE_LEN=30; [ "$OUTAGE_LEN" -gt 120 ] && OUTAGE_LEN=120
RESTART_AT=$((DURATION * 85 / 100))
CLIP_AT=$((DURATION / 2 + 7))

ip link set lo up
: > "$HOST_LOG"
: > "$VIEWER_LOG"
: > "$XVFB_LOG"
echo "== release soak: $(date -u +%FT%TZ), payload $PAYLOAD, ${DURATION}s" | tee "$LOG"
echo "t,label,daemon_rss_kib,viewer_rss_kib,daemon_cpu_pct,viewer_cpu_pct" > "$METRICS"

# Two display numbers nobody is using: a stale socket from a dead Xvfb would
# make the next start fail, and rhY's own displays stay untouched.
for n in $(seq 90 160); do
    [ -z "$HOST_DISPLAY" ] && [ ! -e "/tmp/.X11-unix/X$n" ] && { HOST_DISPLAY=":$n"; HOST_NUM=$n; }
    [ -n "$HOST_DISPLAY" ] && [ -z "$VIEWER_DISPLAY" ] && [ "$n" -gt "$HOST_NUM" ] && [ ! -e "/tmp/.X11-unix/X$n" ] && { VIEWER_DISPLAY=":$n"; }
done
if [ -z "$HOST_DISPLAY" ] || [ -z "$VIEWER_DISPLAY" ]; then
    echo "release-soak: no free X display in :90-:160" | tee -a "$LOG"
    exit 1
fi

VIEWER_PID=0 XVFB_PIDS=""
STUCK_FAILURES=0
RECONNECTS=0
TYPING_PROOF=0
OUTAGE_RECOVERED=0
CLIPBOARD_PROOF=0
LAST_RECONNECT=0
HOST_RESTARTED=0
OUTAGE_DONE=0
CLIP_DONE=0

cleanup() {
    stop_viewer
    stop_host
    [ -n "$XVFB_PIDS" ] && kill $XVFB_PIDS 2>/dev/null
    return 0
}
trap cleanup EXIT

# The displays live as long as the run does, and die with it: an early exit
# (a failed start, a killed run) must not leave an Xvfb behind on its display.
start_xvfb() {
    local display="$1" num="${1#:}" pid deadline
    rm -f "/tmp/.X11-unix/X$num"
    Xvfb "$display" -screen 0 1280x1024x24 >> "$XVFB_LOG" 2>&1 &
    pid=$!
    XVFB_PIDS="$XVFB_PIDS $pid"
    deadline=$((SECONDS + 20))
    while [ $SECONDS -lt $deadline ]; do
        [ -S "/tmp/.X11-unix/X$num" ] && return 0
        kill -0 "$pid" 2>/dev/null || break
        sleep 1
    done
    echo "release-soak: Xvfb on $display never came up" >> "$LOG"
    return 1
}

start_host() {
    DISPLAY=$HOST_DISPLAY PATH="$SOAK/nogen" \
        /bin/sh -c "/usr/bin/yes y | '$BIN/rhydeskd' --port $PORT --data-dir '$DATA'" \
        >> "$HOST_LOG" 2>&1 &
    local deadline=$((SECONDS + 20))
    while [ $SECONDS -lt $deadline ]; do
        if (exec 3<>"/dev/tcp/127.0.0.1/$PORT") 2>/dev/null; then return 0; fi
        sleep 1
    done
    echo "release-soak: daemon never listened on $PORT" >> "$LOG"
    return 1
}

stop_host() { pkill -f "rhydeskd --port $PORT" 2>/dev/null; sleep 1; }

log_lines() { [ -f "$1" ] && wc -l < "$1" || echo 0; }

start_viewer() {
    local start deadline
    start=$(log_lines "$VIEWER_LOG")
    DISPLAY=$VIEWER_DISPLAY XDG_DATA_HOME="$SOAK" "$BIN/rhydesk" connect hostbox --host "127.0.0.1:$PORT" \
        --save-frame "$SOAK/frame.ppm" >> "$VIEWER_LOG" 2>&1 &
    VIEWER_PID=$!
    deadline=$((SECONDS + 90))
    while [ $SECONDS -lt $deadline ]; do
        if tail -n +"$((start + 1))" "$VIEWER_LOG" 2>/dev/null | grep -q "connected to"; then
            return 0
        fi
        kill -0 "$VIEWER_PID" 2>/dev/null || return 1
        sleep 1
    done
    return 1
}

stop_viewer() {
    [ "$VIEWER_PID" != 0 ] && kill "$VIEWER_PID" 2>/dev/null
    VIEWER_PID=0
    sleep 1
}

viewer_window() {
    DISPLAY=$VIEWER_DISPLAY xdotool search --name "^rhYdesk$" 2>/dev/null | head -1
}

stuck_keys_check() {
    local label="$1" sym state
    for sym in Control_L Alt_L Shift_L Super_L; do
        state=$(DISPLAY=$HOST_DISPLAY python3 "$REPO_ROOT/scripts/vm/key-state.py" "$sym" 2>/dev/null)
        if [ "$state" = "down" ]; then
            echo "STUCK KEY: $sym down on the host at $label" >> "$LOG"
            STUCK_FAILURES=$((STUCK_FAILURES + 1))
        fi
    done
}

# ps dies with "process ID out of range" on an empty or zero pid, which is what
# the viewer's pid is between runs; a missing sample must not cost the run.
metric_of() {
    local field="$1" pid="$2" value
    [ -n "$pid" ] && [ "$pid" -gt 0 ] 2>/dev/null || { echo 0; return; }
    kill -0 "$pid" 2>/dev/null || { echo 0; return; }
    value=$(ps -o "$field=" -p "$pid" 2>/dev/null | tr -d ' ')
    [ -n "$value" ] && echo "$value" || echo 0
}

sample() {
    local label="$1" dpid vpid
    dpid=$(pgrep -f "rhydeskd --port $PORT" | head -1)
    vpid=$VIEWER_PID
    echo "$SECONDS,$label,$(metric_of rss "$dpid"),$(metric_of rss "$vpid"),$(metric_of pcpu "$dpid"),$(metric_of pcpu "$vpid")" >> "$METRICS"
}

# Put text on the host display's clipboard; the session's clipboard worker
# (200 ms poll) must carry it to the viewer display within a few seconds. xclip
# prints its waiting progress while it waits, so the getter's output is read
# from a file and matched as a substring, not compared whole.
clipboard_proof() {
    local nonce="soak-clip-$$-$RANDOM" setter
    echo -n "$nonce" | DISPLAY=$HOST_DISPLAY "$XCLIP" -selection clipboard -q >/dev/null 2>&1 &
    setter=$!
    sleep 3
    DISPLAY=$VIEWER_DISPLAY timeout 10 "$XCLIP" -selection clipboard -o > "$SOAK/clip.txt" 2>/dev/null
    grep -q "$nonce" "$SOAK/clip.txt" && CLIPBOARD_PROOF=1
    kill "$setter" 2>/dev/null
    return 0
}

input_burst() {
    local wid
    wid=$(viewer_window)
    [ -z "$wid" ] && return 0
    DISPLAY=$VIEWER_DISPLAY xdotool windowfocus "$wid" 2>/dev/null
    DISPLAY=$VIEWER_DISPLAY xdotool mousemove 400 300 2>/dev/null
    DISPLAY=$VIEWER_DISPLAY xdotool type "soak $(date +%s)" 2>/dev/null
    DISPLAY=$VIEWER_DISPLAY xdotool click 1 2>/dev/null
    DISPLAY=$VIEWER_DISPLAY xdotool click 5 2>/dev/null
}

start_xvfb "$HOST_DISPLAY" || exit 1
start_xvfb "$VIEWER_DISPLAY" || exit 1
start_host || exit 1
start_viewer || { echo "release-soak: first connect failed" >> "$LOG"; exit 1; }

START=$SECONDS
LAST_BURST=$START LAST_SAMPLE=$START
while :; do
    ELAPSED=$((SECONDS - START))
    [ $ELAPSED -ge $DURATION ] && break

    if [ $((ELAPSED - LAST_BURST)) -ge 20 ]; then
        LAST_BURST=$ELAPSED
        input_burst
    fi

    if [ $((ELAPSED - LAST_SAMPLE)) -ge $SAMPLE_EVERY ]; then
        LAST_SAMPLE=$ELAPSED
        sample "t=$ELAPSED"
        wid=$(viewer_window)
        if [ -n "$wid" ]; then
            DISPLAY=$VIEWER_DISPLAY xdotool windowsize "$wid" 1024 768 2>/dev/null
            sleep 2
            DISPLAY=$VIEWER_DISPLAY xdotool windowsize "$wid" 800 600 2>/dev/null
        fi
        stuck_keys_check "sample t=$ELAPSED"
    fi

    K=$((ELAPSED / CYCLE))
    if [ $K -ge 1 ] && [ $((ELAPSED % CYCLE)) -lt 2 ] && [ "$LAST_RECONNECT" != "$K" ]; then
        LAST_RECONNECT=$K
        stop_viewer
        if start_viewer; then
            RECONNECTS=$((RECONNECTS + 1))
            stuck_keys_check "reconnect $K"
        fi
    fi

    if [ $ELAPSED -ge $CLIP_AT ] && [ "$CLIP_DONE" != 1 ]; then
        CLIP_DONE=1
        clipboard_proof
    fi

    if [ $ELAPSED -ge $RESTART_AT ] && [ "$HOST_RESTARTED" != 1 ]; then
        HOST_RESTARTED=1
        stop_host
        stop_viewer
        if start_host && start_viewer; then RECONNECTS=$((RECONNECTS + 1)); fi
        stuck_keys_check "host restart"
    fi

    if [ $ELAPSED -ge $OUTAGE_AT ] && [ "$OUTAGE_DONE" != 1 ]; then
        OUTAGE_DONE=1
        ip link set lo down
        sleep "$OUTAGE_LEN"
        ip link set lo up
        stop_viewer
        if start_viewer; then
            OUTAGE_RECOVERED=1
            RECONNECTS=$((RECONNECTS + 1))
            stuck_keys_check "after outage"
        fi
    fi

    sleep 1
done

stop_viewer
sample "final"
stop_host

# Typing proof: a burst on the viewer display must arrive on the host display.
start_host
sleep 2
start_viewer
sleep 5
DISPLAY=$HOST_DISPLAY python3 "$REPO_ROOT/scripts/vm/xkey-listen.py" 12 > "$SOAK/xkey.txt" 2>&1 &
LISTENER=$!
sleep 1
input_burst
wait "$LISTENER" 2>/dev/null
grep -q "keypress=[1-9]" "$SOAK/xkey.txt" && TYPING_PROOF=1

PANICS=$(cat "$HOST_LOG" "$VIEWER_LOG" 2>/dev/null | grep -ci "panic" || true)
FRAME_SIZE=$(stat -c %s "$SOAK/frame.ppm" 2>/dev/null || echo 0)

# Memory plateau: daemon and viewer RSS in the last quarter must stay within
# 15% + 16 MiB of the median over the middle half of the run.
plateau() {
    local col="$1" med max lo hi
    lo=$((DURATION / 4)); hi=$((DURATION * 3 / 4))
    med=$(awk -F, -v lo="$lo" -v hi="$hi" -v c="$col" '$1>=lo && $1<=hi && $c>0 {print $c}' "$METRICS" | sort -n | \
        awk '{a[NR]=$1} END {if(NR==0){print 0} else {print (NR%2)? a[(NR+1)/2] : (a[NR/2]+a[NR/2+1])/2}}')
    max=$(awk -F, -v lo=$((DURATION - DURATION / 4)) -v c="$col" '$1>=lo && $c>0 {if($c>m)m=$c} END{print m+0}' "$METRICS")
    awk -v med="$med" -v max="$max" 'BEGIN {exit (max > med * 1.15 + 16384) ? 1 : 0}'
}

DAEMON_PLATEAU=0; VIEWER_PLATEAU=0; SAMPLED=0
if [ "$(awk -F, -v lo=$((DURATION / 4)) -v hi=$((DURATION * 3 / 4)) '$1>=lo && $1<=hi' "$METRICS" | wc -l)" -gt 0 ]; then
    SAMPLED=1
    plateau 3 && DAEMON_PLATEAU=1
    plateau 4 && VIEWER_PLATEAU=1
fi

RECONNECTS_MIN=$((DURATION / 330))
[ "$RECONNECTS_MIN" -gt 20 ] && RECONNECTS_MIN=20
[ "$RECONNECTS_MIN" -lt 1 ] && RECONNECTS_MIN=1

VERDICT=0
[ "$PANICS" -eq 0 ] || { VERDICT=1; echo "FAIL: $PANICS panic lines in the logs" >> "$LOG"; }
[ "$STUCK_FAILURES" -eq 0 ] || { VERDICT=1; echo "FAIL: $STUCK_FAILURES stuck-key findings" >> "$LOG"; }
[ "$RECONNECTS" -ge "$RECONNECTS_MIN" ] || { VERDICT=1; echo "FAIL: only $RECONNECTS reconnects (want >= $RECONNECTS_MIN)" >> "$LOG"; }
[ "$OUTAGE_RECOVERED" -eq 1 ] || { VERDICT=1; echo "FAIL: outage recovery not seen" >> "$LOG"; }
[ "$TYPING_PROOF" -eq 1 ] || { VERDICT=1; echo "FAIL: typing never arrived on the host display" >> "$LOG"; }
[ "$CLIPBOARD_PROOF" -eq 1 ] || { VERDICT=1; echo "FAIL: clipboard did not reach the viewer display" >> "$LOG"; }
[ "$FRAME_SIZE" -gt 1000 ] || { VERDICT=1; echo "FAIL: frame.ppm only $FRAME_SIZE bytes" >> "$LOG"; }
if [ "$SAMPLED" -eq 1 ]; then
    [ "$DAEMON_PLATEAU" -eq 1 ] || { VERDICT=1; echo "FAIL: daemon RSS did not plateau" >> "$LOG"; }
    [ "$VIEWER_PLATEAU" -eq 1 ] || { VERDICT=1; echo "FAIL: viewer RSS did not plateau" >> "$LOG"; }
fi

{
    echo "== release soak result: $(date -u +%FT%TZ)"
    echo "reconnects=$RECONNECTS (want >= $RECONNECTS_MIN) outage_recovered=$OUTAGE_RECOVERED typing_proof=$TYPING_PROOF clipboard_proof=$CLIPBOARD_PROOF"
    echo "panics=$PANICS stuck_failures=$STUCK_FAILURES frame_bytes=$FRAME_SIZE"
    echo "daemon_plateau=$DAEMON_PLATEAU viewer_plateau=$VIEWER_PLATEAU"
    awk -F, 'NR>1 {if($3>dm)dm=$3; if($4>vm)vm=$4; if($5>dc)dc=$5; if($6>vc)vc=$6} END {printf "max_rss_kib daemon=%d viewer=%d max_cpu_pct daemon=%s viewer=%s\n", dm, vm, dc, vc}' "$METRICS"
    awk -F, 'NR>1 && $3>0 {n++; s+=$3} END {if(n)printf "mean_rss_kib daemon=%d over %d samples\n", s/n, n}' "$METRICS"
    [ $VERDICT -eq 0 ] && echo "SOAK PASS" || echo "SOAK FAIL"
} | tee -a "$LOG"

exit $VERDICT