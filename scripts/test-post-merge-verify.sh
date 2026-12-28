#!/usr/bin/env bash
# Tests for scripts/post-merge-verify.sh on a fixture repository with a stub cargo and check.sh: each
# result line and exit status, the lock (live, stale, reused pid) and the restart of started commands.
#
#   scripts/test-post-merge-verify.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-post-merge-verify.XXXXXX")
work=$(cd "$work" && pwd -P)
repo=$work/repo
export SIMEE_VERIFY_DIR=$work/state
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE
tool=$repo/scripts/post-merge-verify.sh
holder=
# shellcheck disable=SC2329 # the EXIT trap runs it
cleanup() {
  "$tool" stop app >/dev/null 2>&1
  [[ -z $holder ]] || kill "$holder" 2>/dev/null
  rm -rf "$work"
}
trap cleanup EXIT
fails=0
check() { # description, wanted, got
  if [[ $2 == "$3" ]]; then
    echo "ok: $1"
  else
    echo "FAIL: $1: wanted '$2', got '$3'"
    fails=$((fails + 1))
  fi
}
run() { # sets out and rc
  out=$("$tool" "$@" 2>&1)
  rc=$?
}
commit() {
  git -C "$repo" -c user.name=t -c user.email=t@example.com commit -q --allow-empty -m "$1"
  git -C "$repo" push -q origin HEAD:main
  sha=$(git -C "$repo" rev-parse --short=9 HEAD)
}
app_pid() { head -1 "$SIMEE_VERIFY_DIR/reload/app.pid" 2>/dev/null; }

mkdir -p "$repo/scripts" "$work/bin"
cp "$here/post-merge-verify.sh" "$tool"
cat >"$repo/scripts/check.sh" <<'S'
#!/usr/bin/env bash
echo "check $* all=${SIMEE_CHECK_ALL_TESTS:-}"
[[ ! -f $STUB_FAIL ]]
S
printf '#!/usr/bin/env bash\necho "cargo $*"\n' >"$work/bin/cargo"
chmod +x "$repo/scripts/check.sh" "$work/bin/cargo"
export STUB_FAIL=$work/fail PATH="$work/bin:$PATH"
git init -q --bare "$work/origin.git"
git init -q -b work "$repo"
git -C "$repo" remote add origin "$work/origin.git"
git -C "$repo" add .
commit one

run start app sleep 600
check "start before a build is refused" 1 "$rc"
run
check "a new commit is verified" "VERIFIED $sha 0" "$out $rc"
log=$SIMEE_VERIFY_DIR/logs/$sha.log
check "it builds simee and emu" 1 "$(grep -c '^cargo build --release -p simee -p simee-emu$' "$log")"
check "it runs the quick checks with every test" 1 "$(grep -c '^check --quick all=1$' "$log")"
check "the lock is gone after a run" no "$([[ -L $SIMEE_VERIFY_DIR/lock ]] && echo yes || echo no)"
run
check "the same commit is unchanged" "UNCHANGED $sha 0" "$out $rc"
run --force
check "--force verifies it again" "VERIFIED $sha 0" "$out $rc"

run start app sleep 600
check "start runs the command" 0 "$rc"
first=$(app_pid)
check "and records its process" "sleep 600" "$(ps -o command= -p "$first")"
commit two
run
check "a second commit is verified" "VERIFIED $sha 0" "$out $rc"
second=$(app_pid)
check "the old process stopped" "" "$(ps -o pid= -p "$first")"
check "a new one runs" "sleep 600" "$(ps -o command= -p "${second:-0}")"

commit three
touch "$STUB_FAIL"
run
check "a failed check names the log" "FAILED $sha $SIMEE_VERIFY_DIR/logs/$sha.log 1" "$out $rc"
check "a failure restarts nothing" "$second" "$(app_pid)"
rm "$STUB_FAIL"
run
check "a failed commit is tried again" "VERIFIED $sha 0" "$out $rc"

last=$(app_pid)
run stop app
check "stop ends the process" "0 " "$rc $(ps -o pid= -p "$last")"
check "stop forgets the command" no "$([[ -e $SIMEE_VERIFY_DIR/reload/app.cmd ]] && echo yes || echo no)"

sleep 600 &
holder=$!
printf '%s\n%s\n' "$holder" "some other start time" >"$SIMEE_VERIFY_DIR/reload/app.pid"
run stop app
check "a reused pid is not signaled" "$holder" "$(ps -o pid= -p "$holder" | tr -d ' ')"
ln -s "$holder" "$SIMEE_VERIFY_DIR/lock"
run
check "a lock whose pid is another program is taken over" "UNCHANGED $sha 0" "$out $rc"
kill "$holder"
wait "$holder" 2>/dev/null
ln -s "$holder" "$SIMEE_VERIFY_DIR/lock"
run
check "a dead run's lock is taken over" "UNCHANGED $sha 0" "$out $rc"
# A process whose command line names the script, as a live run's does.
printf 'read -r _\n' >"$work/post-merge-verify.sh"
mkfifo "$work/hold"
bash "$work/post-merge-verify.sh" <>"$work/hold" &
holder=$!
ln -s "$holder" "$SIMEE_VERIFY_DIR/lock"
run
check "a live run's lock is respected" "BUSY $holder 3" "$out $rc"
rm "$SIMEE_VERIFY_DIR/lock"

run nonsense
check "an unknown argument is a usage error" 2 "$rc"
git -C "$repo" remote set-url origin "$work/missing.git"
run
check "a failed fetch says so" 1 "$(grep -c '^FAILED fetch$' <<<"$out")"

[[ $fails -eq 0 ]] || {
  echo "$fails failed"
  exit 1
}
echo "all passed"
