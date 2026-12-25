#!/usr/bin/env bash
# Temporary: what .github/workflows/x86-links.yml measures for work/x86-links-fall. "before" is where the branch began.
set -uo pipefail
failed=0
base=6ec10045aef96890684ccf47c6176dbd04dbb1ca
here="$PWD"
before="$RUNNER_TEMP/before"
git fetch -q --depth 1 origin "$base" && git worktree add -q "$before" "$base" || exit 1
for dir in "$here" "$before"; do
  cp .github/x86-fall.rs "$dir/crates/emu-x86run/tests/fall.rs"
  cat .github/x86-fall-size.rs >> "$dir/crates/emu-x86gen/src/tests/measure.rs"
done
build() { (cd "$1" && CARGO_TARGET_DIR="$2" cargo test --locked --release -p simee-emu-x86run --test fall -p simee-emu-x86gen --lib --no-run) || failed=1; }
build "$here" "$here/target"
build "$before" "$before/target"
newest() { find "$1" -name "$2" -type f -perm -u+x -printf '%T@ %p\n' | sort -rn | head -1 | cut -d' ' -f2; }
for arm in after before; do
  dir="$here"; [ $arm = before ] && dir="$before"
  echo "=== sizes $arm"
  "$(newest "$dir/target/release/deps" 'simee_emu_x86gen-*')" --ignored --nocapture --test-threads=1 speed_translate 2>&1 | grep -E 'a block|KiB of' | sed "s/^/$arm| /"
  "$(newest "$dir/target/release/deps" 'simee_emu_x86gen-*')" --ignored --nocapture --test-threads=1 sizes_of_blocks 2>&1 | grep -E 'SIZE|panicked|FAILED' | sed "s/^/$arm| /"
done
for round in 1 2 3; do
  for arm in after before; do
    dir="$here"; [ $arm = before ] && dir="$before"
    "$(newest "$dir/target/release/deps" 'fall-*')" --ignored --nocapture --test-threads=1 speed_of_links 2>&1 | sed "s/^/$round $arm| /"
  done
done

# The timer test: by engine and side, alone and with every CPU taken twice.
(cd "$before" && CARGO_TARGET_DIR="$before/target" cargo test --locked -p simee-emu-x86soft --test guests --no-run) || failed=1
cargo test --locked -p simee-emu-x86soft --test guests --no-run || failed=1
# One run of the test alone, or of all in the file at once as `cargo test` has them.
cat > "$RUNNER_TEMP/one.sh" <<'ONE'
#!/usr/bin/env bash
if [ "$2" = alone ]; then out="$("$1" --exact a_periodic_timer_ends_every_halt 2>&1)"; else out="$("$1" 2>&1)"; fi
grep -q 'a_periodic_timer_ends_every_halt ... FAILED' <<<"$out" || { echo good; exit 0; }
grep -A4 "thread 'a_periodic_timer" <<<"$out" | tail -n +2 | tr -s ' \n' ' '; echo
ONE
chmod +x "$RUNNER_TEMP/one.sh"
# How many at a time, how, and how often.
# In turns of 100, so that whatever else the host does is the same for both.
declare -A bad all
for turn in $(seq 24); do
  for engine in interpret translate both; do
    for arm in $([ $((turn % 2)) = 0 ] && echo before after || echo after before); do
      dir="$here"; [ $arm = before ] && dir="$before"
      bin="$(newest "$dir/target/debug/deps" 'guests-*')"
      seq 100 | SIMEE_X86_ENGINE=$engine xargs -P 4 -I{} "$RUNNER_TEMP/one.sh" "$bin" all > "$RUNNER_TEMP/said"
      bad[$engine,$arm]=$((${bad[$engine,$arm]:-0} + $(grep -c assertion "$RUNNER_TEMP/said")))
      all[$engine,$arm]=$((${all[$engine,$arm]:-0} + 100))
    done
  done
done
for k in "${!all[@]}"; do echo "TIMER 4 at a time, all, $k: ${bad[$k]} of ${all[$k]} failed"; done | sort
echo "COUNTED in that test:"
EMU_X86_COUNT=1 SIMEE_X86_ENGINE=translate "$(newest "$here/target/debug/deps" 'guests-*')" --exact a_periodic_timer_ends_every_halt --nocapture 2>&1 | grep -E '^ *[0-9]+ ' | head -40

# `iretq` on both sides: how many programs return, and how many differ from the interpreter, all of them and not just the first.
for arm in before after; do
  dir="$here"; [ $arm = before ] && dir="$before"
  python3 -I - "$dir" <<'PY'
import sys
p = sys.argv[1] + "/crates/emu-x86run/tests/generated.rs"
s = open(p).read()
a = "returns += u64::from(compare(&mut cpu, &mut other, place, &parts, &s, fill, &mut r).is_none());"
assert s.count(a) == 1
s = s.replace(a, """match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| compare(&mut cpu, &mut other, place, &parts, &s, fill, &mut r))) {
            Ok(end) => returns += u64::from(end.is_none()),
            Err(_) => {
                differ += 1;
                if differ <= 3 {
                    println!("IRET differs: cs {cs:#x} ss {ss:#x} star {:#x} gdt {gdt:#x} limit {:#x} at {at:#x} table {table:x?} frame {frame:x?}", s.msr.star, s.gdt.limit);
                }
            }
        }""")
s = s.replace("    let mut returns = 0;\n", "    let (mut returns, mut differ) = (0, 0);\n")
s = s.replace('println!("{returns} returned, {:?}", cpu.seen);', 'println!("IRET {returns} returned, {differ} differ, {:?}", cpu.seen);')
open(p, "w").write(s)
PY
  (cd "$dir" && CARGO_TARGET_DIR="$dir/target" cargo test --locked -p simee-emu-x86run --test generated --no-run) || failed=1
  for _ in 1 2; do
    "$(newest "$dir/target/debug/deps" 'generated-*')" --exact interrupt_returns_do_what_the_interpreter_does --nocapture 2>&1 | grep '^IRET\|IRET ' | cut -c1-900 | sed "s/^/$arm| /"
  done
done
git checkout -q crates

# What has to notice a link from another page that goes past the check.
python3 -I - <<'PY'
p = "crates/emu-x86cache/src/books.rs"
s = open(p).read()
a = "from.key.mode() == to.key.mode() => to.outer,"
assert s.count(a) == 1
open(p, "w").write(s.replace(a, a.replace("to.outer", "to.outer.map(|_| to.start)")))
PY
for t in "-p simee-emu-x86cache --lib links_arrive" "-p simee-emu-x86cache --lib a_block_is_found_at" "-p simee-emu-x86soft --test smp a_jump_to_another_page"; do
  # shellcheck disable=SC2086
  if out="$(cargo test --locked $t 2>&1)"; then echo "BROKEN not noticed by $t"; failed=1; else echo "BROKEN noticed by $t"; fi
  grep -E '^test |left:|right:|panicked' <<<"$out" | head -8
done
git checkout -q crates
exit $failed
