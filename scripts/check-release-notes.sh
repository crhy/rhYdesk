#!/bin/bash
# check-release-notes.sh (task rk11 step 3, issue #5): the release notes name the
# files the build really produces. Every artefact name in docs/releases/<version>.md
# must equal what scripts/package-linux.sh and .github/workflows/release.yml produce
# (the .deb with its revision, the tar.gz, the wallet APK), and the text may list no
# other artefact. The release job's SHA256SUMS glob must cover every name, or the
# notes would list a file SHA256SUMS does not contain.
set -euo pipefail
cd "$(dirname "$0")/.."

version="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)"
[[ -n "$version" ]] || { echo "error: no workspace version in Cargo.toml" >&2; exit 1; }

# The .deb revision default lives in package-linux.sh; the notes must carry it.
revision="$(sed -n 's/^revision=${RHYDESK_DEB_REVISION:-\([0-9][0-9]*\)}$/\1/p' scripts/package-linux.sh | head -1)"
[[ -n "$revision" ]] || { echo "error: no RHYDESK_DEB_REVISION default in scripts/package-linux.sh" >&2; exit 1; }

# The APK name lives in release.yml's android job Collect step.
grep -q "dist/rhydesk-wallet-\${RHYDESK_VERSION}.apk" .github/workflows/release.yml \
    || { echo "error: release.yml no longer builds dist/rhydesk-wallet-<version>.apk" >&2; exit 1; }

deb="rhydesk_${version}-${revision}_amd64.deb"
tarball="rhydesk-${version}-linux-x86_64.tar.gz"
apk="rhydesk-wallet-${version}.apk"
expected="$deb $tarball $apk"

# The release job's SHA256SUMS glob must match every artefact name.
glob="$(sed -n 's/.*sha256sum \(rhydesk[^ >]*\) > SHA256SUMS.*/\1/p' .github/workflows/release.yml | head -1)"
[[ -n "$glob" ]] || { echo "error: release.yml has no 'sha256sum <glob> > SHA256SUMS' line" >&2; exit 1; }
for name in $expected; do
    # shellcheck disable=SC2053
    [[ "$name" == $glob ]] || { echo "error: release.yml SHA256SUMS glob '$glob' misses $name" >&2; exit 1; }
done

notes="docs/releases/${version}.md"
[[ -f "$notes" ]] || { echo "error: $notes does not exist" >&2; exit 1; }

# Every artefact-shaped name the notes mention.
listed="$(grep -oE 'rhydesk[A-Za-z0-9._-]*\.(deb|tar\.gz|apk)' "$notes" | sort -u)"
want="$(printf '%s\n' $expected | sort -u)"
if [[ "$listed" != "$want" ]]; then
    echo "error: $notes names differ from what the build produces" >&2
    echo "expected:" >&2
    printf '  %s\n' $expected >&2
    echo "listed in the notes:" >&2
    printf '  %s\n' $listed >&2
    exit 1
fi

grep -q 'SHA256SUMS' "$notes" || { echo "error: $notes does not mention SHA256SUMS" >&2; exit 1; }
echo "OK: $notes names the real artefacts: $expected"