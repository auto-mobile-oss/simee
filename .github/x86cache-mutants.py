#!/usr/bin/env python3
"""One mistake at a time in emu-x86cache, its thread tests or its Tear models: what misses it? Lane branches only."""
import pathlib
import subprocess
import sys

CRATE = pathlib.Path("crates/emu-x86cache/src")
TEAR = pathlib.Path("tear/src")
LOOK_ONCE = "if self.look(v)\n                    && let Some(line) = self.cpus[v].jump.take()"
NO_LOOK = "self.cpus[v].answer = Answer::Done;\n                if let Some(line) = self.cpus[v].jump.take()"
UNIT = [
    ("nothing", CRATE / "lib.rs", "mod books;", "mod books; "),
    ("point never says leave", CRATE / "grace.rs", "if self.grace.stop.load(Relaxed) { Polled::Leave }", "if false { Polled::Leave }"),
    ("point: no fence", CRATE / "grace.rs", "number.swap(number.load(Relaxed) + by, SeqCst);\n        fence_after_exchange();", "number.store(number.load(Relaxed) + by, Release);"),
("the test's vCPU looks at its word once", CRATE / "tests.rs", "                    now = None;\n                    floor = settled[l].load(Acquire).max(own[l]);\n", "                    now = None;\n                    floor = settled[l].load(Acquire).max(own[l]);\n                    break;\n"),
    ("evict whatever others did", CRATE / "cache.rs", "if books.evictions != seen.0 {", "if false {"),
    ("pages are never swept", CRATE / "books.rs", "if self.pages.len() >= self.most_pages {", "if false {"),
    ("a page has two numbers", CRATE / "cache.rs", "!page.is_some_and(|p| books.keep_number(packed, p))", "!page.is_some_and(|p| books.keep_number(packed, p) || true)"),
    ("new code isn't serialized", CRATE / "cache.rs", "if books.is_reused(entry) {", "if false {"),
    ("watching nothing is fine", CRATE / "cache.rs", "assert!(lines != 0 && frame.is_multiple_of(4096)", "assert!(frame.is_multiple_of(4096)"),
    ("watching no page is fine", CRATE / "cache.rs", "assert!(lines != 0 && frame.is_multiple_of(4096)", "assert!(lines != 0"),
]
MODEL = [
    ("point never says leave", "x86-grace", CRATE / "grace.rs", "if self.grace.stop.load(Relaxed) { Polled::Leave }", "if false { Polled::Leave }"),
    ("bits are taken without point", "x86-grace", TEAR / "x86cache.rs", "*taken |= std::mem::take(&mut self.poked[v]);", "*taken = false; self.poked[v] = false;"),
    ("no look after point", "x86-blocks", TEAR / "x86cache.rs", LOOK_ONCE, NO_LOOK),
    ("no look after point", "x86-first-translation", TEAR / "x86cache.rs", LOOK_ONCE, NO_LOOK),
    ("evict whatever others did", "x86-blocks", CRATE / "cache.rs", "if books.evictions != seen.0 {", "if false {"),
]


def unit():
    cmd = "cargo test -q --locked --release -p simee-emu-x86cache --lib"
    build = subprocess.run(f"{cmd} --no-run", shell=True, capture_output=True, text=True)
    if build.returncode:
        return "DOES NOT BUILD\n" + build.stderr[-1500:]
    run = subprocess.run(["timeout", "-k", "1", "90", *cmd.split()], capture_output=True, text=True)
    failed = sorted({l.split()[-1] for l in run.stdout.splitlines() if l.startswith("    ") and "::" in l and " " not in l.strip()})
    return "found by " + (", ".join(failed) or "a hang") if run.returncode else "MISSED"


def model(test):
    run = subprocess.run(["scripts/tear.sh", "test", "--test", test, "--runs", "5000", "--seed", "1", "--time", "3m"], capture_output=True, text=True)
    lines = [l.strip() for l in run.stdout.splitlines() if l.startswith(("PASS", "FAIL", "  failed"))]
    return f"exit {run.returncode}: " + " | ".join(lines) if lines else "NO RESULT\n" + run.stderr[-1500:]


def mutate(path, old, new, run):
    text = path.read_text()
    assert text.count(old) == 1, f"{path}: {text.count(old)} places for {old}"
    path.write_text(text.replace(old, new))
    try:
        return run()
    finally:
        path.write_text(text)


if sys.argv[1] == "unit":
    for name, path, old, new in UNIT:
        print(f"{name}: {mutate(path, old, new, unit)}", flush=True)
else:
    for name, test, path, old, new in MODEL:
        print(f"{name} [{test}]: {mutate(path, old, new, lambda: model(test))}", flush=True)
