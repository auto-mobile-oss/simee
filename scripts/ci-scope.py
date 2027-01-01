#!/usr/bin/env python3
"""What CI has to run on macOS, derived from the code.

    scripts/ci-scope.py macos-crates     # the crates that can behave differently on macOS, and why
    scripts/ci-scope.py check            # .config/macos-tests.txt names exactly those crates, and
                                         # linux-x86-boot.yml's push paths take what its build reads
    scripts/ci-scope.py changes [--base <rev> | --base-tree <dir>] < files
                                         # which jobs a change list needs (key=value lines)
    scripts/ci-scope.py mac-only-dirs    # the macOS-only crates' directories (a pull request's Mac path rule)
    scripts/ci-scope.py mac-filter [--explain] [crate...]
                                         # the nextest filterset a pull request's macOS run adds
                                         # (-E): the tests that can behave differently there
    scripts/ci-scope.py range            # `<base> <head>` the running Actions event's change
                                         # spans, or nothing: scope everything

The `linux` job runs the whole workspace's tests; the macOS `lint-test` job lints the whole
workspace (cfg(macos) code only compiles there) but tests only the crates in
`.config/macos-tests.txt`: those that can behave differently on macOS. A crate is in when one of
its compiled files (on macOS) has a `cfg` that differs between aarch64 macOS and x86_64 Linux
(`#[cfg]`, `#![cfg]`, `cfg!`, `cfg_attr` other than lint levels), when its Cargo.toml has a
macOS-only dependency, when it carries Objective-C, Swift or C with `__APPLE__`, or when it builds
on macOS and depends (normal or dev) on a crate that is in. Code gated off on macOS
(`#[cfg(target_os = "linux")] mod soft;`, emu-kvm) doesn't count. `check` fails when a crate is
missing from the list (or listed without reason), so the macOS test run can't silently drop one.
`check` also derives what Linux x86 boot's `cargo build -p` compiles on Linux (`cargo metadata`,
then the module trees) and fails when its push paths skip a file that build reads, or
name a crate it doesn't build. And it checks that desktop/Cargo.toml's `ci` profile builds every
workspace crate the desktop depends on at opt-level 0 (its registry dependencies stay at 2).

A changed `desktop/src/**/*.rs` whose text contains `` `simee `` also reaches `linux`: the CLI test
`every_simee_command_in_an_error_parses` reads it at run time (#3951).

`changes` reads changed paths (one per line; renames as both paths) and prints `lint`, `mac`,
`desktop`, `emu`, `streaming`, `kvm`, `arm64`, `ondevice`, `host_app` and `macos` (desktop or emu) as true/false: whether
the change can affect the macOS lint-test job, the desktop workspace (macOS and Linux), the macOS
release build of emu, the streaming tests (the Chromium WHEP playback tests and the MediaMTX job:
the workspace crates `simee-whep-tests` builds and runs, their MediaMTX config and the scripts
that fetch MediaMTX and Chrome, Cargo.lock, and what every job reads), `desktop_mac` and
`streaming_mac` (the Mac's narrower reads of those two, which the desktop steps and the WHEP steps
of `lint-test` use: `desktop_mac` skips a shared file `desktop-linux` builds too, and
`streaming_mac` the closure crates' files the tests don't name, see STREAMING_MAC_CRATES), the `kvm-x86` job (what
`simee-emu-kvm`'s tests build) or the `kvm-arm64-smoke` job (the crates whose Linux build depends
on the architecture, the smoke test's crate, and what those build from: the x86_64 `linux` job
lints and tests the rest the same way) or the on-device builds (`ondevice/` and scripts/ondevice-build.sh:
the `ondevice-android` job and the iOS step of `lint-test`; no Rust job reads them), `host_app`'s end-to-end
tests (the job `host-app`, which builds the Playground they start), and `linux`:
the x86_64 `linux` job (every workspace file some Linux build can compile, what that code names or
includes, the scripts ci.yml runs, the lockfile and `.config/`). It also prints `tests`: the workspace crates whose
tests the change can reach on macOS (the changed crates and every crate that depends on one,
dev dependencies included), or `all`. The macOS lint-test job tests the listed crates among
them; the `linux` and `linux-coverage` jobs still test the whole workspace on every change that
reaches it.
`mac` is `lint` narrowed to what the Mac's `lint-test` job can tell apart from Linux's: a Rust
file that compiles on macOS reaches `mac` only when it is a build script, its cfgs differ between
macOS and Linux (or Linux doesn't compile it), or its crate, or a crate that depends on it, is one
whose tests the Mac keeps whole (`mac-filter`: a macOS-only crate, a dispatch point, a dependency
with macOS code). Every other way to reach `lint` (a non-Rust file of a crate, a Cargo.toml, the
lockfile, the toolchain, `.cargo/`, an include, a script, ci.yml, a file no module tree knows)
reaches `mac` too. The cross-clippy for macOS (`mac-cross-lint`) and the `linux` job cover the rest
of what `lint` stands for, so `lint-test` runs when `mac`, `desktop_mac`, `streaming_mac` or
`ondevice` is set; a push to main runs it when the change since the last successful push run of CI sets one of
those (scripts/ci/push-mac-scope.sh), and the nightly run scopes everything.
A change to ci.yml itself scopes by job block against the --base tree: edits confined to the Linux
jobs (`linux`, `linux-tls-off`, `linux-coverage`, `kvm-arm64-smoke`, `checks` and the push-only ones) set only their own scopes, not the macOS ones. The
preamble before `jobs:` (env, triggers), `runner-scope`, `mac-route`, `lint-test`,
`ci-ok`, a job it doesn't know, a YAML anchor in a changed block, or no --base tree to compare, scope everything.
Docs, Linux-only Rust files, scripts no CI job runs and other workflows affect none of them; a
script counts for the jobs whose config or code names it (and the scripts it names, in turn),
and any file the code a job builds include_str!s or include_bytes!s counts for that job. A cfg
is evaluated three-valued: a predicate the target doesn't fix (a feature, `test`,
`debug_assertions`) is unknown, and code whose gate comes out unknown counts as compiled.
Each path is judged in this tree and in the --base tree (the diff's other side) and the answers
are OR-ed, so a deleted, renamed or newly gated file counts by what it was too. Scoping fails
safe: a path it doesn't know, a path in neither tree, a name a job uses that points at no file,
or anything it can't read or parse (a tree, a cfg, an argument) affects all. `check` fails on a
name a job uses that points at no file, so that fail-safe never becomes every pull request's
scope unnoticed. Stdlib only; runs on Python 3.8+.
"""

import io
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
LIST = ".config/macos-tests.txt"

MAC = {"target_os": "macos", "target_vendor": "apple", "target_family": "unix", "target_arch": "aarch64",
       "target_env": "", "target_pointer_width": "64", "target_endian": "little", "unix": True, "windows": False}
LINUX = {"target_os": "linux", "target_vendor": "unknown", "target_family": "unix", "target_arch": "x86_64",
         "target_env": "gnu", "target_pointer_width": "64", "target_endian": "little", "unix": True, "windows": False}
# The cfgs build scripts set (`cargo::rustc-cfg`), as each build script decides them for the two
# targets above: apps/emu/build.rs and crates/emu-vmm/build.rs pick the hypervisor backend.
# `check` fails when a build script declares one (`rustc-check-cfg`) that isn't here.
BUILD_CFGS = {
    # name: (on MAC, on LINUX)
    "hv": (True, False),
    "hv_hvf": (True, False),
    "hv_kvm": (False, False),
    "hv_x86": (False, True),
    "hv_whpx": (False, False),
    "hv_kvm_x86": (False, True),
    "soft": (False, True),
    "boots": (True, True),
}
MAC.update({n: v[0] for n, v in BUILD_CFGS.items()})
LINUX.update({n: v[1] for n, v in BUILD_CFGS.items()})
# Intel macOS (the `lint-intel` job): `emu` has no hypervisor backend there, so no build script
# sets any of the backend cfgs, and the "not supported on this Mac" code is what compiles.
MAC_X86 = dict(MAC, target_arch="x86_64", **{n: False for n in BUILD_CFGS})
# Linux on any architecture: the architecture and the build scripts' cfgs left open, so code
# gated on them counts as compiled (ev3's unknown).
ARCH_KEYS = ("target_arch",) + tuple(BUILD_CFGS)
LINUX_ANY = {k: v for k, v in LINUX.items() if k not in ARCH_KEYS}
LINT_ATTRS = ("allow", "expect", "warn", "deny", "forbid")


# --- cfg expressions -------------------------------------------------------------------------

def parse_cfg(text):
    """`all(target_os = "macos", not(test))` -> nested tuples: ("all", [...]), ("kv", k, v), ("name", n)."""
    text = text.strip()
    if text.startswith("(") and text.endswith(")"):
        text = text[1:-1]
    toks = re.findall(r'"(?:[^"\\]|\\.)*"|[A-Za-z_][A-Za-z0-9_]*|[(),=]', text)
    pos = [0]

    def peek():
        return toks[pos[0]] if pos[0] < len(toks) else None

    def take():
        if pos[0] >= len(toks):
            raise ValueError("can't parse cfg(%s)" % text)
        pos[0] += 1
        return toks[pos[0] - 1]

    def pred():
        name = take()
        if peek() == "(":
            take()
            args = []
            while peek() != ")":
                args.append(pred())
                if peek() == ",":
                    take()
            take()
            return (name, args)
        if peek() == "=":
            take()
            return ("kv", name, take().strip('"'))
        return ("name", name)

    e = pred()
    if pos[0] != len(toks):
        raise ValueError("can't parse cfg(%s)" % text)
    return e


def ev3(e, env):
    """cfg(e) on env: True, False, or None when it turns on a predicate env doesn't fix (a
    feature, `test` and `debug_assertions` outside an override: both builds exist)."""
    kind = e[0]
    if kind in ("all", "any"):
        vals = [ev3(a, env) for a in e[1]]
        decides = kind == "any"  # any: one True decides it; all: one False does
        if decides in vals:
            return decides
        return None if None in vals else not decides
    if kind == "not":
        v = ev3(e[1][0], env) if len(e[1]) == 1 else None
        return None if v is None else not v
    if kind == "kv":
        return env[e[1]] == e[2] if e[1] in env else None
    if kind == "name":
        return env[e[1]] if e[1] in env else None
    return None


def present(e, env, overrides=None):
    """Whether code under cfg(e) can be compiled for env: unless it's surely off there."""
    return ev3(e, dict(env, **(overrides or {}))) is not False


def unknowns(e, env, out):
    """The predicates in e that env doesn't fix, by repr."""
    if e[0] in ("all", "any", "not"):
        for a in e[1]:
            unknowns(a, env, out)
    elif e[0] not in ("kv", "name") or e[1] not in env:
        out.add(repr(e))
    return out


def predicates(e, out):
    """The names cfg(e) turns on (`target_arch`, `unix`, `hv_kvm`, ...)."""
    if e[0] in ("all", "any", "not"):
        for a in e[1]:
            predicates(a, out)
    elif e[0] in ("kv", "name"):
        out.add(e[1])
    return out


