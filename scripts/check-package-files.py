#!/usr/bin/env python3
"""Fails when a published crate compiles in a file that its package leaves out.

A crate's `include` list says what `cargo package` puts in the `.crate`. A file the list misses, or one
outside the crate's folder, still builds here and fails only when the packaged crate is built, on the
release pull request (release.yml's `package` job) or for whoever installs it. This compares what
`cargo package --list` prints with every file the crate's library, programs and build script reach:

  - modules: `mod name;`, with or without `#[path = ".."]`
  - `include_str!`, `include_bytes!` and `include!`, by a literal path or under CARGO_MANIFEST_DIR
  - files and folders of the crate that a string in the build script names

Code that only a test build has (`#[cfg(test)]`, `#[cfg(all(test, ..))]`), the tests, benches and
examples may read what they like: a package's build doesn't compile them. Code for another platform or
behind a feature counts, so any host finds what is missing. Nothing is compiled; it takes seconds.

  python3 -I scripts/check-package-files.py                     # this workspace
  python3 -I scripts/check-package-files.py --manifest-path M   # another one (the test)
"""

import json
import os
import re
import subprocess
import sys
from concurrent.futures import ProcessPoolExecutor

TOKEN = re.compile(
    r"""(?P<skip>\s+|//[^\n]*)
      | (?P<block>/\*)
      | [bc]?r(?P<hashes>\#*)"(?P<raw>.*?)"(?P=hashes)
      | [bc]?"(?P<str>(?:\\.|[^"\\])*)"
      | (?P<char>b?'(?:\\(?:x..|u\{[^}]*\}|.)|[^'\\])')
      | (?P<word>(?:r\#)?\w+)
      | (?P<punct>.)""",
    re.VERBOSE | re.DOTALL,
)
ITEMS = set("pub mod fn impl struct enum union const static use unsafe async extern trait type macro_rules".split())
# Most files name no other and aren't read further.
NAMES_FILE = re.compile(r"\bmod\s+(?:r#)?\w+\s*;|\binclude(?:_str|_bytes)?\s*!")
CLOSE = {"(": ")", "[": "]", "{": "}"}


def tokens(text):
    """[(kind, text)] with comments dropped; kind is "str", "word" or "punct"."""
    out, i = [], 0
    while i < len(text):
        m = TOKEN.match(text, i)
        i = m.end()
        if m["block"]:  # block comments nest
            depth = 1
            while depth and i < len(text):
                if text.startswith(("/*", "*/"), i):
                    depth += 1 if text[i] == "/" else -1
                    i += 2
                else:
                    i += 1
        elif m["raw"] is not None:
            out.append(("str", m["raw"]))
        elif m["str"] is not None:
            out.append(("str", re.sub(r"\\\n\s*", "", m["str"]).replace('\\"', '"').replace("\\\\", "\\")))
        elif m["word"]:
            out.append(("word", m["word"].removeprefix("r#")))
        elif m["punct"]:
            out.append(("punct", m["punct"]))
    return out


def group_end(toks, i):
    """The index after the bracket that closes the one at `i`."""
    depth = 0
    while i < len(toks):
        if toks[i][0] == "punct":
            if toks[i][1] in CLOSE:
                depth += 1
            elif toks[i][1] in CLOSE.values():
                depth -= 1
                if depth == 0:
                    return i + 1
        i += 1
    return i


def cfg_value(toks):
    """What a cfg predicate is outside a test build: True, False, or None when it depends on more."""
    if toks == [("word", "test")]:
        return False
    if len(toks) < 3 or toks[0][1] not in ("all", "any", "not") or toks[1][1] != "(":
        return None
    parts, part, i, end = [], [], 2, len(toks) - 1
    while i < end:
        if toks[i] == ("punct", ","):
            parts.append(part)
            part, i = [], i + 1
            continue
        stop = group_end(toks, i) if toks[i] == ("punct", "(") else i + 1
        part, i = part + toks[i:stop], stop
    values = [cfg_value(p) for p in [*parts, part] if p]
    if toks[0][1] == "not":
        return None if values[0] is None else not values[0]
    decides = toks[0][1] == "any"  # one True settles `any`, one False settles `all`
    if decides in values:
        return decides
    return None if None in values else not decides


