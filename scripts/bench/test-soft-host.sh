#!/usr/bin/env bash
# Tests for soft-host.sh and host-profile.sh with no device, no emulator and no build: soft-host.sh
# refuses a protected or odd console port before it measures anything, and host-profile.sh's JSON
# carries every field of the host record (scripts/bench/summarize.py host) with the same values
# for the fields that don't change from one call to the next.
# cloud-host.sh detects the kind of host and passes its options on (--plan: nothing runs).
#
#   scripts/bench/test-soft-host.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-soft-host.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
if [ "$(uname -s)" != Linux ] || [ "$(uname -m)" != x86_64 ]; then
  echo "skipped: soft-host.sh is measured on x86_64 Linux"
  exit 0
fi
# --emu names a binary so the script gets past its toolchain check; the port check comes before
# the gate, the host profile and every build.
refused() { # port, expected message
  local out rc
  out=$("$here/soft-host.sh" --emu /bin/true --simee /bin/true --skip-build --skip-boot --out "$work" --port "$1" 2>&1)
  rc=$?
  if [ "$rc" = 2 ] && grep -q "$2" <<<"$out"; then echo ok; fi
}
check "--port 5554 (a protected console) is refused, exit 2" "$(refused 5554 protected)"
check "--port 5555 (odd) is refused, exit 2" "$(refused 5555 odd)"
check "--port 5556 (the other protected console) is refused, exit 2" "$(refused 5556 protected)"
check "a refused port leaves no results behind" "$(if [ -z "$(ls "$work")" ]; then echo ok; fi)"

"$here/host-profile.sh" --window 0 --no-gpu-probe >"$work/profile.json" 2>"$work/profile.err"
python3 -I "$here/summarize.py" host >"$work/record.json"
check "host-profile.sh is valid JSON with every field of the host record" "$(
  python3 -I - "$work" <<'PY'
import json, sys
w = sys.argv[1]
p, r = json.load(open(w + '/profile.json')), json.load(open(w + '/record.json'))
missing = [k for k in r if k not in p]
# date and load1 move; the rest of the record is what summarize.py reports on this host.
same = all(p[k] == r[k] for k in r if k not in ('date', 'load1'))
extra = all(k in p for k in ('arch', 'kvm_usable', 'gpu', 'cgroup', 'steal', 'disk', 'container'))
print('ok' if not missing and same and extra else f'missing={missing} same={same} extra={extra}')
PY
)"
# cloud-host.sh: --plan names the host's kind and the commands it would run, and runs nothing.
check "cloud-host.sh: a Claude cloud session is detected" "$(
  grep -q '^kind: claude-cloud$' <<<"$(CLAUDE_CODE_REMOTE=true GITHUB_ACTIONS='' "$here/cloud-host.sh" --plan --out "$work/cloud")" && echo ok
)"
check "cloud-host.sh: a GitHub Actions runner is detected" "$(
  grep -q '^kind: github-actions$' <<<"$(CLAUDE_CODE_REMOTE='' GITHUB_ACTIONS=true "$here/cloud-host.sh" --plan --out "$work/cloud")" && echo ok
)"
check "cloud-host.sh: --kind wins, and options after -- go to soft-host.sh" "$(
  out=$(CLAUDE_CODE_REMOTE=true "$here/cloud-host.sh" --plan --kind hive --rounds 5 --out "$work/cloud" -- --memory 2048)
  grep -q '^kind: hive$' <<<"$out" &&
    grep -q '^soft-host: .*soft-host.sh --out .*/cloud-host-hive-[0-9-]* --rounds 5 --memory 2048$' <<<"$out" &&
    grep -q '^encode: .*encode-linux.sh --out .* --rounds 5$' <<<"$out" && echo ok
)"
check "cloud-host.sh: --skip-encode leaves the encoder out" "$(
  grep -q '^encode: skipped$' <<<"$("$here/cloud-host.sh" --plan --skip-encode --out "$work/cloud")" && echo ok
)"
check "cloud-host.sh: a bad --kind or an unknown option is refused, exit 2" "$(
  "$here/cloud-host.sh" --plan --kind 'Bad Kind' >/dev/null 2>&1
  a=$?
  "$here/cloud-host.sh" --memory 1 >/dev/null 2>&1
  b=$?
  [ "$a" = 2 ] && [ "$b" = 2 ] && echo ok
)"
check "cloud-host.sh --plan writes nothing" "$(if [ ! -e "$work/cloud" ]; then echo ok; fi)"

# This checkout's emu has no QEMU: naming one without another emu stops the run before any build round
# (#4388); with --emu (v0.6.0's, say) the environment is that emu's business.
soft() { # exit code of soft-host.sh with nothing to build
  "$here/soft-host.sh" --skip-build --quick --no-quiet-gate --image "$work/no-image" --out "$work/q" --port 5720 "$@" >"$work/soft.out" 2>&1
  echo $?
}
for v in EMU_X86_BOARD=qemu EMU_QEMU=/x; do
  check "soft-host.sh with $v and no --emu is exit 2 and says what to do" "$(
    export "${v?}"
    export SIMEE_BENCH_CACHE="$work/empty-cache"
    [ "$(soft)" = 2 ] && grep -q 'v0.6.0 was the last emu with QEMU' "$work/soft.out" && [ -z "$(ls "$work/q" 2>/dev/null)" ] && echo ok
  )"
done
check "soft-host.sh takes EMU_X86_BOARD=qemu with an --emu of its own" "$(
  # /bin/true is no emu: it stops later, at the image or the boot.
  export EMU_X86_BOARD=qemu SIMEE_BENCH_CACHE="$work/empty-cache"
  soft --emu /bin/true --simee /bin/true >/dev/null
  ! grep -q 'emu has no QEMU' "$work/soft.out" && echo ok
)"
check "soft-host.sh --qemu is refused, exit 2" "$([ "$(soft --qemu /x)" = 2 ] && echo ok)"
[ "$fails" = 0 ] || exit 1
