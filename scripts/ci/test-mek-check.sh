#!/usr/bin/env bash
# needs: jq
# Tests for scripts/ci/mek-check.sh against saved `check-runs` answers:
#
#   bash scripts/ci/test-mek-check.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-mek-check.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, expected exit, expected text, check runs (JSON array)[, function]
  printf '{"check_runs":%s}' "$4" >"$work/c.json"
  out=$(MEK_APP_ID=6201009 bash "$here/mek-check.sh" "${5:-lockRules}" "$work/c.json" 2>&1)
  rc=$?
  if [ "$rc" = "$2" ] && [[ $out == *"$3"* ]]; then echo "ok   $1"; else
    echo "FAIL $1 (exit $rc): $out"
    fails=$((fails + 1))
  fi
}
run() { # name, app id, status, conclusion, started
  printf '{"name":"%s","app":{"id":%s},"status":"%s","conclusion":%s,"started_at":"%s","html_url":"https://example.test/%s"}' "$1" "$2" "$3" "$4" "$5" "$2"
}
mek=6201009
args='mek / lockRules [{\"second\":[\"desktop/Cargo.lock\"]}]'
check "a passed check with its arguments in the name passes" 0 "success" "[$(run "$args" $mek completed '"success"' 2026-12-18T21:00:00Z)]"
check "a bare name passes too" 0 "neutral" "[$(run "mek / lockRules" $mek completed '"neutral"' 2026-12-18T21:00:00Z)]"
check "a failed check fails" 1 "::error::mek / lockRules: failure" "[$(run "$args" $mek completed '"failure"' 2026-12-18T21:00:00Z)]"
check "a timed-out check fails" 1 "timed_out" "[$(run "$args" $mek completed '"timed_out"' 2026-12-18T21:00:00Z)]"
check "the newest of two counts" 0 "success" "[$(run "$args" $mek completed '"failure"' 2026-12-18T20:00:00Z),$(run "$args" $mek completed '"success"' 2026-12-18T21:00:00Z)]"
check "a check still running is no answer yet" 3 "" "[$(run "$args" $mek in_progress null 2026-12-18T21:00:00Z)]"
check "no check is no answer" 3 "" "[]"
check "another App's check of the same name doesn't count" 3 "" "[$(run "$args" 15368 completed '"success"' 2026-12-18T21:00:00Z)]"
check "another function's check doesn't count" 3 "" "[$(run "mek / lockRulesX" $mek completed '"success"' 2026-12-18T21:00:00Z),$(run "mek / repoRules" $mek completed '"success"' 2026-12-18T21:00:00Z)]"
check "mek's verdict isn't the job's check" 3 "" "[$(run "mek" $mek completed '"success"' 2026-12-18T21:00:00Z)]"
check "the verdict passes on mek's check named mek" 0 "mek: success" "[$(run "mek" $mek completed '"success"' 2026-12-18T21:00:00Z)]" mek
check "a failed verdict fails" 1 "::error::mek: failure" "[$(run "mek" $mek completed '"failure"' 2026-12-18T21:00:00Z)]" mek
check "a job's check isn't the verdict" 3 "" "[$(run "mek / lint" $mek completed '"success"' 2026-12-18T21:00:00Z)]" mek
# A job mek reports on its own (`report: "ondevice-android"`, tinkworks/mek#455): the check `mek / ondevice-android`.
own="mek / ondevice-android"
check "a job's own check: success passes" 0 "mek / ondevice-android: success" "[$(run "$own" $mek completed '"success"' 2026-12-20T12:00:00Z)]" ondevice-android
check "a job's own check: neutral (its when skipped it) passes" 0 "neutral" "[$(run "$own" $mek completed '"neutral"' 2026-12-20T12:00:00Z)]" ondevice-android
check "a job's own check: failure fails" 1 "::error::mek / ondevice-android: failure" "[$(run "$own" $mek completed '"failure"' 2026-12-20T12:00:00Z)]" ondevice-android
check "a job's own check: in progress is no answer yet" 3 "" "[$(run "$own" $mek in_progress null 2026-12-20T12:00:00Z)]" ondevice-android
check "a job's own check: a newer run's success wins over an older failure" 0 "success" "[$(run "$own" $mek completed '"failure"' 2026-12-20T12:00:00Z),$(run "$own" $mek completed '"success"' 2026-12-20T12:10:00Z)]" ondevice-android
check "a job's own check: another App's doesn't count" 3 "" "[$(run "$own" 15368 completed '"success"' 2026-12-20T12:00:00Z)]" ondevice-android
# The live read, with a `gh` that answers from a file: MEK_WAIT=0 reads once and gives up at once (it polls every
# 5 seconds, so a wait that ignored the 0 would take at least that), and a passed check on the first read is taken.
mkdir "$work/bin"
cat >"$work/bin/gh" <<'STUB'
#!/usr/bin/env bash
cat "$GH_STUB_ANSWER"
STUB
chmod +x "$work/bin/gh"
live() { # description, expected exit, expected text, check runs (JSON array)
  printf '{"check_runs":%s}' "$4" >"$work/live.json"
  local t0=$SECONDS
  out=$(PATH="$work/bin:$PATH" GH_STUB_ANSWER="$work/live.json" MEK_WAIT=0 MEK_APP_ID=6201009 GITHUB_REPOSITORY=o/r HEAD_SHA=abc bash "$here/mek-check.sh" lockRules 2>&1)
  rc=$?
  if [ "$rc" = "$2" ] && [[ $out == *"$3"* ]] && ((SECONDS - t0 < 4)); then echo "ok   $1"; else
    echo "FAIL $1 (exit $rc, $((SECONDS - t0)) s): $out"
    fails=$((fails + 1))
  fi
}
live "MEK_WAIT=0: no check is no answer, at once" 3 "posted no finished check" "[$(run "mek" $mek completed '"success"' 2026-12-18T21:00:00Z)]"
live "MEK_WAIT=0: a check still running is no answer, at once" 3 "posted no finished check" "[$(run "$args" $mek in_progress null 2026-12-18T21:00:00Z)]"
live "MEK_WAIT=0: a passed check on the first read passes" 0 "success" "[$(run "$args" $mek completed '"success"' 2026-12-18T21:00:00Z)]"
live "MEK_WAIT=0: a failed check on the first read fails" 1 "::error::mek / lockRules: failure" "[$(run "$args" $mek completed '"failure"' 2026-12-18T21:00:00Z)]"
# The wait: a finished verdict with no check of the job's name ends it at once (mek posts the check before the verdict, so
# none is coming), and a check in progress is waited for until it finishes.
patient() { # description, expected exit, expected text, check runs (JSON array), MEK_WAIT, max seconds
  printf '{"check_runs":%s}' "$4" >"$work/live.json"
  local t0=$SECONDS
  out=$(PATH="$work/bin:$PATH" GH_STUB_ANSWER="$work/live.json" MEK_WAIT=$5 MEK_APP_ID=6201009 GITHUB_REPOSITORY=o/r HEAD_SHA=abc bash "$here/mek-check.sh" ondevice-android 2>&1)
  rc=$?
  if [ "$rc" = "$2" ] && [[ $out == *"$3"* ]] && ((SECONDS - t0 < $6)); then echo "ok   $1"; else
    echo "FAIL $1 (exit $rc, $((SECONDS - t0)) s): $out"
    fails=$((fails + 1))
  fi
}
patient "a finished verdict with no check of the job's name doesn't wait" 3 "its verdict is in and has none" "[$(run "mek" $mek completed '"success"' 2026-12-20T12:00:00Z)]" 60 4
patient "no verdict and no check waits out MEK_WAIT" 3 "posted no finished check" "[]" 6 12
# In progress, then green: the stub answers in progress once, then success.
cat >"$work/bin/gh" <<'STUB'
#!/usr/bin/env bash
if [ -e "$GH_STUB_ANSWER.seen" ]; then cat "$GH_STUB_ANSWER.2"; else touch "$GH_STUB_ANSWER.seen"; cat "$GH_STUB_ANSWER"; fi
STUB
printf '{"check_runs":[%s]}' "$(run "$own" $mek completed '"success"' 2026-12-20T12:10:00Z)" >"$work/live.json.2"
rm -f "$work/live.json.seen"
patient "in progress, then green: waits and passes" 0 "mek / ondevice-android: success" "[$(run "$own" $mek in_progress null 2026-12-20T12:00:00Z)]" 30 20
# mek's ondevice-android builds and tests what scripts/ondevice-build.sh --test does (a stub bazel prints its targets).
root=$here/../..
mkdir -p "$work/bin"
printf '#!/usr/bin/env bash\ncase " $* " in *" test "*) printf "%%s\\n" "$@" | grep "^//" >"%s/targets" ;; esac\n' "$work" >"$work/bin/bazel"
chmod +x "$work/bin/bazel"
PATH="$work/bin:$PATH" bash "$root/scripts/ondevice-build.sh" --test --out "$work/out" android >/dev/null 2>&1
theirs=$(sort "$work/targets" 2>/dev/null)
ours=$(sed -n '/^  bazel({/,/^  }),/s/^ *"\(\/\/[^"]*\)",$/\1/p' "$root/mek/pull-request.js" | sort)
if [[ -n $ours && $ours == "$theirs" ]]; then echo "ok   mek's ondevice-android has ondevice-build.sh's targets"; else
  echo "FAIL mek/pull-request.js's bazel targets differ from ondevice-build.sh's:"
  diff <(echo "$theirs") <(echo "$ours")
  fails=$((fails + 1))
