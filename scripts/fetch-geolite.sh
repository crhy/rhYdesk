#!/bin/bash
# fetch-geolite.sh (issue #40 step 3): download the pinned DB-IP Country Lite
# database the package build ships, and verify it against the sha256 recorded
# in crates/rhydesk-daemon/geolite.pin. The download happens only here, at
# build time; the daemon never touches the network for a place (it reads the
# file on this computer, or nothing).
#
# The file is taken from our own GitHub release "build-inputs" first, so a
# build does not depend on db-ip.com keeping its monthly files online; the
# db-ip.com URL in the pin file is the fallback. Both must have the pinned
# sha256 - one database, two places to fetch it from.
#
# Usage: bash scripts/fetch-geolite.sh [destination-file]
# The uncompressed .mmdb lands at the destination
# (default target/geolite/dbip-country-lite.mmdb, gitignored).
set -eu

REPO_ROOT=$(cd "$(dirname "$0")/.." && pwd)
PIN="$REPO_ROOT/crates/rhydesk-daemon/geolite.pin"
DEST="${1:-$REPO_ROOT/target/geolite/dbip-country-lite.mmdb}"
INPUTS_URL="https://github.com/crhy/rhYdesk/releases/download/build-inputs/dbip-country-lite.mmdb.gz"

pin() {
    grep "^$1 = " "$PIN" | head -1 | sed "s/^$1 = //"
}

FALLBACK_URL=$(pin url)
SHA256=$(pin sha256)

if [ -z "$FALLBACK_URL" ] || [ -z "$SHA256" ]; then
    echo "fetch-geolite: the pin file is incomplete ($PIN)" >&2
    exit 1
fi

mkdir -p "$(dirname "$DEST")"

# A file of its own: two package builds may run side by side.
PART=$(mktemp "$(dirname "$DEST")/dbip.XXXXXX.part")
trap 'rm -f "$PART"' EXIT

# One download attempt: a failing curl (release missing, site down) or a sha
# mismatch moves on to the next URL; the pinned sha256 decides either way.
fetch_from() {
    local url="$1"
    echo "fetch-geolite: trying $url"
    curl -fL --retry 2 -o "$PART" "$url" || return 1
    echo "$SHA256  $PART" | sha256sum -c - >/dev/null 2>&1 || return 1
    return 0
}

if fetch_from "$INPUTS_URL"; then
    :
elif fetch_from "$FALLBACK_URL"; then
    :
else
    echo "fetch-geolite: neither $INPUTS_URL nor $FALLBACK_URL gave the pinned database" >&2
    exit 1
fi

gunzip -c "$PART" > "$DEST"
echo "fetch-geolite: wrote $DEST"