def ev(e, env, assign):
    """cfg(e) on env with the predicates it doesn't fix set by assign ({repr: bool})."""
    kind = e[0]
    if kind == "all":
        return all(ev(a, env, assign) for a in e[1])
    if kind == "any":
        return any(ev(a, env, assign) for a in e[1])
    if kind == "not":
        return len(e[1]) != 1 or not ev(e[1][0], env, assign)
    if kind in ("kv", "name") and e[1] in env:
        return env[e[1]] == e[2] if kind == "kv" else env[e[1]]
    return assign[repr(e)]


def on_mac_vs_linux(e, test):
    """Whether test(on macOS, on Linux) holds for some value of the predicates neither fixes
    (the same value on both: a feature or `test` is the same choice there); too many to try
    counts as yes."""
    names = sorted(unknowns(e, MAC, unknowns(e, LINUX, set())))
    if len(names) > 12:
        return True
    for bits in range(1 << len(names)):
        assign = {n: bool(bits >> i & 1) for i, n in enumerate(names)}
        if test(ev(e, MAC, assign), ev(e, LINUX, assign)):
            return True
    return False


def differs(e):
    return on_mac_vs_linux(e, lambda m, l: m != l)


def mac_only(e):
    """Code under cfg(e) is compiled on macOS and not on Linux, for some value of the unknowns."""
    return on_mac_vs_linux(e, lambda m, l: m and not l)


# --- Rust sources ----------------------------------------------------------------------------

# What `strip_comments` stops at: a comment, a raw string, a string or a char literal. Everything
# between two of them is copied in one slice, not a character at a time (it was most of the
# scan's 80 seconds).
STRIP_STOP = re.compile(r'//|/\*|r#{0,6}"|"|\'')
CHAR_LITERAL = re.compile(r"'(?:\\.[^']*|[^\\'])'")


def strip_comments(src):
    """Blanks comments (keeping newlines, so offsets keep their line numbers); strings stay."""
    out, i, n = [], 0, len(src)
    while True:
        m = STRIP_STOP.search(src, i)
        if not m:
            out.append(src[i:])
            break
        s = m.start()
        tok = m.group()
        if tok[0] == "r" and s and (src[s - 1].isalnum() or src[s - 1] == "_"):
            # The end of an identifier, not a raw string: plain text.
            out.append(src[i:s + 1])
            i = s + 1
            continue
        out.append(src[i:s])
        i = s
        if tok == "//":
            j = src.find("\n", i)
            j = n if j < 0 else j
            out.append(" " * (j - i))
            i = j
        elif tok == "/*":
            depth, j = 1, i + 2
            while j < n and depth:
                if src.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif src.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            out.append(re.sub(r"[^\n]", " ", src[i:j]))
            i = j
        elif tok[0] == "r":
            hashes = tok[1:-1]
            end = src.find('"' + hashes, i + len(tok))
            j = n if end < 0 else end + 1 + len(hashes)
            out.append(src[i:j])
            i = j
        elif tok == '"':
            j = i + 1
            while j < n and src[j] != '"':
                j += 2 if src[j] == "\\" else 1
            out.append(src[i:j + 1])
            i = j + 1
        else:
            m = CHAR_LITERAL.match(src, i, i + 12)
            j = i + (m.end() - i if m else 1)
            out.append(src[i:j])
            i = j
    return "".join(out)


def balanced(text, i, open_ch, close_ch):
    """Index just past the bracket closing the one at text[i]."""
    depth, j = 0, i
    while j < len(text):
        if text[j] == '"':
            j += 1
            while j < len(text) and text[j] != '"':
                j += 2 if text[j] == "\\" else 1
        elif text[j] == open_ch:
            depth += 1
        elif text[j] == close_ch:
            depth -= 1
            if depth == 0:
                return j + 1
        j += 1
    return len(text)


ATTR = re.compile(r"#!?\[")
MOD_DECL = re.compile(r"(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;")
MOD_LINE = re.compile(r"(?m)^[ \t]*((?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;)")
USE_DECL = re.compile(r"(?:pub(?:\([^)]*\))?\s+)?(?:use\b|extern\s+crate\b)")


def attributes(text):
    """Every attribute: (start, end, inner, is_inner, following) where following is the text
    offset of the item the attribute run applies to."""
    attrs = []
    for m in ATTR.finditer(text):
        start = m.start()
        end = balanced(text, m.end() - 1, "[", "]")
        attrs.append([start, end, text[m.end():end - 1].strip(), text[start + 1] == "!", None])
    # The item an attribute applies to starts after the attribute run it belongs to.
    for a in attrs:
        j = a[1]
        while True:
            while j < len(text) and text[j].isspace():
                j += 1
            nxt = [b for b in attrs if b[0] == j and not b[3]]
            if not nxt:
                break
            j = nxt[0][1]
        a[4] = j
    return attrs


# The scans by source text, kept across trees: this tree and the --base one differ in a few files,
# so the second tree's scan is nearly all lookups.
_scans_by_source = {}


def scan_rust(path, text=None):
    """(mod declarations, cfg uses) of one file. A declaration is (name, [cfg exprs], path attr);
    a cfg use is (line, kind, expr) with kind 'file', 'item' or 'expr'."""
    if text is None:
        with open(path, encoding="utf-8", errors="replace") as f:
            source = f.read()
        if source not in _scans_by_source:
            _scans_by_source[source] = scan_rust(path, strip_comments(source))
        return _scans_by_source[source]
    attrs = attributes(text)
    line = lambda off: text.count("\n", 0, off) + 1
    mods, uses = [], []
    # The file's own inner attributes are those before its first item; a #![cfg] further down is
    # inside an inline module or a body, and gates only that.
    file_attrs, j = set(), 0
    while True:
        while j < len(text) and text[j].isspace():
            j += 1
        at = next((a for a in attrs if a[0] == j and a[3]), None)
        if not at:
            break
        file_attrs.add(j)
        j = at[1]
    by_item = {}
    for start, end, inner, is_inner, item in attrs:
        if not is_inner:
            by_item.setdefault(item, []).append(inner)
    for m in MOD_LINE.finditer(text):
        cfgs, p = [], None
        for inner in by_item.get(m.start(1), []):
            if re.match(r"cfg\s*\(", inner):
                cfgs.append(parse_cfg(inner[inner.index("("):]))
            pm = re.match(r'path\s*=\s*"([^"]+)"', inner)
            if pm:
                p = pm.group(1)
        mods.append((m.group(2), cfgs, p))
    for start, end, inner, is_inner, item in attrs:
        head = re.match(r"(cfg_attr|cfg)\s*\(", inner)
        if not head:
            continue
        open_at = inner.index("(")
        body = inner[open_at:balanced(inner, open_at, "(", ")")]
        if head.group(1) == "cfg_attr":
            parts = split_top(body[1:-1])
            if all(re.match(r"(%s)\s*\(" % "|".join(LINT_ATTRS), p.strip()) for p in parts[1:]):
                continue
            uses.append((line(start), "expr", parse_cfg(parts[0])))
        elif is_inner:
            uses.append((line(start), "file" if start in file_attrs else "item", parse_cfg(body)))
        elif MOD_DECL.match(text, item):
            continue  # a gated child module: the module walk handles it
        elif USE_DECL.match(text, item):
            continue  # a gated import changes no behavior by itself
        else:
            uses.append((line(start), "item", parse_cfg(body)))
    for m in re.finditer(r"\bcfg!\s*\(", text):
        o = m.end() - 1
        uses.append((line(m.start()), "expr", parse_cfg(text[o:balanced(text, o, "(", ")")])))
    return mods, uses, text


def split_top(s):
    parts, depth, cur = [], 0, []
    for ch in s:
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth -= 1
        if ch == "," and depth == 0:
            parts.append("".join(cur))
            cur = []
        else:
            cur.append(ch)
    parts.append("".join(cur))
    return [p for p in parts if p.strip()]


# --- the workspace ---------------------------------------------------------------------------

def read(rel):
    with open(os.path.join(ROOT, rel), encoding="utf-8", errors="replace") as f:
        return f.read()


def toml_sections(text):
    """[(header, [lines])] for a Cargo.toml, comments dropped."""
    out, header = [], ""
    out.append((header, []))
    for raw in text.splitlines():
        ln = raw.split("#", 1)[0].strip() if not raw.strip().startswith("[") else raw.strip()
        if ln.startswith("["):
            header = ln.strip("[]").strip()
            out.append((header, []))
        elif ln:
            out[-1][1].append(ln)
    return out


class Crate:
    def __init__(self, dir_):
        self.dir = dir_
        text = read(os.path.join(dir_, "Cargo.toml"))
        self.sections = toml_sections(text)
        self.name = next(re.match(r'name\s*=\s*"([^"]+)"', ln).group(1)
                         for h, lines in self.sections if h == "package" for ln in lines if ln.startswith("name"))
        self.bins = [re.match(r'path\s*=\s*"([^"]+)"', ln).group(1)
                     for h, lines in self.sections if h == "bin" for ln in lines if ln.startswith("path")]

    def deps(self, dev=False):
        """((dependency name, target cfg or None), ...) from the build, normal (and dev) sections.
        Kept per `dev` while the `[workspace.dependencies]` renames it resolves against are the
        same (the other input, `sections`, is fixed when the crate is read); a tuple, so no caller
        can edit it."""
        renames = workspace_packages()
        cache = self.__dict__.setdefault("_deps", {})
        got = cache.get(dev)
        if got is None or got[0] != renames:
            got = cache[dev] = (dict(renames), tuple(self._read_deps(dev)))
        return got[1]

    def _read_deps(self, dev):
        kinds = ("dependencies", "build-dependencies") + (("dev-dependencies",) if dev else ())
        out = []
        for h, lines in self.sections:
            target = None
            m = re.match(r"target\.'?(.+?)'?\.(dependencies|build-dependencies|dev-dependencies)$", h)
            if m:
                target, kind = m.group(1), m.group(2)
            else:
                kind = h
            if kind not in kinds:
                continue
            for ln in lines:
                dm = re.match(r"([A-Za-z0-9_-]+)\s*(?:\.\s*workspace\s*=|=)", ln)
                if dm:
                    out.append((package_of(dm.group(1), ln), target))
        return out


def package_of(key, line):
    """The package a dependency line names: its `package = "..."`, else the root's
    `[workspace.dependencies]` entry's for a `.workspace = true` key, else the key itself (the
    workspace crates are published as `simee-*` under their old keys)."""
    m = re.search(r'\bpackage\s*=\s*"([^"]+)"', line)
    if m:
        return m.group(1)
    if re.match(r"[A-Za-z0-9_-]+\s*\.\s*workspace\s*=|[A-Za-z0-9_-]+\s*=\s*\{[^}]*\bworkspace\s*=\s*true", line):
        return workspace_packages().get(key, key)
    return key


_WORKSPACE_PACKAGES = {}


