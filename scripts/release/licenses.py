#!/usr/bin/env python3
"""Writes THIRD_PARTY_LICENSES.txt: the notices of everything a simee program links or carries.

    licenses.py OUT --target TRIPLE [--manifest Cargo.toml] [--package NAME]... [--features LIST] [--crates-only]

The crates are the ones `cargo tree` says this build links for TRIPLE with these features: give it what the build was given.
Each crate's own license and notice files are copied, C code it carries included, and equal texts are written once. A crate that
ships none gets the standard text its manifest names, with its authors. A crate with neither stops this with its name: no
release goes out without its notice. Rust's standard library brings its own list, from the toolchain. `--crates-only` leaves
THIRD_PARTY_NOTICES.md out, for a package that neither carries nor downloads what it names.
"""

import argparse
import html.parser
import json
import os
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
NAMED = re.compile(r"^(licen[cs]e|copying|copyright|notice|unlicense|patents|ofl)([-_.].*)?$|[-_.](licen[cs]e|ofl)(\.(txt|md))?$", re.I)
CODE = {".rs", ".c", ".h", ".py", ".go", ".html", ".toml", ".json", ".yml", ".yaml", ".sh", ".css", ".js", ".pl", ".cc", ".kt"}
# `tests` too: what only a crate's tests use is in no program.
SKIP = {".git", "target", "node_modules", "tests", "testdata", "benches", "examples"}
# In the order they are taken from `A OR B`. Apache-2.0 has no line for a copyright holder.
STANDARD = ("Apache-2.0", "MIT", "BSD-3-Clause", "BSD-2-Clause")
MIT = """Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation
files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy,
modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software
is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES
OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE
LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN
CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE."""
BSD3 = """Redistribution and use in source and binary forms, with or without modification, are permitted provided that the following
conditions are met:

1. Redistributions of source code must retain the above copyright notice, this list of conditions and the following disclaimer.
2. Redistributions in binary form must reproduce the above copyright notice, this list of conditions and the following
   disclaimer in the documentation and/or other materials provided with the distribution.
3. Neither the name of the copyright holder nor the names of its contributors may be used to endorse or promote products derived
   from this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT
NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL
THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES
(INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE
OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE."""

BSD2 = re.sub(r"3\. Neither.*?permission\.\n", "", BSD3, flags=re.S)


def fail(why):
    sys.exit(f"licenses.py: {why}")


def run(args):
    done = subprocess.run(args, stdout=subprocess.PIPE, encoding="utf-8")
    if done.returncode:
        fail(f"{' '.join(args[:2])} failed")
    return done.stdout


def linked(options):
    """The crates from outside the repository that the build links, as `cargo metadata` describes them."""
    common = ["--locked", "--manifest-path", options.manifest]
    tree = ["cargo", "tree", *common, "--target", options.target, "-e", "normal,no-proc-macro", "--prefix", "none", "-f", "{p}"]
    for package in options.package:
        tree += ["-p", package]
    if options.features:
        tree += ["--features", options.features]
    names = {tuple(line.split()[:2]) for line in run(tree).splitlines() if line.strip()}
    known = json.loads(run(["cargo", "metadata", *common, "--format-version", "1", "--all-features", "--filter-platform", options.target]))
    crates = {(p["name"], "v" + p["version"]): p for p in known["packages"]}
    missing = sorted(names - crates.keys())
    if missing:
        fail(f"cargo metadata doesn't know {missing}")
    return [crates[n] for n in sorted(names) if crates[n]["source"]]


def files(folder, deep=True):
    found = []
    for at, folders, names in os.walk(folder):
        folders[:] = sorted(f for f in folders if f not in SKIP) if deep else []
        for name in sorted(names):
            path = pathlib.Path(at, name)
            within = re.fullmatch("licen[cs]es", path.parent.name, re.I)
            if (NAMED.search(name) or within) and path.suffix.lower() not in CODE and path.is_file():
                found.append(path)
    return found


def text_of(path):
    text = path.read_bytes().decode("utf-8", "replace").replace("\r\n", "\n").replace("\f", "\n")
    return "\n".join(line.rstrip() for line in text.splitlines()).strip("\n")


def own_texts(crate):
    """What a crate says itself. One of a git repository's crates may leave it to the files at the repository's root."""
    folder = pathlib.Path(crate["manifest_path"]).parent
    found = files(folder)
    if crate["source"].startswith("git+"):
        while not (folder / ".git").exists() and folder.parent != folder and "checkouts" in folder.parts[:-2]:
            folder = folder.parent
            found += files(folder, deep=False)
    texts = [text_of(p) for p in dict.fromkeys(found)]
    # A symbolic link that Windows or a package wrote as a file has the other file's path in it.
    return [t for t in texts if len(t) > 100]


