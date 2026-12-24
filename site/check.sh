#!/bin/sh
# Compares what a server sends with site/public:   sh site/check.sh https://tapehand.sh
set -eu
cd "$(dirname "$0")/public"
got=$(mktemp)
trap 'rm -f "$got"' EXIT
# It asks as a browser does: Cloudflare can add things to a page that it leaves out for others.
check() { # SERVER PATH FILE TYPE
  type=$(curl -fsS --max-time 20 -H 'Accept: text/html' -o "$got" -w '%{content_type}' "$1$2") || return 1
  cmp "$got" "$3" || return 1
  [ "$type" = "$4" ] || { echo "$2 is sent as $type, not as $4" && return 1; }
  echo "$2 is right"
}
# Over http, somebody on the way could change a script. A server on this machine has no https.
https_only() {
  to=$(curl -fsS --max-time 20 -o "$got" -w '%{redirect_url}' "http${1#https}/install.sh") || return 1
  [ "$to" = "$1/install.sh" ] || { echo "http${1#https} doesn't send visitors on to https" && return 1; }
  echo "http is sent on to https"
}
all() {
  case $1 in https://*) https_only "$1" || return 1 ;; esac
  # every file but the one Cloudflare reads itself, at the address that links use: /docs/video for docs/video.html
  for file in $(find . -type f ! -name _headers | sed 's|^\./||' | sort); do
    case $file in
      *.html) type="text/html; charset=utf-8" ;;
      *.css) type="text/css; charset=utf-8" ;;
      *.woff2) type="font/woff2" ;;
      *) type="text/plain; charset=utf-8" ;;
    esac
    path=/${file%.html}
    check "$1" "${path%index}" "$file" "$type" || return 1
  done
}
# It tries for two minutes: a server that was just started or a domain that was just added takes a while, and for some seconds after
# publishing, Cloudflare still sends what was there before.
tries=1
until said=$(all "$1" 2>&1); do
  [ "$tries" -lt "${TRIES:-40}" ] || { echo "$said" && exit 1; }
  tries=$((tries + 1))
  sleep 3
done
echo "$said"
