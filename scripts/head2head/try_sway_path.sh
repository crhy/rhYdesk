#!/bin/bash
R=/home/rhy/strata-fleet/repos/rhydesk
T=$R/target/ref/trtest
B=$R/target/ref/tailremote/linux/build
SM=$R/target/ref/deps/usr/bin/swaymsg
export XDG_RUNTIME_DIR=$T WAYLAND_DISPLAY=wayland-1 WLR_BACKENDS=headless WLR_RENDERER=pixman
export LD_LIBRARY_PATH=$R/target/ref/deps/usr/lib/x86_64-linux-gnu
export PATH=$R/target/ref/deps/usr/bin:$PATH
: > $T/sway.cfg
for p in $(pgrep -f 'tailremote up'); do kill "$p" 2>/dev/null||true; done
for p in $(pgrep -x sway); do kill "$p" 2>/dev/null||true; done
for p in $(pgrep -f 'head2head/mark[e]r'); do kill "$p" 2>/dev/null||true; done
rm -f $T/sway-ipc.*.sock; sleep 1
setsid -f sway -d -c $T/sway.cfg >$T/sway-dbg.log 2>&1; sleep 2
SWAYPID=$(pgrep -x sway|head -1); export SWAYSOCK=$T/sway-ipc.$(id -u).$SWAYPID.sock
$SM output HEADLESS-1 mode 1024x768@60Hz >/dev/null 2>&1||true
setsid -f env XDG_RUNTIME_DIR=$T WAYLAND_DISPLAY=wayland-1 SWAYSOCK=$SWAYSOCK LD_LIBRARY_PATH=$LD_LIBRARY_PATH \
  $B/tailremote up --direct --token hhtok1 --port 7442 --web-dir $R/target/ref/tailremote/web >$T/host.log 2>&1
sleep 2
setsid -f env XDG_RUNTIME_DIR=$T WAYLAND_DISPLAY=wayland-1 MARKER_PPM=$T/host.ppm $R/scripts/head2head/marker >$T/marker.log 2>&1; sleep 1
MP=$(pgrep -f 'head2head/mark[e]r'|head -1)
rm -f $T/viewer.ppm
timeout 120 python3 $R/scripts/head2head/tr_run.py --url "http://127.0.0.1:7442/t/hhtok1" --chrome-port 9464 \
  --samples 24 --motion-ms 1000 --marker-pid $MP --host-ppm $T/host.ppm --viewer-ppm $T/viewer.ppm --out $T/tr13.json 2>&1 | tail -6
echo "=== outputs ==="
$SM -t get_outputs | python3 -c "import json,sys;[print(o['name'],o.get('current_mode',{}).get('width'),'x',o.get('current_mode',{}).get('height'),'@',o.get('current_mode',{}).get('refresh')) for o in json.load(sys.stdin)]"
echo "=== viewer cells ==="
python3 - <<'EOF'
import os
p='/home/rhy/strata-fleet/repos/rhydesk/target/ref/trtest/viewer.ppm'
if not os.path.exists(p): print('missing'); raise SystemExit
d=open(p,'rb').read(); parts=d.split(b'\n',3); w,h=[int(x) for x in parts[1].split()[:2]]; px=parts[3]
def red(x,y):
    i=(y*w+x)*3; return px[i]>150 and px[i+1]<100 and px[i+2]<100
print(f'{w}x{h}: '+''.join('R' if red(400+(i%8)*60+20,300+(i//8)*60+20) else '.' for i in range(24)))
EOF