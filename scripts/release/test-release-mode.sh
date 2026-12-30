#!/usr/bin/env bash
# Tests for scripts/release/release-mode.sh against a stub gh (#4136):
#
#   bash scripts/release/test-release-mode.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-release-mode.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() {
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
is() { if "$@"; then echo ok; else echo no; fi; }

mkdir -p "$work/bin" "$work/repo"
cat >"$work/bin/gh" <<'STUB'
#!/usr/bin/env bash
echo "$*" >>"$FAKE_LOG"
if [ -n "${FAKE_GH_FAIL:-}" ]; then
  echo "gh: HTTP 502" >&2
  exit 1
fi
cat "$FAKE_REFS"
STUB
chmod +x "$work/bin/gh"
printf '[workspace.package]\nversion = "1.2.3"\n' >"$work/repo/Cargo.toml"

run() { # extra env...: output in $out, exit status in $rc, gh calls in $work/log
  : >"$work/log"
  out=$(cd "$work/repo" && env PATH="$work/bin:$PATH" FAKE_LOG="$work/log" FAKE_REFS="$work/refs.json" \
    EVENT=push REF_TYPE=branch REF_NAME=main HEAD_REF= GITHUB_REPOSITORY=o/r "$@" \
    bash "$here/release-mode.sh" 2>"$work/err")
  rc=$?
}

echo '[]' >"$work/refs.json"
run
check "an absent tag releases" "$(is test "$rc" = 0 && grep -qx 'mode=release' <<<"$out")"
check "…and names the version" "$(is grep -qx 'version=1.2.3' <<<"$out")"
check "…by asking matching-refs" "$(is grep -qF 'repos/o/r/git/matching-refs/tags/v1.2.3' "$work/log")"

echo '[{"ref":"refs/tags/v1.2.3"}]' >"$work/refs.json"
run
check "a present tag skips" "$(is test "$rc" = 0 && grep -qx 'mode=skip' <<<"$out")"

echo '[{"ref":"refs/tags/v1.2.30"}]' >"$work/refs.json"
run
check "only a longer tag with the same prefix releases" "$(is grep -qx 'mode=release' <<<"$out")"

run FAKE_GH_FAIL=1
check "a failed lookup on a tagged version exits nonzero" "$(is test "$rc" != 0)"
check "…and prints no mode" "$(is test -z "$(grep '^mode=' <<<"$out")")"
check "…and says why" "$(is grep -qF 'not releasing' "$work/err")"

echo 'not json' >"$work/refs.json"
run
check "an answer that isn't a list is an error" "$(is test "$rc" != 0)"
check "…with no mode" "$(is test -z "$(grep '^mode=' <<<"$out")")"

run EVENT=push REF_TYPE=tag REF_NAME=v1.2.3 FAKE_GH_FAIL=1
check "a tag push releases without asking GitHub" "$(is test "$rc" = 0 && grep -qx 'mode=release' <<<"$out")"
run REF_TYPE=tag REF_NAME=v9.9.9
check "a tag that isn't the version is an error" "$(is test "$rc" != 0)"
run EVENT=workflow_dispatch FAKE_GH_FAIL=1
check "a manual run is a dry run" "$(is grep -qx 'mode=dry-run' <<<"$out")"
run EVENT=pull_request HEAD_REF=release/1.2.3 FAKE_GH_FAIL=1
check "a release PR is a dry run" "$(is grep -qx 'mode=dry-run' <<<"$out")"