def item_end(toks, i):
    """The index after the item, statement, field or match arm that starts at `i`."""
    while toks[i : i + 2] == [("punct", "#"), ("punct", "[")]:
        i = group_end(toks, i + 1)
    item = i < len(toks) and toks[i][1] in ITEMS
    while i < len(toks):
        kind, t = toks[i]
        if kind == "punct":
            if t in CLOSE:
                i = group_end(toks, i)
                if t == "{":
                    return i
                continue
            if t in CLOSE.values():
                return i
            if t == ";" or (t == "," and not item):
                return i + 1
        i += 1
    return i


class Crate:
    def __init__(self, root):
        self.root = root
        self.files = {}  # path: where it is named
        self.unread = []

    def reach(self, path, by):
        path = os.path.normpath(path)
        if path in self.files:
            return False
        self.files[path] = by
        return True

    def source(self, path, by, owns_folder):
        """Reads one Rust file; `owns_folder` when its modules are beside it (lib.rs, mod.rs, #[path])."""
        if not self.reach(path, by):
            return
        try:
            with open(path, encoding="utf-8") as f:
                text = f.read()
        except OSError:
            self.unread.append(f"{self.rel(path)} does not exist ({by})")
            return
        if not NAMES_FILE.search(text):
            return
        folder = os.path.dirname(path)
        self.walk(tokens(text), path, folder if owns_folder else os.path.splitext(path)[0], False)

    def rel(self, path):
        return os.path.relpath(path, self.root)

    def walk(self, toks, path, folder, inline):
        i, attr_path = 0, None
        while i < len(toks):
            t = toks[i]
            if t == ("punct", "#"):
                inner = toks[i + 1 : i + 2] == [("punct", "!")]
                start = i + 1 + inner
                if toks[start : start + 1] == [("punct", "[")]:
                    end = group_end(toks, start)
                    attr = toks[start + 1 : end - 1]
                    if attr[:2] == [("word", "cfg"), ("punct", "(")] and cfg_value(attr[2:-1]) is False:
                        if inner:
                            return
                        i, attr_path = item_end(toks, end), None
                        continue
                    for j in range(len(attr) - 2):
                        if attr[j : j + 2] == [("word", "path"), ("punct", "=")] and attr[j + 2][0] == "str":
                            attr_path = attr[j + 2][1]
                    # An attribute can include too: `#[doc = include_str!("../README.md")]`.
                    self.walk(attr, path, folder, inline)
                    i = end
                    continue
            if t == ("word", "mod") and i + 2 < len(toks) and toks[i + 1][0] == "word":
                name, after = toks[i + 1][1], toks[i + 2]
                if after == ("punct", ";"):
                    self.module(name, attr_path, path, folder, inline)
                    i, attr_path = i + 3, None
                    continue
                if after == ("punct", "{"):
                    end = group_end(toks, i + 2)
                    self.walk(toks[i + 3 : end - 1], path, os.path.join(folder, attr_path or name), True)
                    i, attr_path = end, None
                    continue
            if t[0] == "word" and t[1] in ("include_str", "include_bytes", "include"):
                if toks[i + 1 : i + 2] == [("punct", "!")] and toks[i + 2 : i + 3] and toks[i + 2][1] in CLOSE:
                    end = group_end(toks, i + 2)
                    self.include(t[1], toks[i + 3 : end - 1], path)
                    i = end
                    continue
            if t in (("punct", ";"), ("punct", "{"), ("punct", "}")):
                attr_path = None
            i += 1

    def module(self, name, attr_path, path, folder, inline):
        by = f"`mod {name};` in {self.rel(path)}"
        if attr_path:
            self.source(os.path.join(folder if inline else os.path.dirname(path), attr_path), by, True)
            return
        flat = os.path.join(folder, f"{name}.rs")
        nested = os.path.join(folder, name, "mod.rs")
        if not os.path.exists(flat) and os.path.exists(nested):
            self.source(nested, by, True)
        else:
            self.source(flat, by, False)

    def include(self, macro, args, path):
        strings = [t[1] for t in args if t[0] == "str"]
        by = f"`{macro}!` in {self.rel(path)}"
        words = [t[1] for t in args if t[0] == "word"]
        if not words and len(strings) == 1:
            target = os.path.join(os.path.dirname(path), strings[0])
        elif words == ["concat", "env"] and strings[0] == "CARGO_MANIFEST_DIR":
            target = self.root + "".join(strings[1:])
        elif "OUT_DIR" in strings:
            return  # the build script writes it
        else:
            self.unread.append(f"{by} takes a path this check can't read")
            return
        if macro == "include":
            self.source(target, by, True)
        else:
            self.reach(target, by)

    def build_script(self, path):
        """Files and folders of the crate that a string in the build script names."""
        with open(path, encoding="utf-8") as f:
            for kind, text in tokens(f.read()):
                name = text.removeprefix("cargo:").removeprefix(":").removeprefix("rerun-if-changed=")
                if kind != "str" or not name.strip("./") or "\n" in name or "\0" in name:
                    continue
                target = os.path.join(self.root, name)
                if os.path.exists(target):
                    self.reach(target, f"a string in {self.rel(path)}")


