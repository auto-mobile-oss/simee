#!/usr/bin/env bash
# Tests scripts/ci/push-mac-scope.sh in a scratch repository with a stub ci-scope.py and a stub
# `gh`: main's hourly run starts the Mac job only for a change since the last successful one that
# sets a scope `lint-test` reads (so a merge whose run was cancelled is still diffed), never for a
# commit that already failed, and every input the script can't read runs it.
set -euo pipefail
script="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/push-mac-scope.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cd "$work"
git init -q .
git config user.email t@example.com
git config user.name t
echo a >a && git add a && git commit -qm one
green="$(git rev-parse HEAD)"
echo b >b && git add b && git commit -qm "two: its run was cancelled"
echo c >c && git add c && git commit -qm three
mkdir bin
cat >bin/gh <<'GH'
#!/usr/bin/env bash
# The completed runs, newest first, as `conclusion sha` pairs joined by commas from $STUB_RUN_SHA; a
# bare sha is a successful run ("" = no run, "FAIL" = the API fails).
[[ ${STUB_RUN_SHA:-} == FAIL ]] && exit 1
[[ -n ${STUB_RUN_SHA:-} ]] || exit 0
[[ $STUB_RUN_SHA == *" "* ]] || STUB_RUN_SHA="success $STUB_RUN_SHA"
tr ',' '\n' <<<"$STUB_RUN_SHA"
GH
chmod +x bin/gh

fail=0
check() { # name expected event run-sha stub-scopes [stub-exit]
  local name=$1 want=$2 event=$3 sha=$4 scopes=$5 rc=${6:-0}
  # The stub scopes depend on what the diff names: it fails the check if the cancelled run's file is missing.
  printf '#!/usr/bin/env python3\nimport sys\nfiles=sys.stdin.read().split()\nprint("""%s""".replace("@HASB@", "true" if "b" in files else "false"))\nsys.exit(%s)\n' "$scopes" "$rc" >stub.py
  got="$(PATH=$PWD/bin:$PATH STUB_RUN_SHA="$sha" GITHUB_REPOSITORY=o/r GITHUB_EVENT_NAME=$event GITHUB_OUTPUT=$PWD/out SCOPE_PY=$PWD/stub.py bash "$script" 2>/dev/null)"
  if [[ $got == "push_mac=$want" && $(tail -n 1 out) == "push_mac=$want" ]]; then
    echo "ok: $name"
  else
    echo "FAIL: $name: want push_mac=$want, got '$got'"
    fail=1
  fi
  : >out
}
none=$'lint=true\nmac=false\ndesktop_mac=false\nstreaming_mac=false\nondevice=false'
check "an hour that reaches no Mac scope" false schedule "$green" "$none"
check "an hour that sets mac" true schedule "$green" $'mac=true\ndesktop_mac=false'
check "an hour that sets only ondevice" true schedule "$green" $'mac=false\nondevice=true'
check "an hour that sets only desktop_mac" true schedule "$green" $'mac=false\ndesktop_mac=true'
check "an hour that sets only streaming_mac" true schedule "$green" $'mac=false\nstreaming_mac=true'
check "a scope named like one but not set" false schedule "$green" $'xmac=true\nmac=false'
# The stub sets mac only when the diff names `b`, the file of the merge whose run was cancelled:
# diffing from the push's parent (three) would miss it.
check "a cancelled run's merge is diffed from the last green run" true schedule "$green" $'mac=@HASB@'
check "ci-scope failing runs the Mac job" true schedule "$green" 'mac=false' 1
check "no successful run runs the Mac job" true schedule "" 'mac=false'
check "the API failing runs the Mac job" true schedule FAIL 'mac=false'
check "a run id that isn't a commit id runs the Mac job" true schedule main 'mac=false'
check "a base that can't be fetched runs the Mac job" true schedule 1111111111111111111111111111111111111111 'mac=false'
check "a pull request prints false" false pull_request "$green" 'mac=true'
check "a merge that sets mac" true push "$green" 'mac=true'
check "a merge that reaches no Mac scope" false push "$green" "$none"
check "a dispatch prints false" false workflow_dispatch "$green" 'mac=true'
head="$(git rev-parse HEAD)"
two="$(git rev-parse HEAD^)"
check "a commit that already failed isn't run again" false schedule "failure $head,success $green" 'mac=true'
check "...nor after an hour that skipped it" false schedule "success $head,failure $head,success $green" 'mac=true'
check "a failed run's merge is diffed again with the next one" true schedule "failure $two,success $green" $'mac=@HASB@'
check "an hour that skipped a failed commit is no base" true schedule "success $two,failure $two,success $green" $'mac=@HASB@'
check "a cancelled run is no base and is run again" true schedule "cancelled $head,success $green" $'mac=@HASB@'
check "a re-run that turned green is the base" false schedule "success $two,success $green" $'mac=@HASB@'

# The scopes go to GITHUB_OUTPUT, before `push_mac`: the changes of the range when it is read, every scope when it is not.
scoped() { # name want-line event run-sha stub-scopes
  printf '#!/usr/bin/env python3\nimport sys\nsys.stdin.read()\nprint("""%s""")\n' "$5" >stub.py
  : >out
  PATH=$PWD/bin:$PATH STUB_RUN_SHA="$4" GITHUB_REPOSITORY=o/r GITHUB_EVENT_NAME=$3 GITHUB_OUTPUT=$PWD/out SCOPE_PY=$PWD/stub.py bash "$script" >/dev/null 2>&1
  if grep -qx "$2" out && [[ $(tail -n 1 out) == push_mac=* ]]; then echo "ok: $1"; else
    echo "FAIL: $1: out was: $(tr '\n' ' ' <out)"
    fail=1
  fi
}
scoped "the range's own tests are an output" "tests=simee-core" schedule "$green" $'mac=true\ntests=simee-core'
scoped "a range it can't read runs every test" "tests=all" schedule "" 'mac=false'
exit "$fail"
