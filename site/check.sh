#!/bin/sh
# Compares what a server sends with site/public:   sh site/check.sh https://tapehand.sh
set -eu
cd "$(dirname "$0")/public"
got=$(mktemp)
trap 'rm -f "$got"' EXIT
# It waits up to two minutes, because a server that was just started, or a domain that was just added, takes a while.
check() { # SERVER PATH FILE TYPE
  type=$(curl -fsS --retry 60 --retry-all-errors --retry-delay 2 -o "$got" -w '%{content_type}' "$1$2") || exit 1
  cmp "$got" "$3" || exit 1
  [ "$type" = "$4" ] || { echo "$2 is sent as $type, not as $4" && exit 1; }
  echo "$2 is right"
}
check "$1" / index.html "text/html; charset=utf-8"
check "$1" /install.sh install.sh "text/plain; charset=utf-8"
check "$1" /install.ps1 install.ps1 "text/plain; charset=utf-8"
