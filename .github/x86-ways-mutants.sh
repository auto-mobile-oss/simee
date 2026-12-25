#!/usr/bin/env bash
# Which tests notice which mistake.
set -uo pipefail
export SIMEE_X86_INVALIDATE_SEEDS=16
build() {
  git checkout -q -- crates/emu-x86run/src
  python3 .github/x86-mutants.py . "$@" || exit 1
  cargo test --locked -q -p simee-emu-x86run --test tables --test run --no-run && cargo test --locked -q -p simee-emu-x86soft --test invalidate --no-run || exit 1
}
try() {
  for t in run:tables run:run soft:invalidate; do
    out=$(timeout 240 cargo test --locked -p "simee-emu-x86${t%:*}" --test "${t#*:}" 2>&1)
    code=$?
    printf 'MISTAKE %s\t%s\t%s\t%s\n' "$1" "${t#*:}" "$([ $code = 0 ] && echo passes || echo "NOTICED ($code)")" \
      "$(grep -aE '^test .*FAILED|panicked|SIG' <<<"$out" | tr '\n' ' ' | cut -c1-260)"
  done
}
build
for n in 0 1 2 3 4 5 6 7 8 9 20 21 22 23 24 25 26; do SIMEE_X86_MUTANT=$n try "$n"; done
for name in mode tag sets; do build "$name" && try "$name"; done
git checkout -q -- crates/emu-x86run/src
