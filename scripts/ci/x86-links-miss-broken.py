"""Temporary: breaks the code of a TLB miss in one place after the other, and says which tests notice."""

import re
import subprocess
import sys

RUN, SOFT = "crates/emu-x86run/src/", "crates/emu-x86soft/src/"
TABLES = ["-p", "simee-emu-x86run", "--test", "tables"]
MMU = ["-p", "simee-emu-x86soft", "--lib"]
PIECES = "an_invalidation_finds_every_piece_among_hundreds_of_large_pages"
CHANGES = [
    ("the user's stack displaced", RUN + "area.rs", " && !(slot.has(flag::USER) && access & area::ACCESS_KERNEL != 0)", "", TABLES, "a_filled_miss_keeps_the_stack"),
    ("a user page kept for the kernel", RUN + "area.rs", " && !(slot.has(flag::USER) && access & area::ACCESS_KERNEL != 0) {\n            let at = area::STACK_ENTRY[usize::from(slot.has(flag::USER))]", " {\n            let at = area::STACK_ENTRY[usize::from(access & area::ACCESS_KERNEL == 0)]", TABLES, "a_filled_miss_keeps_the_stack"),
    ("kept without a write tag", RUN + "area.rs", "ACCESS_KEPT != 0 && writable && ", "ACCESS_KEPT != 0 && ", TABLES, "a_filled_pop_keeps_no_page"),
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
