#!/usr/bin/env bash
# Tests for scripts/ci/audit.sh with a stub `cargo` that plays cargo-deny: a clean lockfile, one with
# an advisory, one with a broken config (reported "not checked", never as an advisory), the worst
# result winning across lockfiles, and --config coming before `check`.
#
#   scripts/ci/test-audit.sh
# needs: jq
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-audit.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then
    echo "ok   $1"
  else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
is() { if "$@"; then echo ok; else echo no; fi; }

# The stub's behavior follows the lockfile's directory: clean/ passes, adv/ prints an advisory
# diagnostic and fails, bad/ prints a config error (no advisory) and fails. It logs each call and
# rejects `--config` after `check`, as cargo-deny does.
mkdir -p "$work/bin" "$work/repo"
cat >"$work/bin/cargo" <<'EOF2'
#!/usr/bin/env bash
echo "cargo $*" >>"$STUB_LOG"
[ "$1" = deny ] || exit 99
manifest=""
seen_check=0
for a in "$@"; do
  case $a in
    check) seen_check=1 ;;
    --config) [ "$seen_check" = 0 ] || { echo "error: unexpected argument '--config'" >&2; exit 2; } ;;
  esac
done
while [ $# -gt 0 ]; do
  [ "$1" = --manifest-path ] && manifest=$2
  shift
done
case $manifest in
  clean*/*) exit 0 ;;
  *adv/*)
    echo '{"type":"diagnostic","fields":{"severity":"error","code":"vulnerability","advisory":{"id":"RUSTSEC-2026-0650"},"graphs":[{"Krate":{"name":"serde_json","version":"1.0.154"}}]}}' >&2
    echo '{"type":"summary","fields":{"advisories":{"errors":1}}}' >&2
    exit 1
    ;;
  *bad/*)
    echo '{"type":"diagnostic","fields":{"severity":"error","message":"failed to parse deny.toml"}}' >&2
    exit 1
    ;;
esac
exit 99
EOF2
chmod +x "$work/bin/cargo"
for d in clean adv bad clean2; do
  mkdir -p "$work/repo/$d"
  : >"$work/repo/$d/Cargo.lock"
done
(cd "$work/repo" && git init -q . && git add -A && git -c user.email=t@t -c user.name=t commit -qm t)
# audit.sh finds its root from its own path, so run a copy placed in the fixture repo.
mkdir -p "$work/repo/scripts/ci"
cp "$here/audit.sh" "$work/repo/scripts/ci/audit.sh"
: >"$work/repo/deny.toml"

run() { # lockfiles...; sets rc and out
  : >"$work/log"
  out=$(STUB_LOG="$work/log" PATH="$work/bin:$PATH" GITHUB_OUTPUT="$work/gh" bash "$work/repo/scripts/ci/audit.sh" "$@" 2>&1)
  rc=$?
}

: >"$work/gh"
run clean/Cargo.lock clean2/Cargo.lock
check "clean lockfiles exit 0" "$(is [ "$rc" = 0 ])"
check "clean is reported" "$(is grep -q 'clean/Cargo.lock: clean' <<<"$out")"
check "result=clean is written" "$(is grep -qx 'result=clean' "$work/gh")"
check "--config comes before check, with --locked and --all-features" "$(is grep -q 'cargo deny --locked --all-features --manifest-path clean/Cargo.toml --config .*/deny.toml --format json check advisories' "$work/log")"

: >"$work/gh"
run adv/Cargo.lock
check "an advisory exits 1" "$(is [ "$rc" = 1 ])"
check "the advisory and its crate are named" "$(is grep -q 'RUSTSEC-2026-0650 serde_json 1.0.154' <<<"$out")"
check "result=advisories lists the ID" "$(is grep -qx 'advisories=RUSTSEC-2026-0650' "$work/gh")"

: >"$work/gh"
run bad/Cargo.lock
check "a broken config exits 2" "$(is [ "$rc" = 2 ])"
check "a broken config says not checked" "$(is grep -q 'bad/Cargo.lock: not checked' <<<"$out")"
check "a broken config is not an advisory" "$(is test -z "$(grep -i 'advisories (' <<<"$out")")"
check "result=not-checked is written" "$(is grep -qx 'result=not-checked' "$work/gh")"

run adv/Cargo.lock clean/Cargo.lock bad/Cargo.lock clean2/Cargo.lock
check "every lockfile is checked after a failure" "$(is [ "$(grep -c 'cargo deny' "$work/log")" = 4 ])"
check "the worst result wins (not checked over advisories)" "$(is [ "$rc" = 2 ])"
check "each lockfile's result is kept" "$(is grep -q 'adv/Cargo.lock: advisories' <<<"$out")"

run clean/Cargo.lock adv/Cargo.lock clean2/Cargo.lock
check "a later clean lockfile doesn't hide an advisory" "$(is [ "$rc" = 1 ])"

run
check "no argument finds the tracked lockfiles" "$(is [ "$(grep -c 'cargo deny' "$work/log")" = 4 ])"

[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}
echo "all ok"