# Which targets each run builds (#5627): a pull request that isn't a release leaves the Macs out.
targets() { sed -n "s/^$1=//p" <<<"$out" | jq -r '[.[].target] | join(" ")'; }
linux_windows='x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu x86_64-pc-windows-msvc'
with_macs() {
  check "$1 builds both Macs" "$(is test "$(targets build)" = "aarch64-apple-darwin x86_64-apple-darwin $linux_windows")"
  check "…installs on one" "$(is test "$(targets install)" = "aarch64-apple-darwin $linux_windows")"
  check "…and says so" "$(is grep -qx 'mac=true' <<<"$out")"
}
with_macs "a release PR"
run EVENT=workflow_dispatch
with_macs "a manual run"
echo '[]' >"$work/refs.json"
run
with_macs "a release"
run EVENT=push REF_TYPE=tag REF_NAME=v1.2.3
with_macs "a pushed tag"

# Any other pull request: by the files it changes.
commit() { git -C "$work/repo" -c user.name=t -c user.email=t@example.com -c commit.gpgsign=false commit -q --allow-empty -m "$1"; }
git -C "$work/repo" init -q
commit base
changes() { # <mode> <name> <path>...
  local want=$1 name=$2 f
  shift 2
  git -C "$work/repo" rm -rqf --cached . 2>/dev/null
  commit empty
  for f in "$@"; do
    mkdir -p "$work/repo/$(dirname "$f")"
    echo x >"$work/repo/$f"
    git -C "$work/repo" add "$f"
  done
  commit change
  run EVENT=pull_request HEAD_REF=work/x FAKE_GH_FAIL=1
  check "$name" "$(is test "$(sed -n 's/^mode=//p' <<<"$out")" = "$want")"
}
changes skip "a pull request that changes no release file runs nothing" Cargo.lock crates/a/src/lib.rs
changes dry-run "one that changes the workflow is a dry run" .github/workflows/release.yml
changes dry-run "one that changes a release script is a dry run" scripts/release/install.sh
changes profile "one that changes the profile's script runs its job alone" crates/a/Cargo.toml scripts/release/pgo.sh
changes profile "…with its test and its reader too" scripts/release/pgo.sh scripts/release/test-pgo.sh scripts/release/profile-dropped.py
changes dry-run "…and with another release script it is a dry run" scripts/release/pgo.sh scripts/release/make-dmg.sh
changes skip "one that changes only a test of these scripts runs nothing" scripts/release/test-pgo.sh
changes profile "the profile's script with nothing else" scripts/release/pgo.sh
check "…has no Mac" "$(is grep -qx 'mac=false' <<<"$out")"
changes dry-run "another pull request that changes the release files is a dry run" scripts/release/x.sh
check "…without the Macs" "$(is grep -qx 'mac=false' <<<"$out")"
check "…that builds the other targets" "$(is test "$(targets build)" = "$linux_windows")"
check "…and installs them" "$(is test "$(targets install)" = "$linux_windows")"

# The workflow's version step (#4136): it must take the decision from the script, as a statement of
# its own so a failed lookup stops the step, and not ask the API itself.
wf="$here/../../.github/workflows/release.yml"
check "release.yml runs release-mode.sh as its own statement" \
  "$(is grep -qE '^ +decision="\$\(scripts/release/release-mode\.sh\)"$' "$wf")"
# shellcheck disable=SC2016 # the quotes are Python's
mac_jobs=$(python3 -c '
import re, sys

jobs = re.split(r"^  (?=[a-z][a-z-]*:$)", open(sys.argv[1]).read().split("\njobs:\n")[1], flags=re.M)
for job in jobs:
    code = re.sub(r"^ *#.*$", "", job, flags=re.M)
    if re.search(r"(runs-on|os): macos", code) and "needs.version.outputs.mac ==" not in code:
        print(job.split(":")[0])
' "$wf") || mac_jobs="python3 failed"
check "release.yml: every job on a Mac runner waits for the script's answer" "$(is test -z "$mac_jobs")"
check "…and no longer asks GitHub for the tag itself" "$(is test -z "$(grep -E 'gh api .*git/ref/tags' "$wf")")"
check "…and has no mode=release fallback after a failed command" "$(is test -z "$(grep -E '^ +else$' -A1 "$wf" | grep -E '^ +mode=release$')")"

[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}
