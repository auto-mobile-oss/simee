#!/usr/bin/env bash
# Tests for scripts/ci/apt-install.sh with a stub apt-get and a mirror list of its own, no root or
# network needed: a mirror that is still downloading at the limit is dropped and the next one
# used, a stale index is updated and retried on the same mirror, a mirror that still fails after
# an update is dropped too, the install itself never downloads, and a download that never finishes
# fails with an error annotation. Also checks that CI's workflows install packages through it.
#
#   bash scripts/ci/test-apt-install.sh
set -uo pipefail
# The script runs on Ubuntu runners, where coreutils' `timeout` is installed; a stock macOS lacks it.
if ! command -v timeout >/dev/null 2>&1; then
  echo "skipped: timeout not installed (coreutils)"
  exit 0
fi
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
script="$here/apt-install.sh"
work=$(mktemp -d "${TMPDIR:-/tmp}/test-apt-install.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then
    echo "ok   $1"
  else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
is() { if "$@"; then echo ok; else echo no; fi; }

# The stub logs each call and downloads as STUB says: `fast` at once, `slow-azure` never while the
# Azure mirror is listed, `stale` only after an `update`, `missing-first` never while the Azure
# mirror is listed first (its index lacks the packages, update or not), `slow` never.
stub="$work/apt-get"
cat >"$stub" <<'EOF'
#!/usr/bin/env bash
echo "$*" >>"$LOG"
case " $* " in
  *" update "*) touch "$WORK/updated" ;;
  *" --no-download "*) echo installed >>"$LOG" ;;
  *" --download-only "*)
    case $STUB in
      fast) ;;
      slow-azure) if grep -q azure "$APT_MIRRORS"; then exec sleep 30; fi ;;
      stale) [ -e "$WORK/updated" ] || exit 100 ;;
      missing-first) case "$(head -n 1 "$APT_MIRRORS")" in http://azure*) exit 100 ;; esac ;;
      slow) exec sleep 30 ;;
    esac
    ;;
esac
EOF
chmod +x "$stub"

run() { # stub mode, then packages; sets out, status, LOG and APT_MIRRORS
  export LOG="$work/$1.log" WORK="$work/$1" APT_MIRRORS="$work/$1.mirrors"
  mkdir -p "$WORK"
  : >"$LOG"
  printf 'http://azure.archive.ubuntu.com/ubuntu/\tpriority:1\nhttps://archive.ubuntu.com/ubuntu/\tpriority:2\nhttps://security.ubuntu.com/ubuntu/\tpriority:3\n' >"$APT_MIRRORS"
  local mode=$1
  shift
  : >"$WORK/mandb-auto-update"
  out=$(STUB=$mode SUDO="" APT_GET="$stub" APT_MANDB_AUTO_UPDATE="$WORK/mandb-auto-update" APT_INSTALL_TIMEOUTS="1 1 1" bash "$script" "$@" 2>&1)
  status=$?
}

run fast nasm ffmpeg
check "a quick download installs" "$(is test "$status" -eq 0)"
check "it downloads once, then installs without downloading" "$(is test "$(grep -c -- --download-only "$LOG")" -eq 1 -a "$(grep -c -- '--no-download nasm ffmpeg' "$LOG")" -eq 1)"
check "it asks for no recommended packages" "$(is grep -q -- '--no-install-recommends' "$LOG")"
check "dpkg skips its fsyncs" "$(is grep -q -- '--force-unsafe-io' "$LOG")"
check "man-db's rebuild trigger is turned off before the install" "$(is test ! -e "$WORK/mandb-auto-update")"
check "it says how long the install took" "$(is grep -q 'apt-install: installed in [0-9]*s' <<<"$out")"
check "the mirror list is left alone" "$(is grep -q azure "$APT_MIRRORS")"
check "it says which mirror it used" "$(is grep -q 'from http://azure.archive.ubuntu.com/ubuntu/ (limit 1s)' <<<"$out")"

