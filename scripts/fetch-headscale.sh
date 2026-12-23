#!/bin/bash
# fetch-headscale.sh (task rd18): download the pinned Headscale release for the
# optional managed mesh and verify it against the sha256 recorded in
# crates/rhydesk-mesh/headscale.pin. The download happens only here, at setup
# time; the crate's tests never touch the network (they use a fake binary).
#
# Usage: bash scripts/fetch-headscale.sh [destination-directory]
# The binary lands in the destination (default: target/headscale, gitignored).
set -eu

REPO_ROOT=$(cd "$(dirname "$0")/.." && pwd)
PIN="$REPO_ROOT/crates/rhydesk-mesh/headscale.pin"
DEST="${1:-$REPO_ROOT/target/headscale}"

pin() {
    grep "^$1 = " "$PIN" | head -1 | sed "s/^$1 = //"
}

VERSION=$(pin version)
SHA256=$(pin sha256)
ASSET=$(pin asset)

if [ -z "$VERSION" ] || [ -z "$SHA256" ] || [ -z "$ASSET" ]; then
    echo "fetch-headscale: the pin file is incomplete ($PIN)" >&2
    exit 1
fi

URL="https://github.com/juanfont/headscale/releases/download/$VERSION/$ASSET"
echo "fetch-headscale: $URL"
mkdir -p "$DEST"

# A file of its own: the tests run side by side and may all fetch at once.
PART=$(mktemp "$DEST/$ASSET.XXXXXX.part")
trap 'rm -f "$PART"' EXIT
curl -fL --retry 3 -o "$PART" "$URL"

echo "$SHA256  $PART" | sha256sum -c - || {
    echo "fetch-headscale: sha256 mismatch - the download is not the pinned release" >&2
    exit 1
}

chmod 755 "$PART"
mv "$PART" "$DEST/$ASSET"
echo "fetch-headscale: verified $DEST/$ASSET ($VERSION)"