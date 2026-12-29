#!/bin/bash
# TailRemote sway-owned-output path: host gets SWAYSOCK, captures the owned
# HEADLESS output; the marker is forced onto that output by unplugging HEADLESS-1.
set -e
R=/home/rhy/strata-fleet/repos/rhydesk
T=$R/target/ref/trtest
B=$R/target/ref/tailremote/linux/build
SM=$R/target/ref/deps/usr/bin/swaymsg
TOKEN=${TOKEN:-hhtok1}
export XDG_RUNTIME_DIR=$T WAYLAND_DISPLAY=wayland-1 WLR_BACKENDS=headless WLR_RENDERER=pixman
export LD_LIBRARY_PATH=$R/target/ref/deps/usr/lib/x86_64-linux-gnu
export PATH=$R/target/ref/deps/usr/bin:$PATH
: > $T/sway.cfg
for p in $(pgrep -f 'tailremote up'); do kill "$p" 2>/dev/null||true; done
for p in $(pgrep -x sway); do kill "$p" 2>/dev/null||true; done
for p in $(pgrep -f 'head2head/mark[e]r'); do kill "$p" 2>/dev/null||true; done
rm -f $T/sway-ipc.*.sock
sleep 1
setsid -f sway -d -c $T/sway.cfg >$T/sway-dbg.log 2>&1
sleep 2
SWAYPID=$(pgrep -x sway | head -1)
export SWAYSOCK=$T/sway-ipc.$(id -u).$SWAYPID.sock
# Host WITH SWAYSOCK -> sway path creates an owned HEADLESS output and captures it.
setsid -f env XDG_RUNTIME_DIR=$T WAYLAND_DISPLAY=wayland-1 SWAYSOCK=$SWAYSOCK LD_LIBRARY_PATH=$LD_LIBRARY_PATH \
  $B/tailremote up --direct --token "$TOKEN" --port 7442 --web-dir $R/target/ref/tailremote/web >$T/host.log 2>&1
sleep 3
# Find the owned output TailRemote created (a HEADLESS-* that is not HEADLESS-1).
OWNED=$($SM -t get_outputs | python3 -c "import json,sys;names=[o['name'] for o in json.load(sys.stdin)];print(next((n for n in names if n!='HEADLESS-1'),''))")
# Unplug the auto HEADLESS-1 so the marker's only output is the owned one.
$SM output HEADLESS-1 unplug >/dev/null 2>&1 || true
sleep 1
[ -n "$OWNED" ] && $SM output "$OWNED" mode 1024x768@60Hz >/dev/null 2>&1 || true
setsid -f env XDG_RUNTIME_DIR=$T WAYLAND_DISPLAY=wayland-1 MARKER_PPM=$T/host.ppm $R/scripts/head2head/marker >$T/marker.log 2>&1
sleep 1
echo "owned=$OWNED"
$SM -t get_outputs | python3 -c "import json,sys;[print(' ',o.get('name'),o.get('current_mode',{}).get('width'),'x',o.get('current_mode',{}).get('height'),'@',o.get('current_mode',{}).get('refresh')) for o in json.load(sys.stdin)]"
echo "host: $(pgrep -f 'tailremote up') marker: $(pgrep -f 'head2head/mark[e]r')"
tail -3 $T/host.log