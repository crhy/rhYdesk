#!/bin/bash
# fetch-geolite.sh (issue #40 step 3): download the pinned DB-IP Country Lite
# database the package build ships, and verify it against the sha256 recorded
# in crates/rhydesk-daemon/geolite.pin. The download happens only here, at
# build time; the daemon never touches the network for a place (it reads the
# file on this computer, or nothing).
#
# Usage: bash scripts/fetch-geolite.sh [destination-file]
# The uncompressed .mmdb lands at the destination
# (default target/geolite/dbip-country-lite.mmdb, gitignored).
set -eu

REPO_ROOT=$(cd "$(dirname "$0")/.." && pwd)
PIN="$REPO_ROOT/crates/rhydesk-daemon/geolite.pin"
DEST="${1:-$REPO_ROOT/target/geolite/dbip-country-lite.mmdb}"

pin() {
    grep "^$1 = " "$PIN" | head -1 | sed "s/^$1 = //"
}

URL=$(pin url)
SHA256=$(pin sha256)

if [ -z "$URL" ] || [ -z "$SHA256" ]; then
    echo "fetch-geolite: the pin file is incomplete ($PIN)" >&2
    exit 1
fi

echo "fetch-geolite: $URL"
mkdir -p "$(dirname "$DEST")"

# A file of its own: two package builds may run side by side.
PART=$(mktemp "$(dirname "$DEST")/dbip.XXXXXX.part")
trap 'rm -f "$PART"' EXIT
curl -fL --retry 3 -o "$PART" "$URL"

echo "$SHA256  $PART" | sha256sum -c - || {
    echo "fetch-geolite: sha256 mismatch - the download is not the pinned database" >&2
    exit 1
}

gunzip -c "$PART" > "$DEST"
echo "fetch-geolite: wrote $DEST"