def standard_text(crate):
    name = f"{crate['name']} {crate['version']}"
    said = crate["license"] or ""
    # `A AND B` needs both, so it is never answered with one of them.
    choices = [] if re.search(r"\b(AND|WITH)\b", said) else re.split(r"\s+OR\s+|/", said)
    license = next((s for s in STANDARD if s in (c.strip(" ()") for c in choices)), None)
    if license is None:
        fail(f"{name} ({said or 'no license in its manifest'}) ships no license file, and there is no standard text for it here")
    if license == "Apache-2.0":
        return text_of(ROOT / "LICENSE")
    authors = [re.sub(r"\s*<[^>]*>", "", a) for a in crate["authors"]] or [f"The {crate['name']} authors"]
    holder = f"Copyright (c) {', '.join(authors)}"
    title, text = {"MIT": ("MIT License", MIT), "BSD-3-Clause": ("BSD 3-Clause License", BSD3), "BSD-2-Clause": ("BSD 2-Clause License", BSD2)}[license]
    return f"{title}\n\n{holder}\n\n{text}"


class Text(html.parser.HTMLParser):
    """The text of a page, a line per block."""

    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.out, self.hidden = [], 0

    def handle_starttag(self, tag, attrs):
        self.hidden += tag in ("style", "script")
        if tag in ("p", "h1", "h2", "h3", "h4", "li", "pre", "summary", "details", "div", "br"):
            self.out.append("\n")

    def handle_endtag(self, tag):
        self.hidden -= tag in ("style", "script")

    def handle_data(self, data):
        if not self.hidden:
            self.out.append(data)


def rust_library():
    path = pathlib.Path(run(["rustc", "--print", "sysroot"]).strip(), "share/doc/rust/COPYRIGHT-library.html")
    if not path.is_file():
        fail(f"the toolchain has no {path}")
    page = Text()
    page.feed(path.read_text(encoding="utf-8"))
    lines = (line.rstrip() for line in "".join(page.out).splitlines())
    return re.sub(r"\n{3,}", "\n\n", "\n".join(lines)).strip()


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("out")
    parser.add_argument("--target", required=True)
    parser.add_argument("--manifest", default=str(ROOT / "Cargo.toml"))
    parser.add_argument("--package", action="append", default=[])
    parser.add_argument("--features", default="")
    parser.add_argument("--crates-only", action="store_true")
    options = parser.parse_args()

    crates = linked(options)
    if not crates:
        fail("this build links no crate from outside the repository, which can't be right")
    by_text = {}
    for crate in crates:
        for text in own_texts(crate) or [standard_text(crate)]:
            key = re.sub(r"\s+", " ", text)
            users = by_text.setdefault(key, (text, []))[1]
            name = f"{crate['name']} {crate['version']}"
            if name not in users:
                users.append(name)

    rule = "=" * 100
    out = [
        "Third-party software in simee",
        "",
        "simee's own code is under the Apache License 2.0 (LICENSE). Its programs also contain the software below, under the",
        "licenses that follow.",
        "",
        "Rust crates:",
        "",
    ]
    for crate in crates:
        link = crate["repository"] or crate["homepage"] or f"https://crates.io/crates/{crate['name']}"
        out.append(f"  {crate['name']} {crate['version']}  ({crate['license'] or 'see its text'})  {link}")
    for text, users in by_text.values():
        out += ["", rule, *(f"  {u}" for u in users), rule, "", text]
    for path in () if options.crates_only else (ROOT / "THIRD_PARTY_NOTICES.md", *extra(options)):
        out += ["", rule, f"  {path.relative_to(ROOT).as_posix()} in simee's repository", rule, "", text_of(path)]
    out += ["", rule, "  Rust's standard library", rule, "", rust_library(), ""]
    pathlib.Path(options.out).write_text("\n".join(out), encoding="utf-8", newline="\n")
    print(f"{options.out}: {len(crates)} crates, {len(by_text)} texts")


def extra(options):
    """The desktop's fonts and icons, with their notices."""
    folder = pathlib.Path(options.manifest).resolve().parent / "assets"
    notices = folder / "THIRD_PARTY_NOTICES.md"
    return [notices, *files(folder)] if notices.is_file() else []


if __name__ == "__main__":
    main()