def workspace_packages():
    """{dependency key: package} for the renamed `[workspace.dependencies]` of the tree at ROOT."""
    if ROOT not in _WORKSPACE_PACKAGES:
        out = _WORKSPACE_PACKAGES[ROOT] = {}
        for h, lines in toml_sections(read("Cargo.toml")):
            if h == "workspace.dependencies":
                for ln in lines:
                    m = re.match(r'([A-Za-z0-9_-]+)\s*=\s*\{[^}]*\bpackage\s*=\s*"([^"]+)"', ln)
                    if m:
                        out[m.group(1)] = m.group(2)
    return _WORKSPACE_PACKAGES[ROOT]


def workspace():
    """{package name: Crate} for the root workspace's members."""
    text = read("Cargo.toml")
    members = re.search(r"members\s*=\s*\[([^\]]*)\]", text).group(1)
    crates = {}
    for pat in re.findall(r'"([^"]+)"', members):
        if pat.endswith("/*"):
            base = pat[:-2]
            dirs = sorted(os.path.join(base, d) for d in os.listdir(os.path.join(ROOT, base)))
        else:
            dirs = [pat]
        for d in dirs:
            if os.path.isfile(os.path.join(ROOT, d, "Cargo.toml")):
                c = Crate(d)
                crates[c.name] = c
    return crates


def walk_files(dir_):
    for base, dirs, files in os.walk(os.path.join(ROOT, dir_)):
        dirs[:] = sorted(d for d in dirs if d not in ("target", ".git", "node_modules"))
        for f in sorted(files):
            yield os.path.relpath(os.path.join(base, f), ROOT)


def roots(crate):
    """(file, kind) for each compilation root: lib, bin, test, example, bench, build."""
    out = []
    d = crate.dir
    for rel, kind in (("src/lib.rs", "lib"), ("src/main.rs", "bin"), ("build.rs", "build")):
        if os.path.isfile(os.path.join(ROOT, d, rel)):
            out.append((os.path.join(d, rel), kind))
    for b in crate.bins:
        p = os.path.join(d, b)
        if (p, "bin") not in out and os.path.isfile(os.path.join(ROOT, p)):
            out.append((p, "bin"))
    for sub, kind in (("src/bin", "bin"), ("tests", "test"), ("examples", "example"), ("benches", "bench")):
        full = os.path.join(ROOT, d, sub)
        if os.path.isdir(full):
            for f in sorted(os.listdir(full)):
                p = os.path.join(d, sub, f)
                if f.endswith(".rs"):
                    out.append((p, kind))
                elif os.path.isfile(os.path.join(ROOT, p, "main.rs")):
                    out.append((os.path.join(p, "main.rs"), kind))
    return out


_scans = {}


def scan(path):
    if path not in _scans:
        _scans[path] = scan_rust(os.path.join(ROOT, path))
    return _scans[path]


def module_tree(root, env, overrides=None, reached=None):
    """{file: compiled?} for every file reachable from root on env. A file is compiled when every
    gate on its way (mod-declaration cfgs, the files' own #![cfg]) holds there. `reached`, when
    given, collects {file: compiled but for its own #![cfg]?}."""
    seen, reach = {}, {} if reached is None else reached

    def visit(path, on, is_dir_owner):
        if path in seen and (reach.get(path) or not on):
            return
        reach[path] = reach.get(path, False) or on
        mods, uses, _ = scan(path)
        if on:
            for _, kind, e in uses:
                if kind == "file" and not present(e, env, overrides):
                    on = False
        seen[path] = on or seen.get(path, False)
        here = os.path.dirname(path)
        own = here if is_dir_owner else os.path.join(here, os.path.splitext(os.path.basename(path))[0])
        for name, cfgs, p in mods:
            child_on = on and all(present(e, env, overrides) for e in cfgs)
            if p:
                cands = [os.path.normpath(os.path.join(here, p))]
            else:
                cands = [os.path.join(own, name + ".rs"), os.path.join(own, name, "mod.rs")]
            for c in cands:
                if os.path.isfile(os.path.join(ROOT, c)):
                    base = os.path.basename(c)
                    visit(c, child_on, base in ("mod.rs", "lib.rs", "main.rs") or bool(p) and base == "mod.rs")
                    break

    visit(root, True, True)
    return seen


def compiled(crate, env, kinds=("lib", "bin", "test", "example", "bench", "build"), overrides=None, own_gate=True):
    """{file: compiled?} over the crate's roots of the given kinds; with own_gate=False, whether
    each file would be compiled were it not for its own #![cfg] (so whether editing only that
    file can change what's compiled)."""
    out = {}
    for root, kind in roots(crate):
        if kind not in kinds:
            continue
        if kind == "build":
            out[root] = True
            continue
        reached = {}
        tree = module_tree(root, env, overrides, reached)
        for f, on in (tree if own_gate else reached).items():
            out[f] = out.get(f, False) or on
    return out


APPLE_SOURCE = re.compile(r"__APPLE__|__MACH__|TARGET_OS_")


def macos_reasons(crate):
    """Why the crate's code can behave differently on macOS: ['file:line why', ...]."""
    reasons = []
    files = compiled(crate, MAC, kinds=("lib", "bin", "test", "build"))
    for f in sorted(files):
        if not files[f]:
            continue
        mods, uses, text = scan(f)
        for ln, kind, e in uses:
            if (kind == "expr" and differs(e)) or (kind in ("item", "file") and mac_only(e)):
                reasons.append("%s:%d cfg" % (f, ln))
                break
        if f.endswith("build.rs") and re.search(r"CARGO_CFG_TARGET_(OS|VENDOR|FAMILY)", text):
            reasons.append("%s target-dependent build script" % f)
        # A macOS-only child module counts as macOS code even when it has no cfg of its own.
        for name, cfgs, p in mods:
            if cfgs and any(mac_only(e) for e in cfgs):
                reasons.append("%s mod %s is macOS-only" % (f, name))
                break
    for h, lines in crate.sections:
        m = re.match(r"target\.'?(.+?)'?\.(dependencies|build-dependencies|dev-dependencies)$", h)
        if not m:
            continue
        t = m.group(1)
        if t.startswith("cfg("):
            if mac_only(parse_cfg(t[3:])):
                reasons.append("%s/Cargo.toml [%s]" % (crate.dir, h))
        elif "apple" in t:
            reasons.append("%s/Cargo.toml [%s]" % (crate.dir, h))
    for f in walk_files(crate.dir):
        ext = os.path.splitext(f)[1]
        if ext in (".m", ".mm", ".swift", ".entitlements"):
            reasons.append("%s Apple source" % f)
        elif ext in (".c", ".h", ".cc", ".cpp"):
            with open(os.path.join(ROOT, f), encoding="utf-8", errors="replace") as fh:
                if APPLE_SOURCE.search(fh.read()):
                    reasons.append("%s __APPLE__" % f)
    return reasons


def arch_crates(crates):
    """The crates whose Linux build depends on the architecture: a cfg in a file compiled on
    Linux, or a target section of its Cargo.toml, names the architecture or a cfg a build script
    sets, or its build script reads the target architecture. An x86_64 run doesn't cover these."""
    arch = lambda e: not predicates(e, set()).isdisjoint(ARCH_KEYS)
    out = set()
    for n, c in crates.items():
        for h, _ in c.sections:
            m = re.match(r"target\.'?(.+?)'?\.(dependencies|build-dependencies|dev-dependencies)$", h)
            if m and (not m.group(1).startswith("cfg(") or arch(parse_cfg(m.group(1)[3:]))):
                out.add(n)
        for f, on in compiled(c, LINUX_ANY).items():
            if not on:
                continue
            mods, uses, text = scan(f)
            if (any(arch(e) for _, _, e in uses) or any(arch(e) for _, cfgs, _ in mods for e in cfgs)
                    or f.endswith("build.rs") and "CARGO_CFG_TARGET_ARCH" in text):
                out.add(n)
    return out


def read_list():
    """{crate: comment} from .config/macos-tests.txt."""
    out = {}
    for raw in read(LIST).splitlines():
        body, _, comment = raw.partition("#")
        name = body.strip()
        if name:
            out[name] = comment.strip()
    return out


def macos_crates(crates):
    """{crate: reasons} for every crate the macOS job tests: those with macOS-specific code of
    their own, and those that build on macOS and depend (normal or dev, directly or through
    another such crate) on one: a dependency's macOS behavior reaches them at run time without a
    cfg of theirs (simee's socket paths, sim-mcp through sim-api)."""
    derived = {n: macos_reasons(c) for n, c in crates.items()}
    derived = {n: r for n, r in derived.items() if r}
    builds = {n: any(on for f, on in compiled(c, MAC, kinds=("lib", "bin", "test")).items())
              for n, c in crates.items()}
    grew = True
    while grew:
        grew = False
        for n, c in sorted(crates.items()):
            if n in derived or not builds[n]:
                continue
            via = sorted({d for d, _ in c.deps(dev=True) if d in derived})
            if via:
                derived[n] = ["depends on %s" % ", ".join(via)]
                grew = True
    return derived


# --- The macOS test filter -----------------------------------------------------------------------

# The crates that are the macOS service or hypervisor boundary: Linux builds a stub or less of them
# and their tests run against the real thing only on the Mac, so every test of them runs there.
MAC_ONLY_CRATES = ("simee-coresim", "simee-emu-hvf", "simee-audio", "simee-emu-gfxstream")


def cmd_mac_only_dirs():
    """The directories of MAC_ONLY_CRATES, one per line: what only a Mac can tell apart from Linux
    (scripts/ci/mac-pr-scope.sh starts `lint-test` on a pull request for a change in one)."""
    crates = workspace()
    for n in MAC_ONLY_CRATES:
        if n not in crates:
            print("ci-scope: mac-only-dirs: no crate %s in the workspace" % n, file=sys.stderr)
            return 1
        print(crates[n].dir)
    return 0


def module_paths(root, env):
    """{file: module path (a tuple of names)} for every file the module walk reaches from root on
    env, whether or not its gates hold (a `#[path]` file takes its declaration's name)."""
    out = {}

    def visit(path, mod, is_dir_owner):
        if path in out:
            return
        out[path] = mod
        here = os.path.dirname(path)
        own = here if is_dir_owner else os.path.join(here, os.path.splitext(os.path.basename(path))[0])
        for name, cfgs, p in scan(path)[0]:
            if not all(present(e, env) for e in cfgs):
                continue
            cands = ([os.path.normpath(os.path.join(here, p))] if p
                     else [os.path.join(own, name + ".rs"), os.path.join(own, name, "mod.rs")])
            for c in cands:
                if os.path.isfile(os.path.join(ROOT, c)):
                    visit(c, mod + (name,), os.path.basename(c) == "mod.rs")
                    break

    visit(root, (), True)
    return out


def file_differs(f, on_linux):
    """Why a file compiled on macOS can behave differently there (or None): it isn't compiled on
    Linux, or one of its cfgs differs between the two (macos_reasons's test, per file)."""
    if not on_linux:
        return "compiles only on macOS"
    for ln, kind, e in scan(f)[1]:
        if (kind == "expr" and differs(e)) or (kind in ("item", "file") and mac_only(e)):
            return "cfg at line %d" % ln
    return None


