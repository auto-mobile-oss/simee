#!/usr/bin/env bash
# needs: mktemp
# scripts/ci/mac-grant.sh with a stub waaagh: a step runs once whatever the scheduler answers, and its code is kept.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
fails=0
ok() { # <name> <0 when it holds>
  if [[ $2 == 0 ]]; then echo "ok   $1"; else
    echo "FAIL $1"
    sed 's/^/     | /' "$tmp/out"
    fails=$((fails + 1))
  fi
}

# waaagh: STUB is grant, or the code it ends with having run nothing.
cat >"$tmp/waaagh" <<'S'
#!/usr/bin/env bash
printf '%s\n' "$*" >>"$STUB_LOG"
[[ $STUB == grant ]] || exit "$STUB"
while [[ $1 != --launcher ]]; do shift; done
launcher=$2
shift 3
CARGO_BUILD_JOBS=6 exec "$launcher" "$@"
S
chmod +x "$tmp/waaagh"

# The step: says how many cores it was given, counts its runs, ends with CODE.
cat >"$tmp/step" <<'S'
echo "jobs=${CARGO_BUILD_JOBS:-all} left=${MAC_GRANT_STARTED:-}${MAC_GRANT_SCRIPT:-}"
echo run >>"$STUB_LOG.runs"
exit "${CODE:-0}"
S

run() { # <VAR=value>...
  : >"$tmp/log"
  : >"$tmp/log.runs"
  status=0
  env -u SIMEE_CI_WAAAGH_DIR -u CARGO_BUILD_JOBS RUNNER_ENVIRONMENT=self-hosted RUNNER_TEMP="$tmp" WAAAGH_BIN="$tmp/waaagh" STUB_LOG="$tmp/log" \
    STUB=grant "$@" bash "$here/mac-grant.sh" "$tmp/step" >"$tmp/out" 2>&1 || status=$?
  runs=$(wc -l <"$tmp/log.runs" | tr -d ' ')
}
has() { grep -qF -- "$1" "$tmp/${2:-out}" && echo 0 || echo 1; }
is() { "$@" && echo 0 || echo 1; }

run RUNNER_ENVIRONMENT=github-hosted SIMEE_CI_WAAAGH_DIR="$tmp"
ok "hosted: the step runs without asking" "$(is test "$status $runs $(wc -c <"$tmp/log" | tr -d ' ')" = "0 1 0")"
run SIMEE_CI_WAAAGH_DIR="$tmp"
ok "a grant: the step runs once in it" "$(is test "$status $runs $(has jobs=6)" = "0 1 0")"
ok "a grant: the script's own variables don't reach the step" "$(is grep -qx 'jobs=6 left=' "$tmp/out")"
ok "it asks at priority review, for 4 to 8 cores and 600 s" \
  "$(is test "$(has '--priority review' log)$(has '--cores-min 4 --cores-max 8' log)$(has '--wait 600s' log)" = 000)"
for code in 1 69 75; do
  rm -f "$tmp/mac-grant-waited"
  run SIMEE_CI_WAAAGH_DIR="$tmp" CODE=$code
  ok "a step that ends with $code in a grant keeps its code and runs once" "$(is test "$status $runs" = "$code 1")"
done
for code in 69 75 2; do
  run SIMEE_CI_WAAAGH_DIR="$tmp" STUB=$code CODE=3
  ok "waaagh ends with $code: the step runs without a grant, on 4 cores, with its own code" "$(is test "$status $runs $(has jobs=4)" = "3 1 0")"
done
run
ok "no waaagh state directory: the step runs without a grant" "$(is test "$status $runs $(has jobs=4)" = "0 1 0")"
run SIMEE_CI_WAAAGH_DIR="$tmp" WAAAGH_BIN="$tmp/none"
ok "no waaagh: the step runs without a grant" "$(is test "$status $runs $(has jobs=4)" = "0 1 0")"
echo 590 >"$tmp/mac-grant-waited"
run SIMEE_CI_WAAAGH_DIR="$tmp"
ok "a job's later step waits only what is left" "$(has '--wait 10s' log)"
echo 700 >"$tmp/mac-grant-waited"
run SIMEE_CI_WAAAGH_DIR="$tmp"
ok "a job that used its waiting time asks for a second" "$(has '--wait 1s' log)"

# Every step that builds or tests in the two Mac jobs and the lint action goes through the script.
root="$here/../.."
missing=$(
  python3 -I - "$root" <<'P'
import re, sys
root = sys.argv[1]
for path in (".github/workflows/ci.yml", ".github/workflows/post-merge-mac.yml", ".github/actions/macos-lint/action.yml"):
    text = open(f"{root}/{path}").read()
    if path.startswith(".github/workflows"):
        text = re.split(r"\n  (?=[a-z][\w-]*:\n)", text.split("\n  lint-test:\n", 1)[1])[0]
    for step in re.split(r"\n    (?:  )?- ", text)[1:]:
        code = "\n".join(l for l in step.split("\n") if not l.lstrip().startswith("#"))
        if re.search(r"\bcargo (clippy|doc|nextest run)|ondevice-build\.sh --", code) and "mac-grant.sh {0}" not in code:
            print(path, code.split("\n")[0])
P
)
printf '%s\n' "$missing" >"$tmp/out"
ok "every build step on the Mac asks for a grant" "$(is test -z "$missing")"

[[ $fails == 0 ]] || {
  echo "$fails failed"
  exit 1
}
