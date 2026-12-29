#!/usr/bin/env bash
# Tests for scripts/ci/linux-host-tests.sh with a stand-in `cargo`:
#
#   bash scripts/ci/test-linux-host-tests.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-linux-host-tests.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
cat >"$work/cargo" <<'STUB'
#!/usr/bin/env bash
printf '%s\n' "$@" >"$STUB/args"
echo "chrome=${SIMEE_REQUIRE_CHROME:-} node=${SIMEE_REQUIRE_NODE:-}" >>"$STUB/args"
cat "$STUB/output"
exit "$(cat "$STUB/exit")"
STUB
chmod +x "$work/cargo"
want() { # description, cargo's exit code, its output, exit code wanted[, text wanted]
  local out rc=0
  echo "$2" >"$work/exit"
  printf '%b' "$3" >"$work/output"
  out=$(PATH="$work:$PATH" STUB=$work bash "$here/linux-host-tests.sh" 2>&1) || rc=$?
  if [[ $rc == "$4" && $out == *"${5:-}"* ]]; then echo "ok   $1"; else
    echo "FAIL $1 (exit $rc): $out"
    fails=$((fails + 1))
  fi
}
want "every test ran" 0 '        PASS [ 0.1s] simee-api db::tests::a\n    test result: ok\n' 0
want "a failed test is red" 100 '        FAIL [ 0.1s] simee-api db::tests::a\n' 100
want "a test that skipped itself is red" 0 '    SKIP: no javac on this host\n' 1 "SKIP: no javac"
want "the other spelling too" 0 '    skipped: /dev/kvm: not found\n' 1 "::error::"
want "a name with the word in it isn't a skip" 0 '        PASS [ 0.1s] simee-api db::tests::skipped_rows\n' 0
want "a kernel that doesn't count is no skip" 0 "    skipped: this kernel doesn't count what KVM emulates\n" 0
if grep -qx 'chrome=1 node=1' "$work/args" && grep -qxF -- "$(bash "$here/linux-host-tests.sh" --filter)" "$work/args"; then echo "ok   Chromium and Node are required, and the filter is passed"; else
  echo "FAIL cargo got: $(cat "$work/args")"
  fails=$((fails + 1))
fi
# A package that isn't built has its tests left out without a word.
selected=" $(bash "$here/linux-host-tests.sh" --select) "
wanted=$({
  bash "$here/linux-host-tests.sh" --filter
  cat "$here/../check-volumes.sh"
} | grep -oE 'package\(=[a-z0-9-]+|binary_id\(=[a-z0-9-]+' | sed 's/.*=//' | sort -u)
[[ $(wc -l <<<"$wanted") -ge 10 ]] || {
  echo "FAIL found too few packages in the filters: $wanted"
  fails=$((fails + 1))
}
for package in $wanted; do
  if [[ $selected == *" -p $package "* ]]; then echo "ok   $package is built"; else
    echo "FAIL $package has tests in the filters and isn't in --select"
    fails=$((fails + 1))
  fi
done
[[ $fails == 0 ]] || {
  echo "$fails failed"
  exit 1
}