fi
# mek's Mac job tests the crates of .config/macos-tests.txt but simee-whep-tests (its browser tests are a step of lint-test).
ours=$(sed -n '/^const MAC_CRATES = \[/,/^\];/s/^ *"\(simee[^"]*\)",$/\1/p' "$root/mek/pull-request.js" | sort)
theirs=$(sed 's/#.*//; s/[[:space:]]//g' "$root/.config/macos-tests.txt" | grep -v '^$' | grep -vx simee-whep-tests | sort)
if [[ -n $ours && $ours == "$theirs" ]]; then echo "ok   mek's Mac job has macos-tests.txt's crates"; else
  echo "FAIL mek/pull-request.js's MAC_CRATES differ from .config/macos-tests.txt (but simee-whep-tests):"
  diff <(echo "$theirs") <(echo "$ours")
  fails=$((fails + 1))
fi
[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}

# mek's lock-rules reads the lock files ci-ok does when mek gives no answer: every workspace's.
ours=$(sed -n 's/^ *second: \[\(.*\)\],$/\1/p' "$root/mek/pull-request.js" | tr -d '", ' | sed 's/lock/lock /g' | xargs)
theirs=$(sed -n 's/^ *for lock in Cargo.lock \(.*\); do$/\1/p' "$root/.github/workflows/ci.yml")
if [[ -n $ours && $ours == "$theirs" ]]; then echo "ok   mek reads every lock file ci-ok does"; else
  echo "FAIL mek/pull-request.js's second lock files [$ours] differ from ci.yml's [$theirs]"
  fails=$((fails + 1))
fi