# A crate whose per-platform modules were split into a crate below it (#2633): its cfg-neutral tests
# still reach either side through the calls it makes, so it keeps the dispatch point.
DISPATCHES_THROUGH = {"simee-api": "simee-api-engine"}


def dispatch_point(crate):
    """Why every test of the crate runs on macOS (or None): a module declared once per platform
    (`#[cfg(macos)] mod ios;` and `#[cfg(not(macos))] #[path = "ios_unavailable.rs"] mod ios;`) is a
    dispatch point, so a cfg-neutral test anywhere in the crate may reach either side."""
    below = DISPATCHES_THROUGH.get(crate.name)
    if below:
        return "calls %s's modules declared once per platform" % below
    for root, kind in roots(crate):
        if kind not in ("lib", "bin"):
            continue
        for f, on in sorted(module_tree(root, MAC).items()):
            names = {}
            for name, cfgs, _ in scan(f)[0] if on else ():
                names.setdefault(name, []).append(cfgs)
            for name, decls in names.items():
                if len(decls) > 1 and any(differs(e) for cfgs in decls for e in cfgs):
                    return "%s declares mod %s once per platform" % (f, name)
    return None


def mac_selection(crate):
    """(whole-crate reason or None, [(binary kind, module path or None, file, reason, root)]) for one
    crate: what of its tests the macOS run keeps. A module path None keeps the whole binary."""
    lib = os.path.join(crate.dir, "src/lib.rs")
    on_mac = compiled(crate, MAC, kinds=("lib", "bin"))
    on_lin = compiled(crate, LINUX, kinds=("lib", "bin"))
    if on_mac.get(lib) and not on_lin.get(lib):
        return "macOS-only crate", []
    why = dispatch_point(crate)
    if why:
        return why, []
    if not macos_reasons(crate):
        return "in the tests set only through a dependency with macOS code", []
    if crate.name in MAC_ONLY_CRATES:
        return "a macOS-only crate (MAC_ONLY_CRATES)", []
    for f in walk_files(crate.dir):
        if os.path.splitext(f)[1] in (".m", ".mm", ".swift"):
            return "carries Apple source %s" % f, []
    out = []
    for root, kind in roots(crate):
        if kind not in ("lib", "bin", "test"):
            continue
        paths = module_paths(root, MAC)
        mac_tree, lin_tree = module_tree(root, MAC), module_tree(root, LINUX)
        for f, mod in sorted(paths.items()):
            if not mac_tree.get(f):
                continue
            why = file_differs(f, lin_tree.get(f))
            if why:
                # A test target or a bin is kept whole; a lib by the module's own path.
                out.append((kind, mod if kind == "lib" and mod else None, f, why, root))
    return None, out


def test_binary_id(crate, root, kind):
    stem = os.path.splitext(os.path.basename(root))[0]
    if kind == "test":
        d = os.path.basename(os.path.dirname(root))
        return "%s::%s" % (crate.name, d if stem == "main" else stem)
    return crate.name


def mac_filter(crates, names):
    """(nextest filterset, {crate: why}) keeping, within the named crates, the tests that can
    behave differently on macOS: the whole of a crate that is macOS-only (or has a dispatch point
    or a build/Apple/dependency reason), the tests under a differing module of the others, every
    test of an integration binary or a bin with a differing file."""
    terms, why = [], {}
    for n in sorted(names):
        c = crates[n]
        whole, picks = mac_selection(c)
        if whole:
            terms.append("package(=%s)" % n)
            why[n] = "all: " + whole
            continue
        if not picks:  # nothing to select: never select no tests for a crate that is in the set
            terms.append("package(=%s)" % n)
            why[n] = "all: no module of its own differs, so nothing narrower is known"
            continue
        mods, binaries = set(), set()
        for kind, mod, f, r, root in picks:
            if kind == "lib" and mod:
                mods.add("::".join(mod))
            elif kind == "lib":
                binaries.add("binary_id(=%s)" % n)
            elif kind == "bin":
                binaries.add("binary_id(/^%s::bin\\//)" % re.escape(n))
            else:
                binaries.add("binary_id(=%s)" % test_binary_id(c, root, "test"))
        if mods and "binary_id(=%s)" % n not in binaries:
            terms.append("(binary_id(=%s) & test(/^(?:%s)(?:::|$)/))" % (n, "|".join(sorted(mods))))
        terms.extend(sorted(binaries))
        why[n] = "%d file(s)" % len(picks)
    return " | ".join(terms) or "none()", why


def cmd_mac_filter(args):
    crates = workspace()
    explain = "--explain" in args
    names = [a for a in args if not a.startswith("--")] or sorted(
        n for n in read_list() if n in crates and n != "simee-whep-tests")
    try:
        filt, why = mac_filter(crates, names)
    except (OSError, ValueError, KeyError, StopIteration) as err:
        print("ci-scope: mac-filter: %s: no filter" % err, file=sys.stderr)
        return 1
    if explain:
        for n, w in sorted(why.items()):
            print("%-22s %s" % (n, w), file=sys.stderr)
    print(filt)
    return 0


def cmd_macos_crates():
    for name, r in sorted(macos_crates(workspace()).items()):
        print("%-14s %s%s" % (name, r[0], " (+%d)" % (len(r) - 1) if len(r) > 1 else ""))
    return 0


def cmd_check():
    crates = workspace()
    listed = read_list()
    found = macos_crates(crates)
    derived = {n: found.get(n, []) for n in crates}
    errors = []
    for n in sorted(listed):
        if n not in crates:
            errors.append("%s names %s, which is not a workspace package" % (LIST, n))
        elif not derived[n] and not listed[n]:
            errors.append("%s: %s has no macOS-specific code; drop it, or say why it stays in a comment" % (LIST, n))
    for n in sorted(derived):
        if derived[n] and n not in listed:
            errors.append("%s: %s can behave differently on macOS (%s) but the macOS job doesn't test it: add it"
                          % (LIST, n, "; ".join(derived[n][:3])))
    ci = read(".github/workflows/ci.yml")
    for k in JOBS + (TESTS,):
        if "%s: ${{ steps.scope.outputs.%s }}" % (k, k) not in ci:
            errors.append(".github/workflows/ci.yml: the `runner-scope` job doesn't pass on the `%s` output" % k)
    # The merge queue: ci-ok is the required check, so a merge group must run CI, scoped by the
    # group's own range (`range`), not by everything or by nothing.
    if not re.search(r"(?m)^  merge_group:", ci):
        errors.append(".github/workflows/ci.yml: no `merge_group:` trigger, so the merge queue never gets its `ci-ok`")
    if "python3 \"$scope_py\" range" not in read("scripts/ci/job-scope.sh"):
        errors.append("scripts/ci/job-scope.sh, the first step of every scoped job, doesn't scope by `scripts/ci-scope.py range`")
    # A renamed crate would leave its gate with nothing to match, and its job never running.
    for name, user in ((KVM_CRATE, ".github/workflows/post-merge-kvm-x86.yml"), (ARM64_SMOKE_CRATE, "scripts/kvm-smoke.sh")):
        if name not in crates or "-p %s " % name not in read(user):
            errors.append("%s doesn't build `-p %s`, the crate scripts/ci-scope.py scopes its KVM job by: name the "
                          "crate it builds there" % (user, name))
    sw_errors, sw_crates = x86_boot_errors(crates)
    errors += sw_errors
    errors += build_cfg_errors(crates)
    profile_errors, local = desktop_profile_errors(crates)
    errors += profile_errors
    errors += desktop_smoke_errors(crates, local, read(DESKTOP_SMOKE))
    errors += push_path_errors(PLAYER_YML, "the web player", crates, player_deps(crates), read(PLAYER_YML))
    # `changes` runs every job when a name a job uses points at no file (or an include can't be
    # read); every pull request ran everything that way from late November to 2026-12-08, so
    # it fails here.
    need, _ = tree_scopes([])
    errors += ["`changes` can't resolve a name a job uses, so it runs every job on every change: %s"
               % u[len("(unresolved: "):-1] for u in need["lint"]]
    for e in errors:
        print("ci-scope: " + e, file=sys.stderr)
    if not errors:
        print("ci-scope: %s matches the %d crates that can behave differently on macOS" % (LIST, sum(1 for v in derived.values() if v)))
        print("ci-scope: %s's push paths take every file its build of %d crates reads on Linux"
              % (X86_BOOT, len(sw_crates)))
        print("ci-scope: %s's ci profile builds its %d path dependencies at opt-level 0" % (DESKTOP, len(local)))
    return 1 if errors else 0


def build_cfg_errors(crates):
    """Each cfg a build script declares that BUILD_CFGS doesn't give a value on both targets."""
    errors = []
    for c in sorted(crates.values(), key=lambda c: c.dir):
        rel = os.path.join(c.dir, "build.rs")
        if not os.path.isfile(os.path.join(ROOT, rel)):
            continue
        for names in re.findall(r"rustc-check-cfg=cfg\(([^)]*)\)", read(rel)):
            for n in re.findall(r"[A-Za-z_][A-Za-z0-9_]*", names):
                if n not in BUILD_CFGS:
                    errors.append("%s declares cfg %s: add it to BUILD_CFGS in scripts/ci-scope.py with its value "
                                  "on aarch64 macOS and x86_64 Linux" % (rel, n))
    return errors


# --- Linux x86 boot's push paths ------------------------------------------------------------

X86_BOOT = ".github/workflows/linux-x86-boot.yml"
# Files outside the crates that change what Linux x86 boot builds or how.
X86_BOOT_ALWAYS = ("Cargo.lock", "Cargo.toml", "rust-toolchain.toml", ".cargo", ".github/actions/rust-toolchain", X86_BOOT)
INCLUDE = re.compile(r'\binclude_(?:str|bytes)!\s*\(\s*("(?:[^"\\]|\\.)*"\s*\))?')


def glob_re(pattern):
    """A GitHub paths-filter pattern as a regex: `*` stays within a directory, `**` doesn't."""
    out, i = "", 0
    while i < len(pattern):
        if pattern.startswith("**/", i):
            out, i = out + "(?:.*/)?", i + 3
        elif pattern.startswith("**", i):
            out, i = out + ".*", i + 2
        elif pattern[i] == "*":
            out, i = out + "[^/]*", i + 1
        elif pattern[i] == "?":
            out, i = out + "[^/]", i + 1
        else:
            out, i = out + re.escape(pattern[i]), i + 1
    return re.compile("^" + out + "$")


def filter_runs(patterns, path):
    """Whether a paths filter takes path: the last pattern that matches wins, `!` excludes.
    The patterns and git name files with `/`, so a path joined by Windows's `os.path` does too."""
    path = path.replace(os.sep, "/")
    hit = False
    for pat in patterns:
        if glob_re(pat.lstrip("!")).match(path):
            hit = not pat.startswith("!")
    return hit


