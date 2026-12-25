"""TEMPORARY: one boot in a profiler, whose hot functions it annotates, and one that records what it asks of the tables."""
import os
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
import x86_bench as bench

SYMBOLS = """<simee_emu_x86cache::table::Table>::find
<simee_emu_x86cache::table::Table>::collect
<simee_emu_x86run::area::Area>::drop_page
<simee_emu_x86run::area::Area>::set_page
<simee_emu_x86run::area::Area>::insert
<simee_emu_x86soft::mmu::Tlb>::drop_page
<simee_emu_x86soft::mmu::Shortcuts>::find
<simee_emu_x86cache::cache::Cache>::page
<simee_emu_x86cache::books::Books>::index_at
<simee_emu_x86run::ram::Memory>::read::{closure#0}
simee_x86run_miss
simee_x86run_indirect""".splitlines()

bench.TIMEOUT = 900
b = bench.Bench()
b.first()
b.restore()
b.boot("a-profile", "a", "completed", profile=True)
data = "out/a-profile.data"
for i, symbol in enumerate(SYMBOLS):
    got = subprocess.run(["perf", "annotate", "-i", data, "--stdio", "-s", symbol], capture_output=True, text=True, errors="replace")
    Path(f"out/annotate-{i}.txt").write_text(f"{symbol}\n{got.stdout}\n{got.stderr[-2000:]}")
print(b.profile("a-profile")[1][:40], flush=True)
b.restore()
Path("record").mkdir(exist_ok=True)
os.environ["SIMEE_X86_RECORD"] = str(Path("record").absolute())
b.boot("t-record", "t", "completed")
subprocess.run(["ls", "-l", "record", "out"], check=True)
subprocess.run("for f in record/*.zst; do zstd -lv $f | grep -i size; done", shell=True, check=True)
sys.exit(bool(b.failed))