run slow-azure nasm
check "a slow first mirror is left for the next" "$(is test "$status" -eq 0)"
check "the slow mirror is removed from the list" "$(is test -z "$(grep azure "$APT_MIRRORS")")"
check "the other mirrors stay, in order" "$(is test "$(awk '{print $1}' "$APT_MIRRORS" | tr '\n' ' ')" = "https://archive.ubuntu.com/ubuntu/ https://security.ubuntu.com/ubuntu/ ")"
check "the fallback is a warning annotation" "$(is grep -q '^::warning::apt-install: http://azure.archive.ubuntu.com/ubuntu/ was still downloading after 1s' <<<"$out")"
check "the second attempt names the next mirror" "$(is grep -q 'attempt 2: downloading nasm from https://archive.ubuntu.com/ubuntu/' <<<"$out")"
check "it installs after the fallback" "$(is grep -qx installed "$LOG")"

run stale nasm
check "a stale index is updated and the download retried" "$(is test "$status" -eq 0 -a -e "$WORK/updated")"
check "a failed download keeps its mirror" "$(is grep -q azure "$APT_MIRRORS")"

run missing-first nasm mold
check "a first failure keeps its mirror, as a stale index may only need the update" "$(is grep -q 'attempt 2: downloading nasm mold from http://azure.archive.ubuntu.com/ubuntu/' <<<"$out")"
check "a mirror that still fails after an update is removed" "$(is test -z "$(grep azure "$APT_MIRRORS")")"
check "the other mirrors stay, in order" "$(is test "$(awk '{print $1}' "$APT_MIRRORS" | tr '\n' ' ')" = "https://archive.ubuntu.com/ubuntu/ https://security.ubuntu.com/ubuntu/ ")"
check "the removal is a warning annotation" "$(is grep -q '^::warning::apt-install: http://azure.archive.ubuntu.com/ubuntu/ still failed after an update' <<<"$out")"
check "the third attempt names the next mirror" "$(is grep -q 'attempt 3: downloading nasm mold from https://archive.ubuntu.com/ubuntu/' <<<"$out")"
check "it installs from the next mirror" "$(is test "$status" -eq 0 -a -n "$(grep -x installed "$LOG")")"

run slow nasm
check "a download that never finishes fails" "$(is test "$status" -eq 1)"
check "it fails with an error annotation naming the limits" "$(is grep -q "^::error::apt-install: nasm didn't download in 3 attempt(s) (limits 1 1 1 s" <<<"$out")"
check "it never installs" "$(is test -z "$(grep -x installed "$LOG")")"
check "the last mirror is never removed" "$(is test "$(grep -c . "$APT_MIRRORS")" -eq 1)"

out=$(bash "$script" 2>&1)
check "no packages is a usage error" "$(is test $? -eq 2)"

# CI installs packages through the script and bounds the step, never with a bare apt-get install.
bare=$(grep -n 'apt-get install' "$root/.github/workflows/ci.yml" | grep -v '^ *#' || true)
check "ci.yml has no bare apt-get install" "$(is test -z "$bare")"
check "the script is executable, as the workflows run it" "$(is test -x "$script")"
check "the linux job installs nasm and mold through the script" "$(is grep -q 'scripts/ci/apt-install.sh nasm mold' "$root/.github/workflows/ci.yml")"
check "the linux jobs fetch the pinned ffmpeg, falling back to the script" "$(is grep -q 'scripts/ci/ffmpeg-fetch.sh' "$root/.github/workflows/ci.yml")"
check "ffmpeg-fetch.sh is executable, or every job falls back to apt" "$(is test -x "$root/scripts/ci/ffmpeg-fetch.sh")"

if [ "$fails" -gt 0 ]; then
  echo "$fails check(s) failed" >&2
  exit 1
fi
echo "all apt-install checks passed"
