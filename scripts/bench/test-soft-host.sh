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

# Without --qemu, --build-qemu or EMU_X86_BOARD=qemu the boots run on simee's own CPU and nothing asks for a QEMU.
# Where they are to run in one, it is checked before any build round (#4388): a checker that fails stops
# soft-host.sh and cloud-host.sh with exit 2 and nothing written; no QEMU at all does too; --skip-boot and
# a given --qemu don't need it.
printf '#!/bin/sh\necho "qemu-deps: missing: ninja" >&2\nexit 1\n' >"$work/deps-fail"
printf '#!/bin/sh\nexit 0\n' >"$work/deps-ok"
chmod +x "$work/deps-fail" "$work/deps-ok"
soft() { # exit code of soft-host.sh with the given checker and options; the build and boot are --skip-build'ed
  local deps=$1
  shift
  env -u EMU_QEMU EMU_X86_BOARD="${board:-}" SIMEE_BENCH_CACHE="$work/empty-cache" SIMEE_QEMU_DEPS="$deps" "$here/soft-host.sh" --emu /bin/true --simee /bin/true \
    --skip-build --out "$work/q" --port 5720 "$@" >"$work/soft.out" 2>&1
  echo $?
}
check "soft-host.sh --build-qemu: missing build dependencies stop it, exit 2" "$(
  [ "$(soft "$work/deps-fail" --build-qemu)" = 2 ] && grep -q 'qemu-deps: missing: ninja' "$work/soft.out" && echo ok
)"
check "...before anything is measured or written" "$(if [ ! -e "$work/q" ] || [ -z "$(ls "$work/q")" ]; then echo ok; fi)"
check "soft-host.sh with EMU_X86_BOARD=qemu, no QEMU and no --build-qemu is exit 2 and says how to get one" "$(
  board=qemu
  [ "$(soft "$work/deps-ok")" = 2 ] && grep -q 'give --qemu or EMU_QEMU, or --build-qemu' "$work/soft.out" && echo ok
)"
check "cloud-host.sh: missing build dependencies are exit 2 before any run directory exists" "$(
  env -u EMU_QEMU SIMEE_BENCH_CACHE="$work/empty-cache" SIMEE_QEMU_DEPS="$work/deps-fail" "$here/cloud-host.sh" --out "$work/cloud2" -- --build-qemu >"$work/cloud.out" 2>&1
  rc=$?
  [ "$rc" = 2 ] && grep -q 'QEMU cannot be built here' "$work/cloud.out" && [ ! -e "$work/cloud2" ] && echo ok
)"
check "cloud-host.sh asks for QEMU's dependencies with --build-qemu alone, and not with --skip-boot, a given --qemu or EMU_QEMU, or a cached QEMU" "$(
  e() { env -u EMU_QEMU SIMEE_BENCH_CACHE="$work/empty-cache" "$@" "$here/cloud-host.sh" --plan --out "$work/cloud3" -- --build-qemu; }
  plain=$(env -u EMU_QEMU SIMEE_BENCH_CACHE="$work/empty-cache" "$here/cloud-host.sh" --plan --out "$work/cloud3")
  mkdir -p "$work/warm/qemu/bin"
  : >"$work/warm/qemu/bin/qemu-system-x86_64"
  chmod +x "$work/warm/qemu/bin/qemu-system-x86_64"
  grep -q '^qemu-deps: not needed$' <<<"$plain" &&
    grep -q '^qemu-deps: checked first$' <<<"$(e env)" &&
    grep -q '^qemu-deps: not needed$' <<<"$(e env EMU_QEMU=/x)" &&
    grep -q '^qemu-deps: not needed$' <<<"$(env -u EMU_QEMU SIMEE_BENCH_CACHE="$work/warm" "$here/cloud-host.sh" --plan --out "$work/cloud3" -- --build-qemu)" &&
    grep -q '^qemu-deps: not needed$' <<<"$(env -u EMU_QEMU "$here/cloud-host.sh" --plan --skip-boot --out "$work/cloud3" -- --build-qemu)" &&
    grep -q '^qemu-deps: not needed$' <<<"$(env -u EMU_QEMU "$here/cloud-host.sh" --plan --out "$work/cloud3" -- --build-qemu --qemu /x)" && echo ok
)"
# A QEMU that is given but missing or too old is found before the build rounds, not after.
printf '#!/bin/sh\necho "QEMU emulator version 8.2.2"\n' >"$work/qemu-old"
chmod +x "$work/qemu-old"
check "soft-host.sh: a stale EMU_QEMU (missing) is exit 2 before any build" "$(
  [ "$(soft "$work/deps-ok" --qemu "$work/gone")" = 2 ] && grep -q 'not QEMU 11.1 or newer' "$work/soft.out" && echo ok
)"
check "soft-host.sh: an EMU_QEMU older than 11.1 is exit 2 before any build" "$(
  [ "$(soft "$work/deps-ok" --qemu "$work/qemu-old")" = 2 ] && grep -q 'not QEMU 11.1 or newer' "$work/soft.out" && echo ok
)"
check "soft-host.sh with no QEMU named gets past the QEMU check: simee's own CPU runs the guest" "$(
  # /bin/true is no emu: it stops later, at the image or the boot.
  soft "$work/deps-fail" --quick --no-quiet-gate --image "$work/no-image" >/dev/null
  ! grep -qE 'qemu-deps: missing|no QEMU 11.1' "$work/soft.out" && echo ok
)"
check "soft-host.sh --skip-boot gets past the QEMU check (the deps checker is never run)" "$(
  rc=$(soft "$work/deps-fail" --skip-boot --build-qemu --quick --no-quiet-gate)
  [ "$rc" != 2 ] && ! grep -q 'qemu-deps: missing' "$work/soft.out" && echo ok
)"
[ "$fails" = 0 ] || exit 1
