#!/usr/bin/env bash
# Tests scripts/ci/push-mac-scope.sh in a scratch repository with a stub ci-scope.py: a push
# runs the Mac job only for a change that sets a scope `lint-test` reads, and every input the
# script can't read runs it.
set -euo pipefail
script="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/push-mac-scope.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cd "$work"
git init -q .
git config user.email t@example.com
git config user.name t
echo a >a && git add a && git commit -qm one
before="$(git rev-parse HEAD)"
echo b >b && git add b && git commit -qm two

fail=0
check() { # name expected event payload-json stub-scopes [stub-exit]
  local name=$1 want=$2 event=$3 payload=$4 scopes=$5 rc=${6:-0}
  printf '%s\n' "$payload" >payload.json
  printf '#!/usr/bin/env python3\nimport sys\nprint("""%s""")\nsys.exit(%s)\n' "$scopes" "$rc" >stub.py
  got="$(GITHUB_EVENT_NAME=$event GITHUB_EVENT_PATH=$PWD/payload.json GITHUB_OUTPUT=$PWD/out SCOPE_PY=$PWD/stub.py bash "$script" 2>/dev/null)"
  if [[ $got == "push_mac=$want" && $(tail -n 1 out) == "push_mac=$want" ]]; then
    echo "ok: $name"
  else
    echo "FAIL: $name: want push_mac=$want, got '$got'"
    fail=1
  fi
  : >out
}
good="{\"before\":\"$before\"}"
check "a push that reaches no Mac scope" false push "$good" $'lint=true\nmac=false\ndesktop_mac=false\nstreaming_mac=false\nondevice=false'
check "a push that sets mac" true push "$good" $'mac=true\ndesktop_mac=false\nstreaming_mac=false\nondevice=false'
check "a push that sets only ondevice" true push "$good" $'mac=false\nondevice=true'
check "a push that sets only desktop_mac" true push "$good" $'mac=false\ndesktop_mac=true'
check "a push that sets only streaming_mac" true push "$good" $'mac=false\nstreaming_mac=true'
check "a scope named like one but not set" false push "$good" $'xmac=true\nmac=false'
check "ci-scope failing runs the Mac job" true push "$good" 'mac=false' 1
check "a new branch (all-zero before) runs the Mac job" true push '{"before":"0000000000000000000000000000000000000000"}' 'mac=false'
check "no before runs the Mac job" true push '{}' 'mac=false'
check "a before that isn't a commit id runs the Mac job" true push '{"before":"main"}' 'mac=false'
check "a pull request prints false" false pull_request "$good" 'mac=true'
check "a schedule prints false" false schedule "$good" 'mac=true'
exit "$fail"
