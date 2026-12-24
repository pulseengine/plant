#!/usr/bin/env bash
# A refused install must be refused BEFORE the download is used: install.sh may
# neither run the archive's binary nor leave it in DEST. Looking only at the exit
# code would miss a check that still runs, but too late.
#
#   action/test-refusal.sh VERSION     needs network, cosign and tar
#
# Offers install.sh a fake release of VERSION whose `plant` leaves a mark when it
# runs: once with the genuine signed sums (the checksum must refuse it), once
# with sums rewritten to match the fake (the signature must refuse them).
# Exit 0 both refused in time, 1 not, 2 could not set up.
set -uo pipefail
version=${1:?usage: test-refusal.sh VERSION}
here=$(cd "$(dirname "$0")" && pwd)
w=$(mktemp -d) || exit 2
trap 'rm -rf "${w:?}"' EXIT
cant() { echo "test-refusal: COULD NOT RUN: $*" >&2; exit 2; }

tag="v$version"
rel="$w/releases/$tag"
mkdir -p "$rel" "$w/fake" || cant "no work directory"
for f in SHA256SUMS.txt SHA256SUMS.txt.cosign.bundle; do
  curl -fsSL --retry 3 -o "$rel/$f" "https://github.com/pulseengine/plant/releases/download/$tag/$f" ||
    cant "cannot download $f for $tag"
  # curl 8.14.1 on macOS exits 0 after a failed download with --retry.
  [ -s "$rel/$f" ] || cant "the download of $f for $tag is empty or missing"
done
printf '#!/bin/sh\n: > "%s/ran"\necho "plant %s"\n' "$w" "$version" > "$w/fake/plant"
chmod +x "$w/fake/plant"
tar -czf "$w/fake.tar.gz" -C "$w/fake" plant || cant "tar failed"
archives=$(sed -n "s|^[0-9a-f]*  \(\./\)\{0,1\}\(plant-$tag-.*\.tar\.gz\)\$|\2|p" "$rel/SHA256SUMS.txt")
[ -n "$archives" ] || cant "no archive in the sums of $tag"
for a in $archives; do cp "$w/fake.tar.gz" "$rel/$a"; done

bad=0
refused() { # case, expected message
  local out rc
  rm -f "$w/ran"
  out=$(PLANT_RELEASES="file://$w/releases" "$here/install.sh" "$version" "$w/dest-$1" 2>&1)
  rc=$?
  [ "$rc" = 1 ] || { echo "FAIL $1: install exited $rc, expected 1"; bad=1; }
  grep -qF -- "$2" <<<"$out" || { echo "FAIL $1: not refused with '$2'"; echo "$out"; bad=1; }
  [ ! -e "$w/ran" ] || { echo "FAIL $1: the unverified binary was run"; bad=1; }
  [ -z "$(find "$w/dest-$1" -type f 2>/dev/null)" ] || { echo "FAIL $1: the unverified binary is in DEST"; bad=1; }
}
refused wrong-checksum "sha256 mismatch"
sum=$( (sha256sum "$w/fake.tar.gz" 2>/dev/null || shasum -a 256 "$w/fake.tar.gz") | cut -d' ' -f1)
for a in $archives; do echo "$sum  ./$a"; done > "$rel/SHA256SUMS.txt"
refused wrong-signature "cosign rejected SHA256SUMS.txt"
[ "$bad" = 0 ] && echo "test-refusal: both fakes refused before use"
exit "$bad"
