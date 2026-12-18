#!/usr/bin/env bash
# The before/after contact sheet (task rd45 step 6): one row per screen with
# the BEFORE capture beside the AFTER capture, preceded by close-ups of the
# session bar so the redesign can be judged at a readable size. Both columns
# come from the same harness (app/test/rd45_screens_test.dart), so the only
# thing that differs between them is the code.
#
#   app/scripts/make-before-after.sh build/rd45/before build/rd45/after \
#     build/rd45/before-after.png
set -euo pipefail

before=${1:?before dir}
after=${2:?after dir}
out=${3:?output png}
# /tmp is RAM on this machine, so the scratch stays under the ignored build/.
work=$(mktemp -d "$(dirname "$out")/sheet.XXXXXX")
trap 'rm -rf "$work"' EXIT

navy='#070c16'
panel='#0c1626'
ink='#e8edf5'
muted='#8fa3bf'
width=1160

# A caption strip above an image, so every column says which side it is.
captioned() {
  local src=$1 dst=$2 caption=$3 w
  w=$(identify -format %w "$src")
  convert \
    \( -size "${w}x26" xc:"$panel" -fill "$muted" -pointsize 15 \
       -gravity center -annotate 0 "$caption" \) \
    "$src" -append "$dst"
}

# One labelled column: the capture resized to fit, with its caption above.
column() {
  local src=$1 dst=$2 caption=$3 maxw=$4 maxh=$5
  convert "$src" -resize "${maxw}x${maxh}" "$work/img.png"
  captioned "$work/img.png" "$dst" "$caption"
}

# One row: BEFORE beside AFTER, padded to the sheet's fixed width so the rows
# can be stacked.
row() {
  local name=$1 dst=$2
  column "$before/$name" "$work/b.png" "BEFORE  $name" 560 320
  column "$after/$name" "$work/a.png" "AFTER  $name" 560 320
  montage "$work/b.png" "$work/a.png" -tile 2x1 -geometry +10+8 \
    -background "$navy" "$work/pair.png"
  convert "$work/pair.png" -background "$navy" -gravity center \
    -extent "${width}x" "$dst"
}

# The bar close-up: the top strip of the session capture at the sheet's full
# width, BEFORE above AFTER, so the bar's glass, pill and the single red
# disconnect can actually be judged.
closeup() {
  local name=$1 dst=$2 strip=$3 sw
  # An explicit pixel width: ImageMagick misparses a percentage width mixed
  # with an absolute height in -crop.
  sw=$(identify -format %w "$before/$name")
  convert "$before/$name" -crop "${sw}x${strip}+0+0" +repage \
    -resize "${width}x" "$work/b.png"
  convert "$after/$name" -crop "${sw}x${strip}+0+0" +repage \
    -resize "${width}x" "$work/a.png"
  captioned "$work/b.png" "$work/b2.png" "BEFORE  $name - session bar"
  captioned "$work/a.png" "$work/a2.png" "AFTER  $name - session bar"
  montage "$work/b2.png" "$work/a2.png" -tile 1x2 -geometry +0+6 \
    -background "$navy" "$dst"
}

# The close-ups first: rhY judges the bar, not the whole window.
closeup session-light-1366x768.png "$work/c1.png" 96
closeup session-dark-1366x768.png "$work/c2.png" 96
closeup phone-session-light.png "$work/c3.png" 96
closeup phone-session-dark.png "$work/c4.png" 96
montage "$work/c1.png" "$work/c2.png" "$work/c3.png" "$work/c4.png" \
  -mode concatenate -tile 1x4 -geometry +0+12 -background "$navy" \
  "$work/closeups.png"

# Then every screen of the set, before beside after.
: >"$work/rows.txt"
for name in $(cd "$before" && ls *.png | sort); do
  row "$name" "$work/row.png"
  printf '%s\n' "$work/row.png" >>"$work/rows.txt"
done

convert -size "${width}x64" xc:"$navy" -fill "$ink" -pointsize 26 \
  -gravity center -annotate 0 'rhYdesk rd45 - before / after' "$work/title.png"
convert -size "${width}x40" xc:"$navy" -fill "$muted" -pointsize 17 \
  -gravity center \
  -annotate 0 'session bar close-ups, then every screen of the capture set' \
  "$work/subtitle.png"

# shellcheck disable=SC2046  # the row paths are mktemp-generated, no spaces
magick "$work/title.png" "$work/subtitle.png" "$work/closeups.png" \
  $(cat "$work/rows.txt") -append "$out"

identify "$out"