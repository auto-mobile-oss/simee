"""Makes one mistake at a time, and says which tests fail. Only on the lane's branch."""
import re, subprocess, sys

RUN, CACHE = "simee-emu-x86run", "simee-emu-x86cache"
CODE, AREA, ENTER = (f"crates/emu-x86run/src/{f}.rs" for f in ("code", "area", "enter"))
MISTAKES = [
    ("obey doesn't ask for it", RUN, AREA, "self.mark.wanted = true;", ""),
    ("set_jump doesn't look at the number", RUN, AREA, "self.mark.found(block.id);", ""),
    ("run doesn't look at the number", RUN, ENTER, "self.mark.found(at.id);", ""),
    ("stored is one too many", RUN, CODE, "id.0.wrapping_add(1), Ordering::Release", "id.0.wrapping_add(2), Ordering::Release"),
    ("stored isn't raised", RUN, CODE, "self.stored.store(id.0.wrapping_add(1), Ordering::Release);", "let _ = id;"),
    ("found is off by one", RUN, CODE, "!self.stored.is_after(block)", "block.is_after(self.stored)"),
    ("a call of serialize isn't seen", RUN, CODE, "serialized != mark.serialized", "false"),
    ("the mark stays for another code memory", RUN, ENTER, "self.mark = Mark::new();", ""),
    ("the CPU isn't looked at on the way in", RUN, CODE, "mark.cpu.is_none() || sys::cpu_number() != mark.cpu", "mark.cpu.is_none()"),
    ("the CPU isn't looked at on the way out", RUN, CODE, "            mark.cpu = None;\n", ""),
    ("wanted is never done with", RUN, CODE, "wanted: false, done", "wanted: true, done"),
    ("a block is found before it is stored", CACHE, "crates/emu-x86cache/src/cache.rs",
     "        host.write(id, entry, &unit.code);\n        books.publish(&self.table, packed, id, entry);\n",
     "        books.publish(&self.table, packed, id, entry);\n        host.write(id, entry, &unit.code);\n"),
    ("(expected to go unnoticed) the instruction is gone", RUN, CODE, "        sys::serialize();\n", ""),
    ("(expected to go unnoticed) the number before the code", RUN, CODE, "        self.write(at, code);\n        // Release", "        // Release"),
]
bad = 0
for name, crate, path, was, now in MISTAKES:
    text = open(path).read()
    assert text.count(was) == 1, (name, text.count(was))
    changed = text.replace(was, now)
    if "the number before" in name:
        store = "        self.stored.store(id.0.wrapping_add(1), Ordering::Release);\n"
        changed = changed.replace(store, store + "        self.write(at, code);\n")
    open(path, "w").write(changed)
    build = subprocess.run(["cargo", "test", "--locked", "-p", crate, "--all-targets", "--no-run"], capture_output=True, text=True)
    r = subprocess.run(["timeout", "300", "cargo", "test", "--locked", "--no-fail-fast", "-p", crate, "--all-targets"], capture_output=True, text=True)
    open(path, "w").write(text)
    failed = sorted(set(re.findall(r"^test (\S+) \.\.\. FAILED", r.stdout, re.M)))
    expected = not name.startswith("(")
    ok = build.returncode == 0 and bool(failed) == expected
    bad += not ok
    print(("ok   " if ok else "WRONG"), name, "->", failed if build.returncode == 0 else "doesn't build\n" + build.stderr[-1500:], flush=True)
sys.exit(bad != 0)
