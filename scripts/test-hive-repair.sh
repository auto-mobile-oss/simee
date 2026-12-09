#!/usr/bin/env bash
# Tests for scripts/hive-repair.sh: what a Hive Snapshot restore drops (rustup's proxies, dangling
# ones too, the mold linker config, /usr/local/bin links and toolchain wrappers, the ~/.bashrc
# checkout path) is found, repaired once, and
# left alone on a second run. Runs against a fake home: no rustup, mold or root needed.
#
#   scripts/test-hive-repair.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/.." && pwd)
tool=$here/hive-repair.sh
work=$(mktemp -d "${TMPDIR:-/tmp}/test-hive-repair.XXXXXX")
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

export HOME=$work/home CARGO_HOME=$work/home/.cargo RUSTUP_HOME=$work/home/.rustup SIMEE_REPAIR_BIN=$work/usrbin SIMEE_REPAIR_BASHRC=$work/home/.bashrc
mkdir -p "$CARGO_HOME/bin" "$SIMEE_REPAIR_BIN" "$work/stub" "$HOME/.venvs/simee-lint/bin"
# A restored home as measured: rustup and the cargo-installed tools, no proxies, no config.toml.
# shellcheck disable=SC2016 # the stub expands $0 when it runs
printf '#!/bin/sh\necho "rustup as $(basename "$0")"\n' >"$CARGO_HOME/bin/rustup"
printf '#!/bin/sh\n' >"$CARGO_HOME/bin/cargo-nextest"
printf '#!/bin/sh\n' >"$HOME/.venvs/simee-lint/bin/yamllint"
chmod +x "$CARGO_HOME/bin/rustup" "$CARGO_HOME/bin/cargo-nextest" "$HOME/.venvs/simee-lint/bin/yamllint"
printf '#!/bin/sh\n' >"$work/stub/mold"
chmod +x "$work/stub/mold"
export PATH="$work/stub:$PATH"
cat >"$SIMEE_REPAIR_BASHRC" <<'RC'
# >>> simee env >>>
[ -x /workspaces/session-old-Goal-agent/scripts/low-disk.sh ] && eval "$(/workspaces/session-old-Goal-agent/scripts/low-disk.sh env)"
# <<< simee env <<<
RC

"$tool" --check >"$work/check1" 2>&1
check "--check finds a broken restore" "$(is test $? -eq 1)"
check "--check changes nothing" "$(is test ! -e "$CARGO_HOME/bin/cargo")"
check "--check names the missing cargo proxy" "$(is grep -q 'rustup proxy .*/cargo$' "$work/check1")"

"$tool" >"$work/run1" 2>&1
check "a repair exits 0" "$(is test $? -eq 0)"
check "cargo is a link to rustup that runs as cargo" "$(is test "$("$CARGO_HOME/bin/cargo")" = "rustup as cargo")"
check "rustc is repaired too" "$(is test -L "$CARGO_HOME/bin/rustc")"
check "the mold linker is back in config.toml" "$(is grep -q 'simee-mold-cc' "$CARGO_HOME/config.toml")"
check "the mold wrapper is executable" "$(is test -x "$CARGO_HOME/bin/simee-mold-cc")"
check "yamllint is linked into the bin dir" "$(is test -L "$SIMEE_REPAIR_BIN/yamllint")"
check "cargo-nextest is linked into the bin dir" "$(is test -L "$SIMEE_REPAIR_BIN/cargo-nextest")"
check "the cargo wrapper is back in the bin dir" "$(is test -x "$SIMEE_REPAIR_BIN/cargo")"
check "the cargo wrapper runs the proxy with this toolchain's homes" \
  "$(is test "$(env -u RUSTUP_HOME -u CARGO_HOME "$SIMEE_REPAIR_BIN/cargo")" = "rustup as cargo")"
check "the cargo wrapper carries RUSTUP_HOME" "$(is grep -q "RUSTUP_HOME:-$RUSTUP_HOME}" "$SIMEE_REPAIR_BIN/cargo")"
check "the cargo wrapper matches what setup writes" \
  "$(is test "$(cat "$SIMEE_REPAIR_BIN/cargo")" = "$(. "$here/rust-wrappers.sh" && simee_rust_wrapper "$RUSTUP_HOME" "$CARGO_HOME" cargo)")"
check "every wrapped tool has a wrapper" "$(is test -x "$SIMEE_REPAIR_BIN/rustdoc" -a -x "$SIMEE_REPAIR_BIN/rustup")"
check "the bashrc names this checkout" "$(is grep -q "$repo/scripts/low-disk.sh" "$SIMEE_REPAIR_BASHRC")"
check "the old checkout is gone from the bashrc" "$(is test "$(grep -c session-old "$SIMEE_REPAIR_BASHRC")" = 0)"

"$tool" >"$work/run2" 2>&1
check "a second run repairs nothing" "$(is grep -q '0 repaired, 0 left' "$work/run2")"
"$tool" --check >/dev/null 2>&1
check "--check passes after the repair" "$(is test $? -eq 0)"
check "the mold line is not duplicated" "$(is test "$(grep -c 'simee-mold-cc' "$CARGO_HOME/config.toml")" = 1)"

# A missing cargo wrapper alone: found, repaired, then nothing to do.
rm "$SIMEE_REPAIR_BIN/cargo"
"$tool" --check >"$work/check2" 2>&1
check "--check names the missing cargo wrapper" "$(is grep -q "broken: $SIMEE_REPAIR_BIN/cargo wrapper" "$work/check2")"
"$tool" >"$work/run3" 2>&1
check "the missing cargo wrapper is repaired" "$(is grep -q '1 repaired, 0 left' "$work/run3")"
check "the repaired wrapper runs cargo" "$(is test "$("$SIMEE_REPAIR_BIN/cargo")" = "rustup as cargo")"
"$tool" >"$work/run4" 2>&1
check "a run after the wrapper repair repairs nothing" "$(is grep -q '0 repaired, 0 left' "$work/run4")"

# A dangling cargo proxy (a link whose target is gone): found, replaced, then nothing to do.
rm "$CARGO_HOME/bin/cargo"
ln -s "$work/gone/rustup" "$CARGO_HOME/bin/cargo"
"$tool" --check >"$work/check3" 2>&1
check "--check names the dangling cargo proxy" "$(is grep -q 'broken: rustup proxy .*/cargo$' "$work/check3")"
"$tool" >"$work/run5" 2>&1
check "the dangling proxy is repaired, not reported" "$(is grep -q '1 repaired, 0 left' "$work/run5")"
check "the repaired proxy runs as cargo" "$(is test "$("$CARGO_HOME/bin/cargo")" = "rustup as cargo")"
"$tool" >"$work/run6" 2>&1
check "a run after the proxy repair repairs nothing" "$(is grep -q '0 repaired, 0 left' "$work/run6")"

rm "$CARGO_HOME/bin/rustup"
"$tool" >/dev/null 2>&1
check "no rustup is reported as unrepairable" "$(is test $? -eq 1)"

"$tool" --bogus >/dev/null 2>&1
check "an unknown flag is a usage error" "$(is test $? -eq 2)"

[ "$fails" = 0 ] && echo "test-hive-repair: all passed"
exit "$fails"
