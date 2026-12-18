#!/usr/bin/env bash
# Tests scripts/ci/push-mac-scope.sh in a scratch repository with a stub ci-scope.py and a stub
# `gh`: a push runs the Mac job only for a change since the last successful CI push run that sets
# a scope `lint-test` reads (so a merge whose run was cancelled is still diffed), and every input
# the script can't read runs it.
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
# The last successful run's head_sha, from $STUB_RUN_SHA ("" = no run, "FAIL" = the API fails).
[[ ${STUB_RUN_SHA:-} == FAIL ]] && exit 1
printf '%s\n' "${STUB_RUN_SHA:-}"
GH
chmod +x bin/gh

fail=0
check() { # name expected event run-sha stub-scopes [stub-exit]
  local name=$1 want=$2 event=$3 sha=$4 scopes=$5 rc=${6:-0}
  # The stub scopes depend on what the diff names: it fails the check if the cancelled run's file is missing.
  printf '#!/usr/bin/env python3\nimport sys\nfiles=sys.stdin.read().split()\nprint("""%s""".replace("@HASB@", "true" if "b" in files else "false"))\nsys.exit(%s)\n' "$scopes" "$rc" >stub.py
  got="$(PATH=$PWD/bin:$PATH STUB_RUN_SHA=$sha GITHUB_REPOSITORY=o/r GITHUB_EVENT_NAME=$event GITHUB_OUTPUT=$PWD/out SCOPE_PY=$PWD/stub.py bash "$script" 2>/dev/null)"
  if [[ $got == "push_mac=$want" && $(tail -n 1 out) == "push_mac=$want" ]]; then
    echo "ok: $name"
  else
    echo "FAIL: $name: want push_mac=$want, got '$got'"
    fail=1
  fi
  : >out
}
none=$'lint=true\nmac=false\ndesktop_mac=false\nstreaming_mac=false\nondevice=false'
check "a push that reaches no Mac scope" false push "$green" "$none"
check "a push that sets mac" true push "$green" $'mac=true\ndesktop_mac=false'
check "a push that sets only ondevice" true push "$green" $'mac=false\nondevice=true'
check "a push that sets only desktop_mac" true push "$green" $'mac=false\ndesktop_mac=true'
check "a push that sets only streaming_mac" true push "$green" $'mac=false\nstreaming_mac=true'
check "a scope named like one but not set" false push "$green" $'xmac=true\nmac=false'
# The stub sets mac only when the diff names `b`, the file of the merge whose run was cancelled:
# diffing from the push's parent (three) would miss it.
check "a cancelled run's merge is diffed from the last green run" true push "$green" $'mac=@HASB@'
check "ci-scope failing runs the Mac job" true push "$green" 'mac=false' 1
check "no successful run runs the Mac job" true push "" 'mac=false'
check "the API failing runs the Mac job" true push FAIL 'mac=false'
check "a run id that isn't a commit id runs the Mac job" true push main 'mac=false'
check "a base that can't be fetched runs the Mac job" true push 1111111111111111111111111111111111111111 'mac=false'
check "a pull request prints false" false pull_request "$green" 'mac=true'
check "a schedule prints false" false schedule "$green" 'mac=true'

# The scopes go to GITHUB_OUTPUT, before `push_mac`: the changes of the range when it is read, every scope when it is not.
scoped() { # name want-line event run-sha stub-scopes
  printf '#!/usr/bin/env python3\nimport sys\nsys.stdin.read()\nprint("""%s""")\n' "$5" >stub.py
  : >out
  PATH=$PWD/bin:$PATH STUB_RUN_SHA=$4 GITHUB_REPOSITORY=o/r GITHUB_EVENT_NAME=$3 GITHUB_OUTPUT=$PWD/out SCOPE_PY=$PWD/stub.py bash "$script" >/dev/null 2>&1
  if grep -qx "$2" out && [[ $(tail -n 1 out) == push_mac=* ]]; then echo "ok: $1"; else
    echo "FAIL: $1: out was: $(tr '\n' ' ' <out)"
    fail=1
  fi
}
scoped "the range's own tests are an output" "tests=simee-core" push "$green" $'mac=true\ntests=simee-core'
scoped "a range it can't read runs every test" "tests=all" push "" 'mac=false'
exit "$fail"
