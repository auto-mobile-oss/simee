#!/usr/bin/env bash
# What .github/workflows/x86-stubs-lab.yml runs. Each lab branch has its own.
set -euo pipefail
bench() {
  rustc -O --edition 2024 -o "$RUNNER_TEMP/$1" "docs/research/x86-stubs-lab/$1.rs"
  "$RUNNER_TEMP/$1"
}
rust() {
  # As the crates were, and with the changes; then everything else there is to check of these.
  for round in 1 2; do
    for flags in "--cfg lab_before" ""; do
      echo "## RUSTFLAGS=$flags"
      RUSTFLAGS="$flags -A unexpected_cfgs" CARGO_TARGET_DIR="target/lab${flags//[^a-z]/}" cargo test --locked --release -p simee-emu-x86run -- --ignored --nocapture --test-threads=1 speed 2>&1 | grep -v "Compiling\|Download\|^running\|^$\|^ok$\|test result: ok. 0"
    done
  done
}
tests() {
  # The same tests on the crates as they were, on the prototype but with MXCSR always stored, and on the prototype.
  for flags in "--cfg lab_before" "--cfg lab_always" ""; do
    echo "## tests with RUSTFLAGS=$flags"
    RUSTFLAGS="$flags -A unexpected_cfgs" CARGO_TARGET_DIR="target/lab${flags//[^a-z]/}" cargo test --no-fail-fast --locked --release -p simee-emu-x86run 2>&1 |
      grep "test result\|FAILED\|panicked\|^error\|^LAB\|left:\|right:" | cut -c1-1500 || true
  done
  RUSTFLAGS="-A unexpected_cfgs" CARGO_TARGET_DIR=target/lab cargo test --no-fail-fast --locked --release -p simee-emu-x86gen -p simee-emu-x86soft 2>&1 |
    grep "test result\|FAILED\|panicked\|^error" | cut -c1-600 || true
}
kernel() {
  python3 -I scripts/ci/fetch-sysimg-file.py google_apis/x86_64-36_r07.zip x86_64/kernel-ranchu \
    3f2c91f26b27e7c3a6f4a158383d7fb9a4cc87a2c321fc3ad77dc833b9e61a86 "$RUNNER_TEMP/kernel-ranchu"
  EMU_X86_COUNT=1 SIMEE_X86_KERNEL="$RUNNER_TEMP/kernel-ranchu" cargo test --locked --profile dist \
    -p simee-emu-x86soft --test kernel -- --ignored --nocapture kernel_runs
}
reach() {
  # What a gate over the call graph would say today: from the function that fills a miss, every function reached by a direct call or jump.
  objdump -d --no-show-raw-insn -M intel -C "$1" > "$RUNNER_TEMP/all.s"
  python3 -I - "$RUNNER_TEMP/all.s" <<'PY'
import re, sys
functions, name = {}, None
for line in open(sys.argv[1], errors="replace"):
    m = re.match(r"^[0-9a-f]+ <(.*)>:$", line)
    if m:
        name = m[1]
        functions[name] = dict(vector=0, to=set(), indirect=0)
        continue
    parts = line.split("\t")
    if name is None or len(parts) < 2:
        continue
    code = parts[1]
    f = functions[name]
    if re.search(r"\b[xyz]mm\d", code):
        f["vector"] += 1
    m = re.match(r"(call|jmp|j\w+)\s+(.*)", code)
    if m:
        t = re.search(r"^[0-9a-f]+ <(.*?)(\+0x[0-9a-f]+)?>\s*$", m[2])
        if t:
            if t[1] != name:
                f["to"].add(t[1])
        elif m[1] == "call":
            g = re.search(r"# [0-9a-f]+ <(.*?)(@.*|\+0x[0-9a-f]+)?>", code)
            f["indirect"] += 1
            f["to"].add("indirect: " + (g[1] if g else "?"))
print("functions:", len(functions), "with vector registers:", sum(f["vector"] > 0 for f in functions.values()))
for root in (r"Found.* as .*Blocks>::fill", r"Vcpu>?::translated", r"Vcpu>?::instruction$"):
    for start in [n for n in functions if re.search(root, n)][:1]:
        seen, todo, unknown = set(), [start], set()
        while todo:
            n = todo.pop()
            if n in seen:
                continue
            seen.add(n)
            for t in functions[n]["to"]:
                (todo.append(t) if t in functions else unknown.add(t))
        bad = sorted((-functions[n]["vector"], n) for n in seen if functions[n]["vector"])
        cold = [n for _, n in bad if re.search(r"panick|unwind|gimli|backtrace|std::io|fmt|miniz|addr2line", n)]
        print(f"\nfrom {start}: itself {functions[start]['vector']} vector instructions; {len(seen)} functions reached, {len(bad)} use vector registers ({len(cold)} of them in panics and formatting), {len(unknown)} targets outside or unknown")
        print("  unknown:", ", ".join(sorted(unknown))[:1500])
        for count, n in [b for b in bad if b[1] not in cold][:25]:
            print(f"  {-count:5} {n[:150]}")
PY
}
soft() {
  # What an object without SSE is: Rust for a target that has none, as x86_64-unknown-linux-gnu can't be told to do without.
  rustup target add x86_64-unknown-none
  cat > "$RUNNER_TEMP/soft.rs" <<'RS'
#![no_std]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! { loop {} }
#[repr(C)]
pub struct Entry { words: [u64; 32] }
#[unsafe(no_mangle)]
pub extern "C" fn copies(to: &mut Entry, from: &Entry) { to.words = from.words; }
#[unsafe(no_mangle)]
pub extern "C" fn copies_n(to: &mut [u64; 64], from: &[u64; 64], n: usize) { to[..n].copy_from_slice(&from[..n]); }
#[unsafe(no_mangle)]
pub extern "C" fn pair(a: &mut [u64; 2], b: &[u64; 2]) { *a = [b[0] + 1, b[1] + 1]; }
RS
  rustc -O --edition 2024 --crate-type lib --emit obj -C panic=abort --target x86_64-unknown-none -C relocation-model=pic -C code-model=small -o "$RUNNER_TEMP/soft.o" "$RUNNER_TEMP/soft.rs"
  echo "x86_64-unknown-none: $(objdump -d "$RUNNER_TEMP/soft.o" | grep -c '%xmm' || true) lines with xmm; calls out:"; nm -u "$RUNNER_TEMP/soft.o"
  rustc -O --edition 2024 --crate-type lib --emit obj -C panic=abort -o "$RUNNER_TEMP/hard.o" "$RUNNER_TEMP/soft.rs"
  echo "x86_64-unknown-linux-gnu: $(objdump -d "$RUNNER_TEMP/hard.o" | grep -c '%xmm' || true) lines with xmm; calls out:"; nm -u "$RUNNER_TEMP/hard.o"
  rustc -O --edition 2024 --crate-type lib --emit obj -C panic=abort -C target-feature=-sse,-sse2,+soft-float -o "$RUNNER_TEMP/none.o" "$RUNNER_TEMP/soft.rs" 2>&1 | head -12 || true
}
tests
if grep -q GenuineIntel /proc/cpuinfo; then
  bench vector
  rust
fi
# Done, in run 51777280185: soft; kernel; reach "$(find target/dist/deps -name 'kernel-*' -type f -executable | head -1)"
