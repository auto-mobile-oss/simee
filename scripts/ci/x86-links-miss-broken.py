"""Temporary: breaks the code of a TLB miss in one place after the other, and says which tests notice."""

import re
import subprocess
import sys

RUN, SOFT = "crates/emu-x86run/src/", "crates/emu-x86soft/src/"
TABLES = ["-p", "simee-emu-x86run", "--test", "tables"]
MMU = ["-p", "simee-emu-x86soft", "--lib"]
PIECES = "an_invalidation_finds_every_piece_among_hundreds_of_large_pages"
CHANGES = [
    ("no look for pieces", RUN + "second.rs", "if pieces || lower", "if false && pieces || lower", TABLES, PIECES),
    ("other places counted than asked for", RUN + "second.rs", "self.large[bucket(va, Size::Large, LARGE_BITS)] != 0", "self.large[(va >> 21) as usize % 1024] != 0", TABLES, PIECES),
    ("one code page alone", RUN + "area.rs", "let pieces = code.pieces(va);", "let pieces = 1;", TABLES, "no_jump_goes_to_a_page"),
    ("no pieces of 1 GiB of code", RUN + "area.rs", "if self.huge {", "if false {", TABLES, "no_jump_goes_to_a_page"),
    ("global code pages forgotten", RUN + "area.rs", "if !(code.local && mine || code.global && global)", "if !(code.local && mine)", TABLES, "no_jump_goes_to_a_page"),
    ("written without a write tag", RUN + "area.rs", "let writable = slot.has(flag::WRITABLE);", "let writable = true;", TABLES, "a_page_whose_write_tag_goes|a_filled_read_allows_no_write"),
    ("another address or process", RUN + "area.rs", "if !answers || ", "if ", TABLES, "a_miss_filled_with_something_else"),
    ("another's rights", RUN + "area.rs", "!slot.has(u64::from(by >> 16)) || ", "", TABLES, "a_miss_filled_with_something_else"),
    ("a copy nobody knows of", RUN + "area.rs", "                self.both |= 1 << self.view;\n                area::BOTH_TLB", "                area::BOTH_TLB", TABLES, "a_filled_miss_is_copied"),
    ("a user page kept for the kernel", RUN + "area.rs", " && !(slot.has(flag::USER) && access & area::ACCESS_KERNEL != 0)", "", TABLES, "a_filled_miss_keeps_the_stack"),
    ("a large page not noted", SOFT + "mmu.rs", "            self.large[word] |= bit;\n        }\n        self.slots", "            let _ = (word, bit);\n        }\n        self.slots", MMU, PIECES),
    ("large pages not noted again", SOFT + "mmu.rs", "                self.large[word] |= bit;\n", "                let _ = (word, bit);\n", MMU, PIECES),
]

unnoticed = 0
for what, path, old, new, args, test in [("nothing", RUN + "area.rs", "", "", TABLES, None), ("nothing", RUN + "area.rs", "", "", MMU, None)] + CHANGES:
    with open(path) as f:
        source = f.read()
    if old and source.count(old) != 1:
        sys.exit(f"{what}: found {source.count(old)} times")
    with open(path, "w") as f:
        f.write(source.replace(old, new) if old else source)
    ran = subprocess.run(["cargo", "test", "--locked", *args], capture_output=True, text=True, env=None)
    with open(path, "w") as f:
        f.write(source)
    failed = re.findall(r"^test (\S+) \.\.\. FAILED", ran.stdout, re.M)
    built = "test result:" in ran.stdout or "running " in ran.stdout
    good = built and (not failed and ran.returncode == 0 if test is None else any(re.search(test, name) for name in failed))
    unnoticed += not good
    print(f"{'ok ' if good else 'BAD'} {what}: {failed or 'no test failed'}{'' if built else ' ' + ran.stderr[-1500:]}", flush=True)
sys.exit(unnoticed != 0)
