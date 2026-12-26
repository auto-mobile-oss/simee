"""Writes a C file of 4,000 different functions, about 80 instructions in 9 blocks each: code that no CPU has run before."""
import random
import sys

COUNT = 4000
random.seed(4827)
out = ["#include <stdint.h>", "static volatile uint64_t memory[64];"]
for n in range(COUNT):
    lines = [f"__attribute__((noinline)) static uint64_t f{n}(uint64_t x) {{", f"  uint64_t y = x ^ {random.getrandbits(32)}u;"]
    for _ in range(4):
        a, b, c, d = (random.getrandbits(30) | 1 for _ in range(4))
        shift, slot, other = random.randrange(1, 63), random.randrange(64), random.randrange(64)
        lines.append(f"  if ((x >> {shift}) & 1) {{ x += y * {a}u; memory[{slot}] = x; }} else {{ x ^= y + {b}u; y += memory[{other}]; }}")
        lines.append(f"  y = (y << {shift} | y >> {64 - shift}) + (x ^ {c}u); x -= (y >> {random.randrange(1, 40)}) * {d}u;")
    lines.append("  return x + y;\n}")
    out += lines
out.append("uint64_t (*const fresh[])(uint64_t) = {" + ", ".join(f"f{n}" for n in range(COUNT)) + "};")
out.append(f"const int fresh_count = {COUNT};")
with open(sys.argv[1], "w") as to:
    to.write("\n".join(out) + "\n")