def x86_boot_filter(text):
    """(push paths, packages its `cargo build -p` builds) from linux-x86-boot.yml. Its pull
    request filter is narrower on purpose (docs/development.md "What runs after a merge")."""
    lines = text.splitlines()
    at = next(i for i, ln in enumerate(lines) if re.match(r"\s+push:\s*$", ln))
    if re.match(r"\s+branches:", lines[at + 1]):
        at += 1
    if not re.match(r"\s+paths:\s*$", lines[at + 1]):
        raise ValueError("%s: push has no paths list" % X86_BOOT)
    patterns = []
    for ln in lines[at + 2:]:
        m = re.match(r'\s+-\s+"([^"]+)"\s*(?:#.*)?$', ln)
        if m:
            patterns.append(m.group(1))
        elif ln.strip() and not ln.strip().startswith("#"):
            break
    builds = re.findall(r"^\s*(?:(?:-\s+)?run:\s+)?cargo build\b(.*)$", text, re.M)
    packages = sorted({p for b in builds for p in re.findall(r"-p\s+(\S+)", b)})
    if not patterns or not packages:
        raise ValueError("%s: can't read its push paths or its cargo build line" % X86_BOOT)
    return patterns, packages


def linux_closure(packages):
    """The workspace packages `cargo build -p <packages>` compiles on x86_64 Linux, from
    `cargo metadata` (path dependencies, normal and build, whose target holds on Linux)."""
    out = subprocess.run(["cargo", "metadata", "--no-deps", "--format-version", "1", "--offline"], cwd=ROOT,
                         check=True, stdout=subprocess.PIPE).stdout
    pkgs = {p["name"]: p for p in json.loads(out.decode())["packages"]}
    seen, todo = set(), list(packages)
    while todo:
        n = todo.pop()
        if n in seen:
            continue
        if n not in pkgs:
            raise ValueError("%s builds %s, which is not a workspace package" % (X86_BOOT, n))
        seen.add(n)
        for d in pkgs[n]["dependencies"]:
            t = d.get("target")
            if not d.get("path") or d.get("kind") == "dev":
                continue
            if t and not (present(parse_cfg(t[3:]), LINUX) if t.startswith("cfg(") else "linux" in t):
                continue
            todo.append(d["name"])
    return seen


_gated = {}


def gated_spans(text, env, overrides=None):
    """((start, end), ...) of the items whose #[cfg] is surely off on env. Kept per text, env and
    overrides by value (nothing else it reads varies), so a changed file or target is a new key;
    a tuple, so no caller can edit it."""
    key = (text, frozenset(env.items()), frozenset((overrides or {}).items()))
    if key not in _gated:
        _gated[key] = tuple(_gated_spans(text, env, overrides))
    return _gated[key]


def _gated_spans(text, env, overrides):
    spans = []
    for start, end, inner, is_inner, item in attributes(text):
        if is_inner or not re.match(r"cfg\s*\(", inner):
            continue
        o = inner.index("(")
        if present(parse_cfg(inner[o:balanced(inner, o, "(", ")")]), env, overrides):
            continue
        brace, semi = text.find("{", item), text.find(";", item)
        spans.append((item, semi if brace < 0 or 0 <= semi < brace else balanced(text, brace, "{", "}")))
    return spans


_included = {}


def includes(f, env, overrides=None):
    """((path or None, line), ...) for what f's include_str!/include_bytes! read on env outside the
    items gated off there; None is a path ci-scope can't read (not a string literal). Kept per
    path, text, env and overrides by value (the path names the files read, the text is what it
    holds now); a tuple, so no caller can edit it."""
    text = scan(f)[2]
    key = (f, text, frozenset(env.items()), frozenset((overrides or {}).items()))
    if key not in _included:
        _included[key] = tuple(_includes(f, text, env, overrides))
    return _included[key]


def _includes(f, text, env, overrides):
    if "include_" not in text:
        return []  # a plain substring search is far quicker than INCLUDE's leading \b
    spans = None
    out = []
    for m in INCLUDE.finditer(text):
        spans = gated_spans(text, env, overrides) if spans is None else spans
        if any(a <= m.start() < b for a, b in spans):
            continue
        lit = m.group(1).rstrip(")").strip()[1:-1] if m.group(1) else None
        out.append((os.path.normpath(os.path.join(os.path.dirname(f), lit)) if lit else None,
                    text.count("\n", 0, m.start()) + 1))
    return out


def x86_boot_inputs(crates, names):
    """Every file whose change can change what Linux x86 boot builds: the toolchain and lockfile,
    each built crate's Cargo.toml and build script, every .rs file its Linux build reaches (one
    gated off only by its own #![cfg] counts: editing it alone can turn it on), and what those
    files include_str!/include_bytes! outside their tests."""
    out = set()
    for f in X86_BOOT_ALWAYS:
        out |= set(walk_files(f)) if os.path.isdir(os.path.join(ROOT, f)) else {f}
    build = dict(kinds=("lib", "bin", "build"), overrides={"test": False})
    for n in sorted(names):
        c = crates[n]
        out.add(os.path.join(c.dir, "Cargo.toml"))
        out |= {f for f, on in compiled(c, LINUX, own_gate=False, **build).items() if on}
        for f, on in compiled(c, LINUX, **build).items():
            if not on or not f.endswith(".rs"):
                continue
            for p, ln in includes(f, LINUX, {"test": False}):
                if not p:
                    raise ValueError("%s:%d includes a path ci-scope can't read" % (f, ln))
                out.add(p)
    return {f.replace(os.sep, "/") for f in out}


def x86_boot_errors(crates):
    """(errors, built crates): linux-x86-boot.yml's push paths must take every file its
    build reads on Linux, and name no crate it doesn't build."""
    patterns, packages = x86_boot_filter(read(X86_BOOT))
    names = linux_closure(packages)
    errors = []
    for f in sorted(x86_boot_inputs(crates, names)):
        if not filter_runs(patterns, f):
            errors.append("%s: a merge changing %s skips Linux x86 boot, but `cargo build -p %s` builds it on "
                          "Linux: include it (or narrow the exclusion that drops it)" % (X86_BOOT, f, " -p ".join(packages)))
    dirs = {c.dir: n for n, c in crates.items()}
    for pat in patterns:
        m = re.match(r"((?:apps|crates)/[^/*]+)/\*\*$", pat)
        if m and m.group(1) in dirs and dirs[m.group(1)] not in names:
            errors.append("%s: push paths name %s, which its build doesn't compile on Linux: drop it" % (X86_BOOT, pat))
    return errors, names


# --- what a change list needs ----------------------------------------------------------------

def closure(crates, start, dev=False):
    """Workspace packages start depends on (normal and build deps, any target), start included."""
    seen, todo = set(), [start]
    while todo:
        n = todo.pop()
        if n in seen or n not in crates:
            continue
        seen.add(n)
        todo.extend(d for d, _ in crates[n].deps(dev=dev))
    return seen


def desktop_deps(crates):
    """The workspace crates the desktop builds: its path dependencies, those of the 3D scene in player/scene, and theirs."""
    names = scene_deps(crates) if draws_scene() else set()
    for h, lines in toml_sections(read("desktop/Cargo.toml")):
        if h in ("dependencies", "build-dependencies") or re.match(r"target\..*\.dependencies$", h):
            for ln in lines:
                m = re.match(r'([A-Za-z0-9_-]+)\s*=\s*\{[^}]*path\s*=', ln)
                if m:
                    names.add(package_of(m.group(1), ln))
    out = set()
    for n in names:
        out |= closure(crates, n)
    return out


SCENE = "player/scene/Cargo.toml"
# What the scene's own lints and tests, beside the desktop's in CI, read outside player/scene.
SCENE_SHARED = ("player/Cargo.toml", "player/Cargo.lock", "player/.config/nextest.toml")


def draws_scene():
    """Whether the desktop draws with the scene crate of the player's workspace (#6293)."""
    return re.search(r'^simee-scene\s*=\s*\{[^}]*path\s*=\s*"\.\./player/scene"', read(DESKTOP), re.M) is not None


def scene_deps(crates):
    """The workspace crates player/scene names, through its workspace's `[workspace.dependencies]`."""
    by_dir = {c.dir: n for n, c in crates.items()}
    shared = {}
    for h, lines in toml_sections(read("player/Cargo.toml")):
        if h == "workspace.dependencies":
            for ln in lines:
                m = re.match(r'([A-Za-z0-9_-]+)\s*=\s*\{[^}]*path\s*=\s*"([^"]+)"', ln)
                if m:
                    shared[m.group(1)] = by_dir.get(os.path.normpath(os.path.join("player", m.group(2))))
    out = set()
    for h, lines in toml_sections(read(SCENE)):
        if re.search(r"^(target\..*\.)?(build-)?dependencies$", h):
            out |= {shared.get(m.group(1)) for m in (re.match(r"([A-Za-z0-9_-]+)", ln) for ln in lines) if m}
    return out - {None}


def player_deps(crates):
    """The workspace crates the web player builds: those its workspace's manifest and its crates' own name by path,
    in any dependency table, and theirs."""
    by_dir = {c.dir: n for n, c in crates.items()}
    manifests = ["player/Cargo.toml"] + sorted(f for f in walk_files("player") if re.fullmatch(r"player/[^/]+/Cargo\.toml", f))
    out = set()
    for f in manifests:
        for h, lines in toml_sections(read(f)):
            if not re.search(r"(^|\.)(dev-|build-)?dependencies($|\.)", h):
                continue
            for ln in lines:
                for path in re.findall(r'\bpath\s*=\s*"([^"]+)"', ln):
                    name = by_dir.get(os.path.normpath(os.path.join(os.path.dirname(f), path)))
                    if name:
                        out |= closure(crates, name)
    return out


DESKTOP = "desktop/Cargo.toml"
PLAYER_YML = ".github/workflows/player.yml"


def desktop_profile_errors(crates):
    """The desktop's `ci` profile names every workspace crate it builds as a path dependency, and
    nothing else, at opt-level 0: one it misses builds at `dev`'s opt-level 2 in CI, and one it
    names that the desktop doesn't build makes cargo warn (#213)."""
    local = desktop_deps(crates)
    named = {}
    for h, lines in toml_sections(read(DESKTOP)):
        m = re.match(r'profile\.ci\.package\."?([A-Za-z0-9_-]+)"?$', h)
        if m:
            named[m.group(1)] = any(re.match(r"opt-level\s*=\s*0$", ln) for ln in lines)
    if draws_scene():
        local = local | {"simee-scene"}
    errors = []
    for n in sorted(local - set(named)):
        errors.append("%s: the desktop builds %s; add [profile.ci.package.%s] with opt-level = 0" % (DESKTOP, n, n))
    for n in sorted(set(named) - local):
        errors.append("%s: [profile.ci.package.%s] names a package the desktop doesn't build from this workspace" % (DESKTOP, n))
    for n in sorted(k for k, zero in named.items() if not zero and k in local):
        errors.append("%s: [profile.ci.package.%s] should set opt-level = 0" % (DESKTOP, n))
    return errors, local - {"simee-scene"}


DESKTOP_SMOKE = ".github/workflows/windows-desktop-smoke.yml"


