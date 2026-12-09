#!/usr/bin/env bash
# The webcompat add-on AAR pinned in android/webcompat.lock (modelled on scripts/update-webcompat-resources.sh).
#
#   update-webcompat.sh            fetch the AAR into the cache if it is not there, check its SHA-256
#                            against the lock, print the path of the checked file
#   update-webcompat.sh --check    the same without the path (what the Gradle build runs); exit 1 on a
#                            hash mismatch, exit 2 when the file cannot be fetched
#   update-webcompat.sh --pin      download the AAR named in the lock and write its SHA-256 into the lock
#                            (after changing WEBCOMPAT_VERSION / WEBCOMPAT_AAR for a new release)
#   update-webcompat.sh --path     print where the cached file is expected (no network, no check)
#
# Cache: $KRUNK_WEBCOMPAT_CACHE, default ~/.cache/krunk/webcompat; one folder per version. A cached file that
# does not match the lock is never used and never overwritten silently: delete it or fix the lock.
# KRUNK_WEBCOMPAT_LOCK points at another lock file (the build's hash-mismatch test uses it).
# Needs curl and sha256sum.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
lock="${KRUNK_WEBCOMPAT_LOCK:-$here/../webcompat.lock}"
[ -f "$lock" ] || { echo "update-webcompat: no lock file at $lock" >&2; exit 2; }
# shellcheck source=/dev/null
source "$lock"
: "${WEBCOMPAT_VERSION:?missing in $lock}" "${WEBCOMPAT_AAR:?missing in $lock}"
cache="${KRUNK_WEBCOMPAT_CACHE:-$HOME/.cache/krunk/webcompat}/$WEBCOMPAT_VERSION"
file="$cache/$(basename "$WEBCOMPAT_AAR")"

fetch() { # fetch <destination>
  mkdir -p "$(dirname "$1")"
  local tmp="$1.part"
  if ! curl -fsSL --retry 3 -o "$tmp" "$WEBCOMPAT_AAR"; then
    rm -f "$tmp"
    echo "update-webcompat: cannot download $WEBCOMPAT_AAR" >&2
    return 2
  fi
  mv "$tmp" "$1"
}

sum() { sha256sum "$1" | cut -d' ' -f1; }

case "${1:-}" in
  --path)
    echo "$file"
    ;;
  --pin)
    fetch "$file" || exit 2
    have=$(sum "$file")
    sed -i "s/^WEBCOMPAT_SHA256=.*/WEBCOMPAT_SHA256=$have/" "$lock"
    echo "pinned webcompat add-on $WEBCOMPAT_VERSION: $have"
    ;;
  "" | --check)
    : "${WEBCOMPAT_SHA256:?missing in $lock}"
    if [ ! -f "$file" ]; then
      fetch "$file" || exit 2
    fi
    have=$(sum "$file")
    if [ "$have" != "$WEBCOMPAT_SHA256" ]; then
      echo "update-webcompat: hash mismatch for webcompat add-on $WEBCOMPAT_VERSION" >&2
      echo "  file:     $file" >&2
      echo "  got:      $have" >&2
      echo "  expected: $WEBCOMPAT_SHA256 ($lock)" >&2
      exit 1
    fi
    if [ "${1:-}" = "--check" ]; then
      echo "webcompat add-on $WEBCOMPAT_VERSION ok ($have)"
    else
      echo "$file"
    fi
    ;;
  *)
    sed -n '2,16p' "$0"
    exit 2
    ;;
esac
