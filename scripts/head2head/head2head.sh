#!/bin/bash
# Head-to-head: rhYdesk vs TailRemote, identical 1024x768 private displays over
# loopback, alternating runs. Emits one combined CSV and a summary.
#
# Usage: head2head.sh [N]   (default N=5)
set -u
R=/home/rhy/strata-fleet/repos/rhydesk
T=$R/target/ref/trtest
H2H=$R/scripts/head2head
N=${1:-5}
OUT=$T/h2h
mkdir -p $OUT
: > $OUT/combined.csv
: > $OUT/summary.txt

# Shared display/marker geometry (must match marker.c and the rhYdesk harness).
MX=400 MY=300 STEP=60 SIZE=40 COLS=8

run_rhydesk() {
  local i=$1
  local log=$OUT/rhydesk-$i.log
  bash $H2H/cleanup.sh >/dev/null 2>&1
  ( cd $R && RHYDESK_REQUIRE_XVFB=1 RHYDESK_PERF_SAMPLES=24 RHYDESK_PERF_MOTION_MS=3000 \
      timeout 180 cargo test -p rhydesk-cli --test perf_input_to_display -- --nocapture ) \
      >"$log" 2>&1
  # The CSV row is the last line starting with the run id.
  local row
  row=$(grep '^xd31-loopback,' "$log" | tail -1)
  echo "$row" >> $OUT/combined.csv
  # Pull input p50/p95/p99, fps, freezes, wire bytes from the row (cols 18,19,20,21,25,30).
  echo "$row" | awk -F, -v i=$i '{
    printf "rhYdesk run %d: p50 %s ms, p95 %s ms, p99 %s ms, fps %s, freezes %s, wire %s B\n",
      i, $18, $19, $20, $21, $25, $30 }' >> $OUT/summary.txt
}

run_tailremote() {
  local i=$1
  local port=$((9450 + i))
  local token=hhtok$i
  local log=$OUT/tailremote-$i.log
  TOKEN=$token bash $H2H/restart_stack.sh >"$OUT/tr-restart-$i.log" 2>&1
  local mp
  mp=$(pgrep -f 'head2head/mark[e]r' | head -1)
  rm -f $T/host.ppm $T/viewer.ppm
  timeout 200 python3 $H2H/tr_run.py --url "http://127.0.0.1:7442/t/$token" \
    --chrome-port $port --samples 24 --motion-ms 3000 --marker-pid "$mp" \
    --host-ppm $T/host.ppm --viewer-ppm $T/viewer.ppm \
    --out $OUT/tailremote-$i.json --csv $OUT/tr-$i.csv >"$log" 2>&1
  # Convert the TailRemote JSON into the same column order as rhYdesk's row.
  python3 - "$OUT/tailremote-$i.json" "$OUT/combined.csv" "$i" <<'PY'
import json, sys
j = json.load(open(sys.argv[1]))
csv_path, i = sys.argv[2], sys.argv[3]
# 41 columns mirroring docs/performance-results.csv; fill what we measured.
row = ["xd31-loopback", "", "TailRemote", "", "linux-headless-sway", "chrome-cdp",
       "loopback", "typing-then-motion", "loopback", "1024", "768", "", "", "0", "0",
       "3.0", "24",
       f"{j['input_p50_ms']:.1f}", f"{j['input_p95_ms']:.1f}", f"{j['input_p99_ms']:.1f}",
       f"{j['motion_fps']:.1f}", "0", "", "", str(j["freezes"]), "", "", "",
       str(j["wire_bytes"]), "", "", "", "", "", "", "", "", "", "", "",
       "", "", "headless sway generic screencopy; NVENC unavailable, software encode"]
with open(csv_path, "a") as f:
    f.write(",".join(row) + "\n")
print(f"TailRemote run {i}: p50 {j['input_p50_ms']:.1f} ms, p95 {j['input_p95_ms']:.1f} ms, "
      f"p99 {j['input_p99_ms']:.1f} ms, fps {j['motion_fps']:.1f}, "
      f"freezes {j['freezes']}, wire {j['wire_bytes']} B, bitrate {j['bitrate_kbps']} kbps")
PY
  # Append the human line to summary too.
  python3 -c "import json;j=json.load(open('$OUT/tailremote-$i.json'));print(f\"TailRemote run $i: p50 {j['input_p50_ms']:.1f} ms, p95 {j['input_p95_ms']:.1f} ms, p99 {j['input_p99_ms']:.1f} ms, fps {j['motion_fps']:.1f}, freezes {j['freezes']}, wire {j['wire_bytes']} B\")" >> $OUT/summary.txt
  # Clean chrome so the next run starts fresh.
  pkill -f "remote-debugging-port=$port" 2>/dev/null || true
}

for i in $(seq 1 $N); do
  echo "=== run $i/$N ===" | tee -a $OUT/summary.txt
  run_rhydesk $i
  run_tailremote $i
done

echo "" | tee -a $OUT/summary.txt
echo "=== combined CSV ===" | tee -a $OUT/summary.txt
cat $OUT/combined.csv | tee -a $OUT/summary.txt