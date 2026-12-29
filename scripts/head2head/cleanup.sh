#!/bin/bash
# Kill everything the head-to-head stack leaves behind.
for p in $(pgrep -f 'tailremote up'); do kill "$p" 2>/dev/null||true; done
for p in $(pgrep -x sway); do kill "$p" 2>/dev/null||true; done
for p in $(pgrep -f 'head2head/mark[e]r'); do kill "$p" 2>/dev/null||true; done
for p in $(pgrep -f 'remote-debugging-port=94'); do kill "$p" 2>/dev/null||true; done
for p in $(pgrep -x Xvfb); do kill "$p" 2>/dev/null||true; done
sleep 1
echo "remaining: $(pgrep -x sway|wc -l) sway, $(pgrep -f 'tailremote up'|wc -l) tailremote, $(pgrep -x Xvfb|wc -l) xvfb, $(pgrep -f 'remote-debugging-port=94'|wc -l) chrome"