def desktop_smoke_errors(crates, local, text):
    """The desktop's Windows smoke run starts for a push that changes any workspace crate the desktop builds: each
    of `local` (desktop_deps) is in its push paths, and the scene's files are. A path of a crate that is gone fails too."""
    push = text.split("\n  pull_request:", 1)[0]
    scene = ["player/Cargo.toml", "player/scene/**"] if draws_scene() else []
    return push_path_errors(DESKTOP_SMOKE, "the desktop", crates, local, text) + [
        "%s: the desktop draws with player/scene; add %s to the push paths" % (DESKTOP_SMOKE, p)
        for p in scene if '      - "%s"\n' % p not in push]


def push_path_errors(workflow, who, crates, local, text):
    """`local`, the workspace crates `who` builds, against the crates `workflow`'s push paths name."""
    push = text.split("\n  pull_request:", 1)[0]
    listed = set(re.findall(r'^ +- "crates/([A-Za-z0-9_-]+)/\*\*"$', push, re.M))
    needed = {os.path.basename(crates[n].dir) for n in local}
    errors = ["%s: %s builds crates/%s; add it to the push paths" % (workflow, who, d) for d in sorted(needed - listed)]
    dirs = {os.path.basename(c.dir) for c in crates.values()}
    return errors + ["%s: the push paths name crates/%s, which doesn't exist" % (workflow, d) for d in sorted(listed - dirs)]


REFERENCED = re.compile(r'"(?:\.\./)*((?:docs|scripts)/[A-Za-z0-9_./-]+)"')

# The Bazel build's files (docs/bazel.md): its own workflow, bazel.yml, reads them; no ci.yml job does.
BAZEL = re.compile(r"(^|/)(BUILD\.bazel|MODULE\.bazel(\.lock)?|\.bazelrc|\.bazelversion|\.bazelignore|user\.bazelrc)$|^bazel/")
# Paths no job here reads: docs, the rest of .github (other workflows, templates, configs: only
# its actions and this workflow run here, and the linters that read them all run on every
# change), the website and the web player (each its own workspace and workflow, website.yml and player.yml), tear/ (no pull request job
# builds it: the models run nightly, `checks` runs its fmt and lockfile), local tooling, the script
# and docs linters' configs, and scripts nothing below names.
NONE = re.compile(r"^(docs/|website/|player/|\.github/(?!actions/|workflows/ci\.yml$)|\.githooks/|\.local/|LICENSE$|\.gitignore$"
                  r"|Makefile$|bacon\.toml$|rustfmt\.toml$|\.editorconfig$|\.shellcheckrc$|\.yamllint\.yml$"
                  r"|lychee\.toml$|_typos\.toml$|ondevice/|tear/)|\.md$|^scripts/|" + BAZEL.pattern)
# Scripts only the `checks` job (the linters) runs: it runs on every change, so they reach no scoped job.
LINT_ONLY = {"scripts/lint.sh"}
# The on-device builds (#2453): ci.yml names the script, but only the `ondevice` scope reads it.
# Bazel builds both halves (docs/bazel.md "On-device iOS", "On-device Android"): their rules, the
# module file, the Android Maven pin script, the flags they share with the Rust pilot and the root
# package (which serves ondevice's shared test data) are inputs too, and so are the prototype contract
# and corpus, which ondevice/ links to (#4056).
ONDEVICE = re.compile(r"^(ondevice/|scripts/ondevice-build\.sh$|scripts/ondevice-bazel-pin\.py$|bazel/"
                      r"|crates/sim-prototype/(?:contract|testdata/prototype-spec)/"
                      r"|scripts/ondevice-test-failures\.py$"
                      r"|MODULE\.bazel$|BUILD\.bazel$|\.bazelrc$|\.bazelversion$|\.bazelignore$)")
# host_app's end-to-end tests (#4487, scripts/ci/host-app.sh), the job `host-app`, which builds the
# Playground they start: the method, what it runs on host ART and the pins of what it downloads.
HOST_APP = re.compile(r"^(crates/emu-(?:hostart|elfload|elfmath)/|crates/sim-netshape/native/netshape(?:_host)?\.c$|crates/emu-sdk/src/(?:hostart|pinned)\.rs$"
                      r"|crates/sim-(?:core|api)/src/host_(?:app|art|test)(?:_tests)?\.rs$|apps/simee/src/host_app_cli\.rs$"
                      r"|apps/simee/tests/e2e_host_app\.rs$|scripts/ci/host-app\.sh$|ondevice/android/playground/)")
CI_YML = ".github/workflows/ci.yml"
EVERYTHING = re.compile(r"^(\.github/workflows/ci\.yml|\.github/actions/|\.cargo/|rust-toolchain\.toml$|Cargo\.toml$"
                        r"|scripts/ci-scope\.py$)")

# ci.yml edits scope by top-level job block. These jobs run on Linux and read only the scopes
# listed: an edit confined to them sets those scopes, not the macOS ones. Anything else (the
# preamble before `jobs:`: triggers, env, permissions; `runner-scope`, `mac-route`, `lint-test`,
# `ci-ok`; the desktop, ondevice and mac-* jobs whose scopes also start `lint-test`; a job
# this table doesn't know) scopes everything, as does a YAML anchor or alias in a changed block.
LINUX_BLOCKS = {"linux-lint": {"linux"}, "linux": {"linux"}, "linux-host": {"linux"}, "linux-tls-off": {"linux"}, "linux-coverage": {"linux"},
                "kvm-arm64-smoke": {"arm64"}, "checks": set(),
                # They run on pushes, the nightly run and manual runs only, which scope everything.
                "cache-usage": set(), "lint-intel": set(), "emu-release": set()}
CI_JOB = re.compile(r"^  ([\w-]+):\s*(?:#.*)?$")
YAML_ALIAS = re.compile(r"(?:^|[\s\[{,])[&*][A-Za-z_][\w-]*|<<:")


def ci_blocks(text):
    """{block: text} for a ci.yml: "" is everything before `jobs:`, then one entry per top-level
    job, the comment lines above it included."""
    blocks, name, buf, pending, in_jobs = {}, "", [], [], False
    for line in text.splitlines():
        if not in_jobs:
            buf.append(line)
            in_jobs = line.rstrip() == "jobs:"
            continue
        m = CI_JOB.match(line)
        if m:
            blocks[name] = "\n".join(buf)
            name, buf, pending = m.group(1), pending + [line], []
        elif line.strip() == "" or line.lstrip().startswith("#") and line.startswith("  #"):
            pending.append(line)
        else:
            buf += pending + [line]
            pending = []
    blocks[name] = "\n".join(buf + pending)
    return blocks


def ci_yml_scopes(trees):
    """The scopes an edit to ci.yml needs, from its job blocks that differ between the head tree
    (trees[0]) and each other tree; None when it scopes everything."""
    if len(trees) < 2:
        return None
    try:
        texts = [open(os.path.join(t, CI_YML), encoding="utf-8").read() for t in trees]
    except OSError:
        return None
    head, out = ci_blocks(texts[0]), set()
    for text in texts[1:]:
        base = ci_blocks(text)
        for name in set(head) | set(base):
            if head.get(name) == base.get(name):
                continue
            if name not in LINUX_BLOCKS or YAML_ALIAS.search((head.get(name) or "") + (base.get(name) or "")):
                return None
            out |= LINUX_BLOCKS[name]
    return out

# What runs scripts in these jobs: the workflow and its actions (every job), and cargo's config
# (its runner, scripts/sign-run.sh, runs the macOS tests and the desktop's).
SCRIPT_USERS = ((".github/workflows/ci.yml", {"lint", "desktop", "emu", "kvm", "arm64", "linux"}),
                (".github/actions", {"lint", "desktop", "emu", "kvm", "arm64", "linux"}), (".cargo/config.toml", {"lint", "desktop"}))
SCRIPT_REF = re.compile(r"(?<![\w./-])scripts/[\w.-]+(?:/[\w.-]+)*")
SHELL = re.compile(r"#!\s*/\S*(sh|bash)\b|#!\s*/usr/bin/env\s+(sh|bash)\b")
# A shell variable holding the script's own directory (sign-run.sh's `here="$(cd "$(dirname "$0")" && pwd)"`),
# not one that steps out of it (`repo=$(cd "$(dirname "$0")/.." && pwd)`: `$repo/target` is a build
# output, not a file the script needs beside it).
HERE = re.compile(r"(?m)^\s*(?:local\s+|readonly\s+)?(\w+)=.*\bdirname\b\s+\"?\$\{?0\}?\"?\)(?!/\.\.)")


def script_scopes(rust_refs, linux_refs=None):
    """({scripts/<file>: jobs}, [unresolved]) for the scripts a job runs: those the workflow, its
    actions or cargo's config name, those the tests name (rust_refs on macOS, linux_refs on
    Linux), and those a used script names in turn (sign-run.sh's hypervisor.entitlements). A
    name that points at no file in this tree is unresolved."""
    scripts = [f for f in walk_files("scripts") if os.path.isfile(os.path.join(ROOT, f))]
    words = {}

    def named(text, f):
        """Whether text names f's file name as a whole word (not inside a longer name or path)."""
        base = os.path.basename(f)
        if not re.fullmatch(r"[\w.-]+", base):
            return re.search(r"(?<![\w.-])%s(?![\w.-])" % re.escape(base), text)
        # The name is one whole run of word characters, dots and dashes in the text: look it up in
        # the text's runs (made once) rather than scanning the text again for every script.
        if text not in words:
            words[text] = set(re.findall(r"[\w.-]+", text))
        return base in words[text]
    exists = lambda f: os.path.lexists(os.path.join(ROOT, f))
    out, unresolved = {}, []
    for user, jobs in SCRIPT_USERS:
        users = walk_files(user) if os.path.isdir(os.path.join(ROOT, user)) else [user]
        for u in users:
            if not os.path.isfile(os.path.join(ROOT, u)):
                continue
            for m in SCRIPT_REF.finditer(read(u)):
                ref = m.group(0).rstrip(".")
                if ref in LINT_ONLY or ONDEVICE.match(ref) or HOST_APP.match(ref):
                    continue
                if exists(ref):
                    out.setdefault(ref, set()).update(jobs)
                else:
                    unresolved.append("%s names %s" % (u, ref))
    for refs, job in ((rust_refs, "lint"), (linux_refs or {}, "linux")):
        for f in sorted(refs):
            if f.startswith("scripts/"):
                if exists(f):
                    out.setdefault(f, set()).add(job)
                else:
                    unresolved.append("%s names %s" % (sorted(refs[f])[0], f))
    shell = lambda f: os.path.isfile(os.path.join(ROOT, f)) and SHELL.match(read(f))
    grew = True
    while grew:
        grew = False
        for user in sorted(out):
            if not shell(user):
                continue  # only shell scripts run what they name; this one merely mentions some
            text = read(user)
            for f in scripts:
                if f != user and not HOST_APP.match(f) and named(text, f) and not out[user] <= out.get(f, set()):
                    out.setdefault(f, set()).update(out[user])
                    grew = True
    # What a used script runs from its own directory has to be there.
    for user in sorted(out):
        if not shell(user):
            continue
        text = read(user)
        for var in sorted(set(HERE.findall(text))):
            for m in re.finditer(r"\$\{?%s\}?/([\w.-]+)" % var, text):
                ref = os.path.normpath(os.path.join(os.path.dirname(user), m.group(1)))
                if not exists(ref):
                    unresolved.append("%s names %s" % (user, ref))
    return out, unresolved


