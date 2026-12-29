#!/usr/bin/env bash
# Builds the site's image from website/dist and checks what Caddy answers: health, the front page, a
# missing page, and the Go client's import path (simee.dev/go). Needs Docker and a built dist/.
set -euo pipefail
cd "$(dirname "$0")/.."

docker build -q -t simee-website-check . >/dev/null
id=$(docker run -d --rm -p 127.0.0.1::8080 simee-website-check)
trap 'docker stop -t 2 "$id" >/dev/null' EXIT
base=http://$(docker port "$id" 8080/tcp | head -1)
# Docker takes connections before Caddy listens and resets them, which only --retry-all-errors retries.
curl -fsS --retry 20 --retry-all-errors --retry-delay 1 -o /dev/null "$base/healthz"

failed=0
# check NAME PATH STATUS TEXT: the status, and TEXT somewhere in the headers or the body.
check() {
  local out
  out=$(curl -sS -i "$base$2")
  if [[ $out == "HTTP/1.1 $3"* && $out == *"$4"* ]]; then echo "ok   $1"; else
    echo "FAIL $1: wanted $3 with '$4', got:" >&2
    head -c 600 <<<"$out" >&2
    failed=1
  fi
}
tag='<meta name="go-import" content="simee.dev/go git https://github.com/auto-mobile-oss/simee clients/go">'
check "the front page" / 200 "<title>"
check "a missing page" /no-such-page 404 "<title>"
check "go get simee.dev/go" "/go?go-get=1" 200 "$tag"
check "go get of a subpackage" "/go/sub/pkg?go-get=1" 200 "$tag"
check "simee.dev/go in a browser" /go 302 "Location: https://github.com/auto-mobile-oss/simee/tree/main/clients/go"
check "a page that only starts with go" /gopher 404 "<title>"
exit "$failed"
