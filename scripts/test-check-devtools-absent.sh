#!/usr/bin/env bash
# scripts/check-devtools-absent.sh on fixture binaries: one with a host string fails and names it,
# one without passes, and --present reads it the other way.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
head -c 4096 /dev/urandom >"$tmp/clean"
{
  head -c 2048 /dev/urandom
  printf 'xx simee-devtools-host-present-marker xx'
  head -c 2048 /dev/urandom
} >"$tmp/with-marker"
{
  head -c 100 /dev/urandom
  printf 'Make DevTools smaller'
} >"$tmp/with-label"

fail() {
  echo "test-check-devtools-absent: $*" >&2
  exit 1
}

bash "$here/check-devtools-absent.sh" "$tmp/clean" >/dev/null || fail "a binary without the host failed"
for f in with-marker with-label; do
  if out=$(bash "$here/check-devtools-absent.sh" "$tmp/$f" 2>&1); then
    fail "$f: expected a failure"
  fi
  grep -q "contains the DevTools host" <<<"$out" || fail "$f: wrong message: $out"
done
bash "$here/check-devtools-absent.sh" "$tmp/clean" "$tmp/with-marker" >/dev/null 2>&1 && fail "one bad binary among two passed"
bash "$here/check-devtools-absent.sh" --present "$tmp/with-marker" >/dev/null || fail "--present: a binary with the host failed"
bash "$here/check-devtools-absent.sh" --present "$tmp/clean" >/dev/null 2>&1 && fail "--present: a binary without the host passed"
bash "$here/check-devtools-absent.sh" "$tmp/missing" >/dev/null 2>&1 && fail "a missing file passed"

# The scan reads bytes: its grep runs with LC_ALL=C whatever the caller's locale (#4027). A stub
# grep first on PATH records the locale it was run with.
real_grep=$(command -v grep)
mkdir "$tmp/bin"
cat >"$tmp/bin/grep" <<STUB
#!/bin/sh
echo "\$LC_ALL" >>"$tmp/locales"
exec "$real_grep" "\$@"
STUB
chmod +x "$tmp/bin/grep"
LC_ALL=en_US.UTF-8 PATH="$tmp/bin:$PATH" bash "$here/check-devtools-absent.sh" "$tmp/clean" >/dev/null 2>&1 || fail "stub grep run failed"
[[ -s $tmp/locales ]] || fail "the scan never ran grep"
[[ $(sort -u "$tmp/locales") == C ]] || fail "grep ran with LC_ALL other than C: $(sort -u "$tmp/locales" | tr '\n' ' ')"
echo "test-check-devtools-absent: ok"
