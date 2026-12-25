#!/usr/bin/env python3
"""One mistake at a time in emu-x86cache: which does its test suite miss? Lane branches only."""
import pathlib
import subprocess

SRC = pathlib.Path("crates/emu-x86cache/src")
MUTANTS = [
    ("written: vCPUs keep their jump caches", "cache.rs", "        if !gone.is_empty() {\n            self.make_forget(host);\n        }\n", ""),
    ("evict: vCPUs keep their jump caches", "cache.rs", "if blocks > 0 || stopped {", "if blocks > 0 && !stopped {"),
    ("watch: nobody has a tag", "cache.rs", "tagged: self.lines.tagged(frame)", "tagged: false"),
    ("publish: the bytes never change", "cache.rs", "is_none_or(|f| f.changed > source.changes)", "is_none()"),
    ("settled: untagged whatever happened", "cache.rs", "is_some_and(|f| f.changed <= self.source.changes)", "is_some()"),
    ("store: no second look", "cache.rs", "check(f, l, self.lines.get_after_store(f))", "check(f, l, 0)"),
    ("allow_writes: marks that came and went", "lines.rs", " && self.kept.load(Relaxed) == kept", ""),
    ("allow_writes: no fence", "lines.rs", "        insert();\n        fence(SeqCst);", "        insert();"),
    ("mark: no fence", "lines.rs", "        }\n        fence(SeqCst);\n    }\n\n    /// Leaves only", "        }\n    }\n\n    /// Leaves only"),
    ("get_after_store: no fence", "lines.rs", "        fence(SeqCst);\n        self.get(frame)", "        self.get(frame)"),
    ("clear_out: exits stay in lists", "books.rs", "                    self.unlink(e);\n", ""),
    ("remove: links stay", "books.rs", "if going != Some(at.region()) {", "if false && going != Some(at.region()) {"),
    ("link: a removed block will do", "books.rs", ".filter(|b| b.alive).map(|b| (At::new", ".map(|b| (At::new"),
    ("enter: no look at the exclusive step", "grace.rs", "if self.stop.load(Acquire) {", "if false {"),
    ("start: no fence", "grace.rs", "        self.assert_outside(cpu);\n        fence(SeqCst);", "        self.assert_outside(cpu);"),
    ("exclusive: no fence", "grace.rs", "        let Claim { grace, cpu, .. } = *self;\n        fence(SeqCst);", "        let Claim { grace, cpu, .. } = *self;"),
    ("moved: sleepers aren't woken", "grace.rs", "if self.sleepers.load(Relaxed) != 0 {", "if false {"),
    ("find: torn reads", "table.rs", "            if home.head.load(Relaxed) != head {\n                continue;", "            if false {\n                continue;"),
    ("find: a block that moved is missed", "table.rs", "found.is_some() || self.buckets.load(Relaxed) == buckets", "true"),
]
missed = []
for name, file, old, new in MUTANTS:
    path = SRC / file
    text = path.read_text()
    assert text.count(old) == 1, f"{name}: {text.count(old)} places"
    path.write_text(text.replace(old, new))
    cmd = "cargo test -q --locked --release -p simee-emu-x86cache --lib"
    build = subprocess.run(f"{cmd} --no-run", shell=True, capture_output=True, text=True)
    if build.returncode:
        result = "DOES NOT BUILD\n" + build.stderr[-1500:]
    else:
        try:
            run = subprocess.run(["timeout", "-k", "1", "60", *cmd.split()], capture_output=True, text=True)
            failed = sorted({l.split()[-1] for l in run.stdout.splitlines() if l.startswith("    ") and "::" in l and " " not in l.strip()})
            result = "found by " + (", ".join(failed) or "a hang") if run.returncode else "MISSED"
        except subprocess.TimeoutExpired:
            result = "found by a hang"
    print(f"{name}: {result}", flush=True)
    path.write_text(text)
