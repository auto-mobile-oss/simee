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

[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}