# Set by scopes(): the scopes a ci.yml edit needs, or None for all of them (ci_yml_scopes).
CI_SCOPES = None
# What the CLI's command-parsing test looks for in the files it reads outside its own crate.
DESKTOP_SIMEE_CMD = "`simee "

# A string literal naming a file from a crate's manifest directory: `"{}/../../docs/x.md"`,
# `concat!(env!(..), "/../../docs/x.md")`, `.join("../../docs/x.md")`. Not `include_str!("../../../x")`,
# whose path starts at the source file and is resolved with the includes.
MANIFEST_READ = re.compile(r'"(?:\{\})?/?\.\./\.\./([^"\n.][^"\n]*)"')


def manifest_reads(text):
    """The workspace paths a file with `CARGO_MANIFEST_DIR` in it reads at run time (#3951, #4008).

    A literal ending in a placeholder (`fixtures/{name}`) counts its directory; one whose placeholder
    comes first (`../../{x}`) names no path and is skipped, as is the root itself.
    """
    if "CARGO_MANIFEST_DIR" not in text:
        return set()
    out = set()
    for m in MANIFEST_READ.finditer(text):
        rel = m.group(1).split("{")[0]
        if "{" in m.group(1):
            rel = rel.rsplit("/", 1)[0] if "/" in rel else ""
        rel = rel.rstrip("/")
        if rel:
            out.add(rel)
    return out


def names_simee_command(text):
    """The test's own filter: a non-comment line with a string literal, before `#[cfg(test)]`."""
    shipped = text.split("#[cfg(test)]")[0]
    return any(DESKTOP_SIMEE_CMD in l and '"' in l and not l.lstrip().startswith("//") for l in shipped.splitlines())


JOBS = ("lint", "mac", "desktop", "desktop_mac", "emu", "streaming", "streaming_mac", "kvm", "arm64", "ondevice", "host_app", "linux")
# The crates whose tests a change reaches go under this key, ALL for every crate.
TESTS, ALL = "tests", "all"
# What a Linux host's own test step runs (scripts/check.sh, `cargo xtask check`): `tests`, except that
# a path reaching `linux` but not `lint` (a Linux-only crate: emu-kvm, sim-camera's v4l2.rs) makes it
# `all`, since `tests` only follows a change that reaches `lint` and the crate's own tests would drop
# out beside another crate's. Not a ci.yml output: CI's `linux` job always tests everything.
TESTS_LINUX = "tests_linux"

# The files outside the crates that the streaming tests read: MediaMTX's test config and the
# scripts that fetch (or run) MediaMTX and Chrome. `simee-whep-tests` is the crate they live in.
STREAMING_PATHS = re.compile(r"^(tests/mediamtx/|scripts/(?:chrome-fetch|mediamtx-fetch|mediamtx)\.sh$)")
STREAMING_CRATE = "simee-whep-tests"
# `streaming_mac`: the Mac's WHEP run (VideoToolbox, CryptoKit) reads the crates the tests are about
# (the encoder and the publisher, besides the test crate) in full. Of the other crates in the
# tests' closure it reads the modules the tests name (`sim_api::video`, `sim_mcp::http`) and the
# code only macOS compiles; the Linux `mediamtx` job runs the rest (`streaming`).
STREAMING_MAC_CRATES = {STREAMING_CRATE, "simee-encode", "simee-rtc"}
# The synthetic device the tests publish: a module of simee-android, read like the test crate's
# own sources.
STREAMING_DISPLAY = "crates/sim-android/src/synthetic_display.rs"
STREAM_USE = re.compile(r"\b([a-z][a-z0-9]*(?:_[a-z0-9]+)+)::([a-z_][a-z0-9_]*)\b")
# The crate whose ignored test the `kvm-x86` job runs, and the one scripts/kvm-smoke.sh boots a
# guest with (`kvm-arm64-smoke`).
KVM_CRATE = "simee-emu-kvm"
ARM64_SMOKE_CRATE = "simee-emu-vmm"


def stream_modules(crates):
    """The files of the crates in the streaming tests' closure that the tests name: a path such as
    `sim_api::video::Next` in a source of the test crate is src/video.rs or src/video/ of sim-api.
    Their display (STREAMING_DISPLAY) is one of them, and what it names counts too."""
    by_ident = {k.replace("-", "_"): crates[n] for k, n in workspace_packages().items() if n in crates}
    out = set()
    test_crate = crates.get(STREAMING_CRATE)
    if test_crate is None:
        return out
    sources = list(walk_files(test_crate.dir))
    # A tree from before the display moved there has no such file.
    if os.path.isfile(os.path.join(ROOT, STREAMING_DISPLAY)):
        sources.append(STREAMING_DISPLAY)
        out.add(STREAMING_DISPLAY)
    for f in sources:
        if f.endswith(".rs"):
            for m in STREAM_USE.finditer(read(f)):
                c = by_ident.get(m.group(1))
                if c is not None and c is not test_crate:
                    out.add("%s/src/%s.rs" % (c.dir, m.group(2)))
                    out.add("%s/src/%s/" % (c.dir, m.group(2)))
    return out


def tree_scopes(paths):
    """({job: [path]}, paths this tree has) for the tree at ROOT. A path this tree doesn't have
    is left to the other tree, which judges what it was (deleted) or is (added)."""
    crates = workspace()
    by_dir = sorted(((c.dir + "/", n) for n, c in crates.items()), key=lambda t: -len(t[0]))
    emu = closure(crates, "simee-emu" if "simee-emu" in crates else "emu")
    desk = desktop_deps(crates)
    # What the streaming tests build and run, dev dependencies included (the encoder's tests
    # read the publisher's parser, and its examples the AVD directory).
    stream = closure(crates, STREAMING_CRATE, dev=True)
    stream_files = stream_modules(crates)
    # The two KVM jobs' crates, and the files of theirs that some Linux build compiles.
    linux = {"kvm": closure(crates, KVM_CRATE, dev=True), "arm64": set()}
    for n in arch_crates(crates) | {ARM64_SMOKE_CRATE}:
        linux["arm64"] |= closure(crates, n, dev=True)
    linux_build = {job: {} for job in linux}
    for job, names in linux.items():
        for n in sorted(names):
            linux_build[job].update(compiled(crates[n], LINUX_ANY))
    # A crate's tests are reached by a change to it or to a crate it builds from.
    users = {n: {m for m in crates if n in closure(crates, m, dev=True)} for n in crates}
    crate_of = lambda f: next((n for d, n in by_dir if f.startswith(d)), None)
    on_mac, release, desk_build, refs = {}, {}, {}, {}
    # What each crate compiles on x86_64 Linux, tests and examples included: `mac` asks of a file
    # that compiles on macOS whether its cfgs differ between the two.
    lin_strict = {}
    for c in crates.values():
        for f, on in compiled(c, LINUX).items():
            lin_strict[f] = lin_strict.get(f, False) or on
    listed = read_list()
    kept = {}

    def kept_whole(d):
        """Whether the Mac keeps every test of crate d (`mac-filter`): macOS-only, a dispatch point,
        or no narrower selection known."""
        if d not in kept:
            whole, picks = mac_selection(crates[d])
            kept[d] = bool(whole or not picks)
        return kept[d]

    def mac_reach(p, owner):
        """Whether a changed file of `owner` that compiles on macOS can behave differently there, by
        `mac-filter`'s rules: a build script, a file whose cfgs differ from Linux's (or that
        Linux doesn't compile), or any file of a crate whose tests the Mac keeps whole, or whose
        dependent's it does (a macOS-only crate, a dispatch point): the Mac runs those tests."""
        if os.path.basename(p) == "build.rs" or file_differs(p, lin_strict.get(p, False)):
            return True
        return any(d in listed and d != STREAMING_CRATE and kept_whole(d) for d in users[owner])
    # What the desktop closure compiles on macOS and on Linux (desktop-linux covers the latter).
    desk_on = {"mac": {}, "linux": {}}
    for n, c in crates.items():
        # A file counts for the lint when it compiles on Apple silicon or on Intel.
        for env in (MAC, MAC_X86):
            for f, on in compiled(c, env).items():
                on_mac[f] = on_mac.get(f, False) or on
        if n in emu:
            release.update(compiled(c, MAC, kinds=("lib", "bin", "build"), overrides={"test": False}))
        if n in desk:
            for env, side in ((MAC, "mac"), (LINUX, "linux")):
                for f, on in compiled(c, env, kinds=("lib", "build"), overrides={"test": False}).items():
                    desk_build[f] = desk_build.get(f, False) or on
                    desk_on[side][f] = desk_on[side].get(f, False) or on
    # The `linux` job lints, documents and tests the whole workspace on x86_64 Linux: a file
    # counts there unless the module trees show it can't compile on Linux on any architecture
    # even with its own #![cfg] edited (a file under a gated `mod`, so a macOS-only backend's).
    on_linux, linux_refs = {}, {}
    for c in crates.values():
        for f, on in compiled(c, LINUX_ANY, own_gate=False).items():
            on_linux[f] = on_linux.get(f, False) or on
    for f, on in on_mac.items():
        if on:
            for m in REFERENCED.finditer(scan(f)[2]):
                refs.setdefault(m.group(1), set()).add(f)
    for f, on in on_linux.items():
        if on and f.endswith(".rs"):
            for m in REFERENCED.finditer(scan(f)[2]):
                linux_refs.setdefault(m.group(1), set()).add(f)
    used_scripts, unresolved = script_scopes(refs, linux_refs)
    runtime_reads = set()
    for f, on in on_linux.items():
        if on and f.endswith(".rs"):
            runtime_reads |= manifest_reads(read(f))
    # What the code a job builds include_str!s or include_bytes!s counts for that job, whatever
    # the file is (a .md included is read like a source); an include it can't resolve, all jobs.
    included, includers = {}, {}
    for job, files, envs in (("lint", on_mac, ((MAC, None), (MAC_X86, None))), ("emu", release, ((MAC, {"test": False}),)),
                             ("desktop", desk_build, ((MAC, {"test": False}), (LINUX, {"test": False}))),
                             ("kvm", linux_build["kvm"], ((LINUX_ANY, None),)),
                             ("arm64", linux_build["arm64"], ((LINUX_ANY, None),)),
                             ("linux", on_linux, ((LINUX_ANY, None),))):
        for f, on in files.items():
            if not on or not f.endswith(".rs"):
                continue
            for env, overrides in envs:
                for p, ln in includes(f, env, overrides):
                    if p and not p.startswith("..") and os.path.isfile(os.path.join(ROOT, p)):
                        included.setdefault(p, set()).add(job)
                        if job == "lint":
                            includers.setdefault(p, set()).add(f)
                    else:
                        unresolved.append("%s:%d includes %s" % (f, ln, p or "a path ci-scope can't read"))
    need = {k: ["(unresolved: %s)" % u for u in dict.fromkeys(unresolved)] for k in JOBS}
    need[TESTS] = [ALL] if unresolved else []
    need[TESTS_LINUX] = list(need[TESTS])
    here = set()
    for p in paths:
        if not os.path.lexists(os.path.join(ROOT, p)):
            continue
        here.add(p)
        hit = set(included.get(p, ()))
        # `desktop_mac` and `streaming_mac` are the narrow reads of the two scopes: a path reaches
        # them by the narrow rules below, or wherever it reaches the wide scope some other way
        # (an include, a script, the lockfile, everything).
        if "desktop" in hit:
            hit.add("desktop_mac")
        owner = crate_of(p)
        # `mac` follows `lint`, except for a Rust file of a crate the module trees know that
        # `mac_reach` says behaves the same on macOS: that one the Linux jobs and the cross-clippy
        # cover. What reached `lint` before this chain (an include, a script's reference) stays.
        mac_skip = False
        # The tests p reaches: every crate's (None), or those of the crates in `tested`.
        tested = set()
        for f in sorted(includers.get(p, set()) | refs.get(p, set())):
            tested |= users.get(crate_of(f), set())
        if p in refs:
            hit.add("lint")
        if p in linux_refs:
            hit.add("linux")
        if STREAMING_PATHS.match(p):
            hit |= {"streaming", "streaming_mac"}
        if ONDEVICE.match(p):
            hit.add("ondevice")
        if HOST_APP.match(p):
            hit.add("host_app")
        if any(p == r or p.startswith(r + "/") for r in runtime_reads):
            hit.add("linux")
        if p == CI_YML and CI_SCOPES is not None:
            hit |= CI_SCOPES
        elif EVERYTHING.match(p):
            hit |= set(JOBS)
            tested = None
        elif p == "Cargo.lock" or p.startswith(".config/"):
            hit |= ({"lint", "emu", "streaming", "kvm", "arm64", "linux"} if p == "Cargo.lock" else {"lint", "streaming", "linux"}) | {"streaming_mac"}
            if p == "Cargo.lock":
                hit.add("desktop_mac")
            tested = None
        elif p in used_scripts:
            hit |= used_scripts[p]
            if "desktop" in hit:
                hit.add("desktop_mac")
            if "lint" in used_scripts[p]:
                tested = None
        elif p.startswith("desktop/"):
            if not p.endswith(".md"):
                hit |= {"desktop", "desktop_mac"}
                # `every_simee_command_in_an_error_parses` (apps/simee) walks desktop/src at run
                # time, which no module tree shows: a file that names a `simee command runs `linux`.
                if p.startswith("desktop/src/") and p.endswith(".rs") and names_simee_command(read(p)):
                    hit.add("linux")
        elif p in SCENE_SHARED or p.startswith("player/scene/"):
            # The 3D scene the desktop shares with the web player and the website (#3655), and the workspace manifest its
            # dependencies and lints come from.
            if not p.endswith(".md"):
                hit |= {"desktop", "desktop_mac"}
        elif owner:
            if not (p.endswith(".md") or BAZEL.search(p)):
                if p.endswith(".rs") and p in on_mac:
                    if on_mac[p]:
                        mac_skip = "lint" not in hit and not mac_reach(p, owner)
                        hit.add("lint")
                else:
                    hit.add("lint")
                if "lint" in hit:
                    tested |= users[owner]
                if owner in stream:
                    hit.add("streaming")
                    mac_only = on_mac.get(p, False) and not on_linux.get(p, False)
                    known = p.endswith(".rs") and p in on_mac
                    if (owner in STREAMING_MAC_CRATES or mac_only or not known
                            or p in stream_files or any(p.startswith(d) for d in stream_files if d.endswith("/"))):
                        hit.add("streaming_mac")
                # A Rust file the module trees know counts only if some Linux build compiles it.
                hit |= {job for job in linux if owner in linux[job] and linux_build[job].get(p, True)}
                if on_linux.get(p, True):
                    hit.add("linux")
                rel = p[len(crates[owner].dir) + 1:]
                outside_build = rel.split("/")[0] in ("tests", "examples", "benches")
                # A Rust file no module tree reaches (not declared yet) counts; one the trees
                # know is in a build only if a build compiles it.
                unknown = not (p.endswith(".rs") and p in on_mac)
                if owner in emu and not outside_build and release.get(p, unknown):
                    hit.add("emu")
                if owner in desk and not outside_build and desk_build.get(p, unknown):
                    hit.add("desktop")
                    # A file desktop-linux builds too is covered there; the Mac reads what only it compiles.
                    if desk_on["mac"].get(p, unknown) and not desk_on["linux"].get(p, False):
                        hit.add("desktop_mac")
        elif STREAMING_PATHS.match(p):
            pass  # MediaMTX's config: the streaming scopes above, and what include_str!s it (the lint)
        elif not NONE.search(p):
            hit |= set(JOBS)
            tested = None
        if "lint" in hit and not mac_skip:
            hit.add("mac")
        for k in hit:
            need[k].append(p)
        need[TESTS] += [ALL] if tested is None else sorted(tested)
        linux_only = "linux" in hit and "lint" not in hit
        need[TESTS_LINUX] += [ALL] if tested is None or linux_only else sorted(tested)
    return need, here


