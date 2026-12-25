#!/usr/bin/env bash
# Temporary: the timer test and the one before it (guests_old), many times and in turns, and what they notice.
set -uo pipefail
failed=0
cp .github/x86-guests-old.rs crates/emu-x86soft/tests/guests_old.rs
cargo test --locked -p simee-emu-x86soft --test guests --test guests_old --no-run || exit 1
newest() { find target/debug/deps -name "$1" -type f -perm -u+x -printf '%T@ %p\n' | sort -rn | head -1 | cut -d' ' -f2; }
declare -A bin=([new]="$(newest 'guests-*')" [old]="$(newest 'guests_old-*')")
# Says which tests failed, and why.
cat > "$RUNNER_TEMP/one.sh" <<'ONE'
#!/usr/bin/env bash
if [ "$2" = alone ]; then set -- "$1" --exact a_periodic_timer_ends_every_halt; else set -- "$1"; fi
if out="$(RUST_BACKTRACE=0 "$@" 2>&1)"; then echo good; exit 0; fi
echo "BAD $(sed -n 's/^test \(.*\) \.\.\. FAILED.*/\1/p' <<<"$out" | tr '\n' ' '); $(grep -A3 'panicked at' <<<"$out" | tr '\n' ' ' | cut -c1-500)"
ONE
chmod +x "$RUNNER_TEMP/one.sh"
declare -A bad all
rounds() { # how, how many at a time, turns
  for turn in $(seq "$3"); do
    for engine in interpret translate both; do
      for arm in $([ $((turn % 2)) = 0 ] && echo old new || echo new old); do
        seq 100 | SIMEE_X86_ENGINE=$engine xargs -P "$2" -I{} "$RUNNER_TEMP/one.sh" "${bin[$arm]}" "$1" > "$RUNNER_TEMP/said"
        k="$2 at a time, $1, $engine, $arm"
        bad[$k]=$((${bad[$k]:-0} + $(grep -c '^BAD' "$RUNNER_TEMP/said")))
        all[$k]=$((${all[$k]:-0} + $(grep -cE '^(BAD|good)' "$RUNNER_TEMP/said")))
        grep '^BAD' "$RUNNER_TEMP/said" | sed "s/^/$k: /" >> "$RUNNER_TEMP/bad"
      done
    done
  done
}
touch "$RUNNER_TEMP/bad"
rounds all 4 24
rounds alone 16 24
for k in "${!all[@]}"; do echo "TIMER $k: ${bad[$k]} of ${all[$k]} failed"; done | sort
echo "every failure of the new one:"; grep ', new: ' "$RUNNER_TEMP/bad" | head -20
echo "the old one's:"; grep ', old: ' "$RUNNER_TEMP/bad" | sed 's/([0-9]*)//' | sort | uniq -c | sort -rn | head -12
python3 -I .github/x86-timer-break.py "$PWD" interpret,translate,both || failed=1
rm crates/emu-x86soft/tests/guests_old.rs
exit $failed
