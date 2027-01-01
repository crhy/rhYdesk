#!/bin/bash
# Rebuild marker, restart it, run vkbd_test, report marker key log + red pixels.
set -e
R=/home/rhy/strata-fleet/repos/rhydesk
T=$R/target/ref/trtest
B=$R/target/ref/tailremote/linux/build
export PKG_CONFIG_PATH=$R/target/ref/deps/usr/lib/x86_64-linux-gnu/pkgconfig
export LD_LIBRARY_PATH=$R/target/ref/deps/usr/lib/x86_64-linux-gnu
gcc -O2 $R/scripts/head2head/marker.c $B/xdg-shell-protocol.c -o $R/scripts/head2head/marker -I$B $(pkg-config --cflags --libs wayland-client)
gcc -O0 $R/scripts/head2head/vkbd_test.c $B/virtual-keyboard-unstable-v1-protocol.c -I$B $(pkg-config --cflags --libs wayland-client) -o $R/scripts/head2head/vkbd_test
for p in $(pgrep -f 'head2head/mark[e]r'); do python3 -c "import os,signal,sys; os.kill(int(sys.argv[1]), signal.SIGTERM)" "$p"; done
sleep 0.5
setsid -f env XDG_RUNTIME_DIR=$T WAYLAND_DISPLAY=wayland-1 MARKER_PPM=$T/host.ppm $R/scripts/head2head/marker >$T/marker.log 2>&1
sleep 1
MP=$(pgrep -f 'head2head/mark[e]r' | head -1)
echo "marker pid: $MP"
cat $T/marker.log
rm -f $T/host.ppm
timeout 10 env XDG_RUNTIME_DIR=$T WAYLAND_DISPLAY=wayland-1 $R/scripts/head2head/vkbd_test
sleep 0.3
python3 -c "import os,signal,sys; os.kill(int(sys.argv[1]), signal.SIGUSR2)" "$MP"
sleep 0.5
echo "--- marker.log ---"
cat $T/marker.log
python3 - "$T/host.ppm" <<'EOF'
import sys
data = open(sys.argv[1], 'rb').read()
px = data[data.index(b'255\n') + 4:]
red = sum(1 for i in range(0, len(px), 3) if px[i] > 200 and px[i+1] < 80 and px[i+2] < 80)
print('red pixels:', red)
EOF