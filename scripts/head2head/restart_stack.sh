#!/bin/bash
# Clean restart of the TailRemote head-to-head stack: sway, host (with SWAYSOCK), marker.
set -e
R=/home/rhy/strata-fleet/repos/rhydesk
TOKEN=${TOKEN:-hhtok1}
T=$R/target/ref/trtest
B=$R/target/ref/tailremote/linux/build
export XDG_RUNTIME_DIR=$T
export WAYLAND_DISPLAY=wayland-1
export WLR_BACKENDS=headless
export WLR_RENDERER=pixman
export LD_LIBRARY_PATH=$R/target/ref/deps/usr/lib/x86_64-linux-gnu
export PATH=$R/target/ref/deps/usr/bin:$PATH
: > $T/sway.cfg
# Kill old stack and stale IPC sockets so we never bind to a dead sway.
for p in $(pgrep -f 'tailremote up'); do kill "$p" 2>/dev/null || true; done
for p in $(pgrep -x sway); do kill "$p" 2>/dev/null || true; done
for p in $(pgrep -f 'head2head/mark[e]r'); do kill "$p" 2>/dev/null || true; done
rm -f $T/sway-ipc.*.sock
sleep 1
setsid -f sway -d -c $T/sway.cfg >$T/sway-dbg.log 2>&1
sleep 2
SWAYPID=$(pgrep -x sway | head -1)
SWAYSOCK=$T/sway-ipc.$(id -u).$SWAYPID.sock
export SWAYSOCK
# Give the auto-created headless output a real mode+refresh so damage/frame
# processing works (config @60 is rejected, runtime mode is not).
$R/target/ref/deps/usr/bin/swaymsg output HEADLESS-1 mode 1024x768@60Hz >/dev/null 2>&1 || true
# Generic wayland screencopy path (no SWAYSOCK) captures HEADLESS-1 where the marker lives.
setsid -f env XDG_RUNTIME_DIR=$T WAYLAND_DISPLAY=wayland-1 LD_LIBRARY_PATH=$LD_LIBRARY_PATH \
  $B/tailremote up --direct --token "$TOKEN" --port 7442 --web-dir $R/target/ref/tailremote/web >$T/host.log 2>&1
sleep 2
setsid -f env XDG_RUNTIME_DIR=$T WAYLAND_DISPLAY=wayland-1 MARKER_PPM=$T/host.ppm $R/scripts/head2head/marker >$T/marker.log 2>&1
sleep 1
echo "sway: $(pgrep -x sway)"
echo "host: $(pgrep -f 'tailremote up')"
echo "marker: $(pgrep -f 'head2head/mark[e]r')"
echo "SWAYSOCK=$SWAYSOCK"
$R/target/ref/deps/usr/bin/swaymsg -t get_outputs | python3 -c "
import json,sys
for o in json.load(sys.stdin): print('output', o.get('name'), o.get('width'), o.get('height'), o.get('refresh'))"
tail -3 $T/host.log