def package_lists(cargo_args, names):
    """{manifest path: the files `cargo package` would put in that crate}, for the crates in `names`."""
    # --allow-dirty: a local run has uncommitted changes, and nothing is packaged. The JSON output is a
    # nightly flag; `RUSTC_BOOTSTRAP=1` lets the pinned stable toolchain take it. One call for all
    # crates takes a second or two, one for each more than ten.
    cmd = ["cargo", "package", "-Zunstable-options", "--list", "--message-format", "json", "--allow-dirty", *cargo_args]
    cmd += [a for name in names for a in ("-p", name)]
    env = {**os.environ, "RUSTC_BOOTSTRAP": "1"}
    run = subprocess.run(cmd, capture_output=True, text=True, check=False, env=env)
    if run.returncode:
        sys.exit(f"check-package-files: cargo package --list: {run.stderr.strip()}")
    lists = {}
    for line in filter(None, run.stdout.splitlines()):
        files = json.loads(line)["files"]
        manifest = files["Cargo.toml"]["path"]
        lists[os.path.normpath(manifest)] = {name.replace("\\", "/") for name in files}
    return lists


def problems(package, packed):
    root = os.path.dirname(package["manifest_path"])
    crate = Crate(root)
    for target in package["targets"]:
        kinds = set(target["kind"])
        if kinds & {"test", "bench", "example"}:
            continue
        crate.source(target["src_path"], f"the crate's {'/'.join(target['kind'])} target", True)
        if "custom-build" in kinds:
            crate.build_script(target["src_path"])
    found = [f"{package['name']}: {u}" for u in crate.unread]
    for path, by in crate.files.items():
        rel = crate.rel(path).replace(os.sep, "/")
        if rel in packed or any(p.startswith(rel + "/") for p in packed) or not os.path.exists(path):
            continue
        why = "is outside the crate" if rel.startswith("../") else "is not in the package: add it to `include`"
        found.append(f"{package['name']}: {rel} {why} ({by})")
    return found, len(crate.files)


def main():
    args = sys.argv[1:]
    if args and (len(args) != 2 or args[0] != "--manifest-path"):
        sys.exit("usage: check-package-files.py [--manifest-path Cargo.toml]")
    cmd = ["cargo", "metadata", "--no-deps", "--format-version", "1", *args]
    meta = json.loads(subprocess.run(cmd, check=True, capture_output=True, text=True).stdout)
    crates = [p for p in meta["packages"] if p["publish"] is None or p["publish"]]
    lists = package_lists(args, [p["name"] for p in crates])
    packed = [lists[os.path.normpath(p["manifest_path"])] for p in crates]
    with ProcessPoolExecutor(min(os.cpu_count() or 4, 8)) as pool:
        results = list(pool.map(problems, crates, packed))
    found = [line for lines, _ in results for line in lines]
    if found:
        print("check-package-files: the package leaves out files these crates are built with:", file=sys.stderr)
        for line in found:
            print(f"  {line}", file=sys.stderr)
        sys.exit(1)
    print(f"check-package-files: {len(crates)} published crates package the {sum(n for _, n in results)} files they compile in")


if __name__ == "__main__":
    main()