def at_root(root, fn, *args):
    """fn(*args) with ROOT pointing at another tree."""
    global ROOT
    saved, ROOT = ROOT, root
    _scans.clear()
    try:
        return fn(*args)
    finally:
        ROOT = saved
        _scans.clear()


def scopes(paths, trees=None):
    """{job: [path]}: a path needs a job when it does in either tree (the diff's base and head),
    so a renamed, deleted or newly gated file is judged by what it was too. A path no tree has
    can't be judged and needs every job."""
    paths = [p.strip() for p in paths if p.strip()]
    need, seen = {k: [] for k in JOBS + (TESTS, TESTS_LINUX)}, set()
    global CI_SCOPES
    CI_SCOPES = ci_yml_scopes(trees or [ROOT]) if CI_YML in paths else None
    for tree in trees or [ROOT]:
        got, here = at_root(tree, tree_scopes, paths)
        seen |= here
        for k in need:
            need[k] += [p for p in got[k] if p not in need[k]]
    for p in paths:
        if p not in seen:
            for k in JOBS:
                need[k].append(p)
            need[TESTS].append(ALL)
            need[TESTS_LINUX].append(ALL)
    return need


def data_filter_but_links(member, dest):
    """tarfile's `data` filter, except that a symlink it refuses is left out: some Python releases
    resolve a relative link from the destination, not from its own directory, and refuse the
    crates' LICENSE links (`../../LICENSE`), which made every `--base` run scope everything."""
    try:
        return tarfile.data_filter(member, dest)
    except tarfile.FilterError:
        if member.issym():
            return None
        raise


def extract(rev, dest):
    """The tree at rev, written to dest."""
    data = subprocess.run(["git", "-C", ROOT, "archive", "--format=tar", rev], check=True, stdout=subprocess.PIPE).stdout
    with tarfile.open(fileobj=io.BytesIO(data)) as tf:
        if hasattr(tarfile, "data_filter"):
            tf.extractall(dest, filter=data_filter_but_links)
        else:
            tf.extractall(dest)
    return dest


def changed(args, paths):
    """scopes() over this tree and each --base <rev> / --base-tree <dir>."""
    trees, tmp = [ROOT], None
    try:
        i = 0
        while i < len(args):
            if args[i] not in ("--base", "--base-tree") or i + 1 >= len(args):
                raise ValueError("unknown argument %s" % args[i])
            if args[i] == "--base":
                tmp = tmp or tempfile.mkdtemp(prefix="ci-scope-")
                trees.append(extract(args[i + 1], os.path.join(tmp, str(i))))
            else:
                if not os.path.isfile(os.path.join(args[i + 1], "Cargo.toml")):
                    raise ValueError("%s is not a tree of this workspace" % args[i + 1])
                trees.append(os.path.abspath(args[i + 1]))
            i += 2
        return scopes(paths, trees)
    finally:
        if tmp:
            shutil.rmtree(tmp, ignore_errors=True)


def cmd_changes(args):
    if "--all" in args:
        need = {k: ["(all)"] for k in JOBS}
    else:
        # Fail safe: a change it can't scope (a tree it can't read, a cfg it can't parse, an
        # argument it doesn't know) runs everything.
        try:
            need = changed(args, sys.stdin.read().splitlines())
        except Exception as e:
            print("ci-scope: can't scope this change (%s: %s): running everything" % (type(e).__name__, e), file=sys.stderr)
            need = {k: ["(can't scope)"] for k in JOBS}
    for k in JOBS:
        print("%s=%s" % (k, "true" if need[k] else "false"))
        why = ", ".join(need[k][:5]) + (" ..." if len(need[k]) > 5 else "") if need[k] else "nothing it reads changed"
        print("ci-scope: %s: %s" % (k, why), file=sys.stderr)
    print("macos=%s" % ("true" if need["desktop"] or need["emu"] else "false"))
    tests = need.get(TESTS, [ALL])
    print("%s=%s" % (TESTS, ALL if ALL in tests else " ".join(sorted(set(tests)))))
    tests_linux = need.get(TESTS_LINUX, [ALL])
    print("%s=%s" % (TESTS_LINUX, ALL if ALL in tests_linux else " ".join(sorted(set(tests_linux)))))
    return 0


SHA = re.compile(r"^[0-9a-f]{40}$")


def event_range(event, payload):
    """(base, head) revisions an Actions event's change spans, or None: scope everything."""
    if event == "pull_request":
        return ("HEAD^1", "HEAD")
    if event == "merge_group":
        group = (payload or {}).get("merge_group") or {}
        base, head = group.get("base_sha"), group.get("head_sha")
        if isinstance(base, str) and isinstance(head, str) and SHA.match(base) and SHA.match(head):
            return (base, head)
    return None


def cmd_range():
    event, payload = os.environ.get("GITHUB_EVENT_NAME", ""), None
    if event == "merge_group":
        try:
            with open(os.environ["GITHUB_EVENT_PATH"]) as f:
                payload = json.load(f)
        except (KeyError, OSError, ValueError) as e:
            print("ci-scope: can't read the merge_group payload (%s): running everything" % e, file=sys.stderr)
    r = event_range(event, payload)
    if r:
        print("%s %s" % r)
    return 0


def main(argv):
    if not argv or argv[0] in ("-h", "--help"):
        print(__doc__)
        return 0 if argv else 2
    cmd, args = argv[0], argv[1:]
    if cmd == "macos-crates":
        return cmd_macos_crates()
    if cmd == "check":
        return cmd_check()
    if cmd == "mac-filter":
        return cmd_mac_filter(args)
    if cmd == "mac-only-dirs":
        return cmd_mac_only_dirs()
    if cmd == "changes":
        return cmd_changes(args)
    if cmd == "range":
        return cmd_range()
    print("ci-scope: unknown command %s" % cmd, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
