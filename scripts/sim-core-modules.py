#!/usr/bin/env python3
"""Module coupling of crates/sim-core (#2634, the sim-core split epic #2633).

For every top-level module of sim-core: its lines, the other sim-core modules it uses, the
modules that use it, the workspace crates outside sim-core that use it, and its strongly
connected set (a cycle that has to move, or be broken, as one unit). Each split step reruns it
and compares.

  python3 -I scripts/sim-core-modules.py            # table, cycles, leaves
  python3 -I scripts/sim-core-modules.py --json     # the same as JSON (sorted, stable)
  python3 -I scripts/sim-core-modules.py --detail   # per module: what it uses and what uses it
  python3 -I scripts/sim-core-modules.py --with-tests   # count edges from test code too

A module is one top-level `pub mod` of crates/sim-core/src/lib.rs: its `NAME.rs` and the
`NAME/` tree, plus the `#[path]` test files beside it. Lines are every line of those files
(`lines`), of which `test_lines` are in test files (`tests.rs`, `*_tests.rs`) or inline
`#[cfg(test)] mod` blocks. An edge A -> B is a path `crate::B` (also inside `crate::{B, ...}`),
or `super::B` in a module's top-level file, in A's non-test code. Test-only edges are listed
apart (`test_only_uses`) and ignored for the cycles unless --with-tests is given, because a
test's use of another module doesn't stop the library from being split.
A path to an item the lib root defines or re-exports (`crate::Foo`) names no module and is not
an edge. Outside crates use `sim_core::B` or `sim_core::{B, ...}`, in `src/`, `tests/`,
`examples/` and `benches/` of every other crate, app, `desktop/`, `website/`, `player/`'s crates and `xtask/`.
Comments and string literals are blanked first, so a doc line naming a path is not an edge.

Set SIMEE_CORE_ROOT to run on another tree (the test does).
"""
import json
import os
import re
import sys

ROOT = os.environ.get("SIMEE_CORE_ROOT") or os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CORE_SRC = os.path.join(ROOT, "crates", "sim-core", "src")
# Where other crates live: (directory of crates, whether each child is a crate) and loose crates.
CRATE_PARENTS = ("crates", "apps", "player")
LOOSE_CRATES = ("desktop", "website", "xtask")
IDENT = r"[A-Za-z_][A-Za-z0-9_]*"


def blank(text):
    """Comments and string literals replaced by spaces (newlines kept), so paths in them are not read."""
    out = []
    i, n = 0, len(text)
    while i < n:
        c = text[i]
        two = text[i:i + 2]
        if two == "//":
            j = text.find("\n", i)
            j = n if j < 0 else j
            out.append(" " * (j - i))
            i = j
        elif two == "/*":
            depth, j = 1, i + 2
            while j < n and depth:
                if text[j:j + 2] == "/*":
                    depth, j = depth + 1, j + 2
                elif text[j:j + 2] == "*/":
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            out.append(re.sub(r"[^\n]", " ", text[i:j]))
            i = j
        elif c == "r" and re.match(r'r#*"', text[i:i + 8]) and (i == 0 or not (text[i - 1].isalnum() or text[i - 1] == "_")):
            hashes = len(re.match(r"r(#*)", text[i:]).group(1))
            end = '"' + "#" * hashes
            j = text.find(end, i + 2 + hashes)
            j = n if j < 0 else j + len(end)
            out.append(re.sub(r"[^\n]", " ", text[i:j]))
            i = j
        elif c == '"':
            j = i + 1
            while j < n and text[j] != '"':
                j += 2 if text[j] == "\\" else 1
            j = min(j + 1, n)
            out.append(re.sub(r"[^\n]", " ", text[i:j]))
            i = j
        elif c == "'" and re.match(r"'(\\.[^']*|[^\\'])'", text[i:i + 12]):
            j = text.find("'", i + 2 if text[i + 1] != "\\" else i + 3) + 1
            out.append(" " * (j - i))
            i = j
        else:
            out.append(c)
            i += 1
    return "".join(out)


def match_brace(text, open_at):
    """Index just past the `}` that closes the `{` at open_at."""
    depth = 0
    for j in range(open_at, len(text)):
        if text[j] == "{":
            depth += 1
        elif text[j] == "}":
            depth -= 1
            if depth == 0:
                return j + 1
    return len(text)


def strip_inline_tests(text):
    """(code without `#[cfg(test)] mod x { ... }` blocks, the lines of those blocks).
    Blanked text only, so braces in strings and comments don't count."""
    out, removed, pos = [], 0, 0
    for m in re.finditer(r"#\[cfg\(test\)\]\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?mod\s+" + IDENT + r"\s*\{", text):
        if m.start() < pos:
            continue
        end = match_brace(text, m.end() - 1)
        out.append(text[pos:m.start()])
        removed += text.count("\n", m.start(), end) + 1
        out.append("\n" * text.count("\n", m.start(), end))
        pos = end
    out.append(text[pos:])
    return "".join(out), removed


def group_names(body):
    """The first path segment of each top-level item of `a::b, c, d::{e, f}` (a `use` group)."""
    names, depth, cur = [], 0, []
    for ch in body + ",":
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
        if ch == "," and depth == 0:
            item = "".join(cur).strip()
            cur = []
            m = re.match(r"(?:self::)?(" + IDENT + ")", item)
            if m:
                names.append(m.group(1))
        else:
            cur.append(ch)
    return names


def paths_after(text, prefix):
    """Every first segment after `prefix::` or inside `prefix::{...}`."""
    found = set()
    for m in re.finditer(r"(?<![A-Za-z0-9_])" + re.escape(prefix) + r"\s*::\s*(\{|" + IDENT + ")", text):
        if m.group(1) == "{":
            end = match_brace(text, m.end() - 1)
            found.update(group_names(text[m.end():end - 1]))
        else:
            found.add(m.group(1))
    return found


def read(path):
    with open(path, encoding="utf-8", errors="replace") as f:
        return f.read()


def rs_files(base):
    out = []
    for d, dirs, files in os.walk(base):
        dirs[:] = sorted(x for x in dirs if x not in ("target", ".git"))
        out += [os.path.join(d, f) for f in sorted(files) if f.endswith(".rs")]
    return out


def is_test_file(path):
    base = os.path.basename(path)
    return base == "tests.rs" or base.endswith("_tests.rs") or "/tests/" in path.replace(os.sep, "/")


def top_modules(core_src):
    text = blank(read(os.path.join(core_src, "lib.rs")))
    return sorted(set(re.findall(r"\bpub\s+mod\s+(" + IDENT + r")\s*;", text) + re.findall(r"(?<!pub )(?<!\w)mod\s+(" + IDENT + r")\s*;", text)))


def module_files(core_src, name):
    files = []
    single = os.path.join(core_src, name + ".rs")
    if os.path.isfile(single):
        files.append(single)
    tree = os.path.join(core_src, name)
    if os.path.isdir(tree):
        files += rs_files(tree)
    # `#[path = "x_tests.rs"]` test files sit beside the module's file, named by it.
    prefix = name + "_"
    for f in sorted(os.listdir(core_src)):
        p = os.path.join(core_src, f)
        if os.path.isfile(p) and f.endswith("_tests.rs") and f.startswith(prefix) and p not in files:
            files.append(p)
    return sorted(files)


def scan_core(core_src, mods):
    """name -> {lines, test_lines, uses, test_uses}."""
    known = set(mods)
    info = {}
    for name in mods:
        lines = test_lines = 0
        uses, test_uses = set(), set()
        for path in module_files(core_src, name):
            raw = read(path)
            text = blank(raw)
            n = raw.count("\n") + (0 if raw.endswith("\n") or not raw else 1)
            lines += n
            top = os.path.dirname(path) == core_src
            code, inline = strip_inline_tests(text)
            tfile = is_test_file(path)
            test_lines += n if tfile else inline
            full = paths_after(text, "crate") | (paths_after(text, "super") if top else set())
            lib = paths_after(code, "crate") | (paths_after(code, "super") if top else set())
            if tfile:
                lib = set()
            uses.update(r for r in lib if r in known)
            test_uses.update(r for r in full if r in known)
        uses.discard(name)
        test_uses.discard(name)
        info[name] = {"lines": lines, "test_lines": test_lines, "uses": uses, "test_uses": test_uses - uses}
    return info


def crate_dirs(root):
    out = []
    for parent in CRATE_PARENTS:
        base = os.path.join(root, parent)
        if os.path.isdir(base):
            for d in sorted(os.listdir(base)):
                if os.path.isfile(os.path.join(base, d, "Cargo.toml")):
                    out.append((f"{parent}/{d}", os.path.join(base, d)))
    for d in LOOSE_CRATES:
        if os.path.isfile(os.path.join(root, d, "Cargo.toml")):
            out.append((d, os.path.join(root, d)))
    return [c for c in out if c[0] != "crates/sim-core"]


def scan_outside(root, mods):
    """module -> set of crates using `sim_core::module`."""
    known = set(mods)
    used = {m: set() for m in mods}
    for crate, base in crate_dirs(root):
        for sub in ("src", "tests", "examples", "benches"):
            for path in rs_files(os.path.join(base, sub)):
                text = blank(read(path))
                if "sim_core" not in text:
                    continue
                for ref in paths_after(text, "sim_core"):
                    if ref in known:
                        used[ref].add(crate)
    return used


def sccs(nodes, edges):
    """Tarjan, iterative; each component sorted, components sorted by (-size, first name)."""
    index, low, on, stack, out, counter = {}, {}, set(), [], [], [0]
    for start in sorted(nodes):
        if start in index:
            continue
        work = [(start, iter(sorted(edges[start])))]
        index[start] = low[start] = counter[0]
        counter[0] += 1
        stack.append(start)
        on.add(start)
        while work:
            v, it = work[-1]
            advanced = False
            for w in it:
                if w not in index:
                    index[w] = low[w] = counter[0]
                    counter[0] += 1
                    stack.append(w)
                    on.add(w)
                    work.append((w, iter(sorted(edges[w]))))
                    advanced = True
                    break
                if w in on:
                    low[v] = min(low[v], index[w])
            if advanced:
                continue
            work.pop()
            if work:
                low[work[-1][0]] = min(low[work[-1][0]], low[v])
            if low[v] == index[v]:
                comp = []
                while True:
                    w = stack.pop()
                    on.discard(w)
                    comp.append(w)
                    if w == v:
                        break
                out.append(sorted(comp))
    return sorted(out, key=lambda c: (-len(c), c[0]))


def analyze(root, with_tests=False):
    core_src = os.path.join(root, "crates", "sim-core", "src")
    mods = top_modules(core_src)
    info = scan_core(core_src, mods)
    outside = scan_outside(root, mods)
    edges = {m: set(info[m]["uses"]) | (info[m]["test_uses"] if with_tests else set()) for m in mods}
    used_by = {m: set() for m in mods}
    for m in mods:
        for u in edges[m]:
            used_by[u].add(m)
    comps = sccs(mods, edges)
    cyc = {}
    for c in comps:
        if len(c) > 1:
            for m in c:
                cyc[m] = c
    result = {"modules": {}, "cycles": [], "leaves": [], "with_tests": with_tests}
    for m in mods:
        c = cyc.get(m)
        result["modules"][m] = {
            "lines": info[m]["lines"],
            "test_lines": info[m]["test_lines"],
            "uses": sorted(edges[m]),
            "test_only_uses": sorted(info[m]["test_uses"] - edges[m]),
            "used_by": sorted(used_by[m]),
            "crates": sorted(outside[m]),
            "cycle": c[0] if c else None,
        }
    for c in comps:
        if len(c) > 1:
            result["cycles"].append({
                "id": c[0],
                "modules": c,
                "lines": sum(info[x]["lines"] for x in c),
                "test_lines": sum(info[x]["test_lines"] for x in c),
                "used_by_outside": sorted({x for m in c for x in used_by[m]} - set(c)),
                "uses_outside": sorted({x for m in c for x in edges[m]} - set(c)),
                "crates": sorted({x for m in c for x in outside[m]}),
            })
    result["leaves"] = [m for m in mods if not edges[m]]
    result["totals"] = {
        "modules": len(mods),
        "lines": sum(info[m]["lines"] for m in mods),
        "leaves": len(result["leaves"]),
        "leaf_lines": sum(info[m]["lines"] for m in result["leaves"]),
        "unused_inside": sum(1 for m in mods if not used_by[m]),
        "unused_inside_lines": sum(info[m]["lines"] for m in mods if not used_by[m]),
    }
    return result


def fmt_list(items, limit=0):
    items = list(items)
    if limit and len(items) > limit:
        return ",".join(items[:limit]) + f",+{len(items) - limit}"
    return ",".join(items) if items else "-"


def render(r, detail=False):
    mods = r["modules"]
    t = r["totals"]
    out = []
    out.append(f"sim-core: {t['modules']} modules, {t['lines']} lines"
               + ("" if not r["with_tests"] else " (edges from test code counted)"))
    out.append(f"leaves (use nothing else in sim-core): {t['leaves']} modules, {t['leaf_lines']} lines")
    out.append(f"unused inside sim-core: {t['unused_inside']} modules, {t['unused_inside_lines']} lines")
    out.append("")
    out.append("cycles (strongly connected sets):")
    if not r["cycles"]:
        out.append("  none")
    for c in r["cycles"]:
        out.append(f"  {len(c['modules'])} modules, {c['lines']} lines ({c['test_lines']} in tests): {' '.join(c['modules'])}")
        out.append(f"    used from outside the set by: {fmt_list(c['used_by_outside'])}")
        out.append(f"    uses outside the set: {fmt_list(c['uses_outside'])}")
        out.append(f"    crates outside sim-core: {fmt_list(c['crates'])}")
    out.append("")
    w = max(len(m) for m in mods) if mods else 6
    out.append(f"{'module':<{w}}  {'lines':>6}  {'uses':>4}  {'used':>4}  {'cycle':<{w}}  crates outside")
    for m in sorted(mods):
        d = mods[m]
        out.append(f"{m:<{w}}  {d['lines']:>6}  {len(d['uses']):>4}  {len(d['used_by']):>4}  {d['cycle'] or '-':<{w}}  {fmt_list(d['crates'], 6)}")
    if detail:
        out.append("")
        for m in sorted(mods):
            d = mods[m]
            out.append(f"{m} ({d['lines']} lines, {d['test_lines']} in tests)")
            out.append(f"  uses: {fmt_list(d['uses'])}")
            if d["test_only_uses"]:
                out.append(f"  uses in tests only: {fmt_list(d['test_only_uses'])}")
            out.append(f"  used by: {fmt_list(d['used_by'])}")
            out.append(f"  crates: {fmt_list(d['crates'])}")
    return "\n".join(out) + "\n"


def main(argv):
    flags = set(argv)
    unknown = flags - {"--json", "--detail", "--with-tests"}
    if unknown:
        sys.stderr.write(__doc__ + f"\nunknown option: {' '.join(sorted(unknown))}\n")
        return 2
    if not os.path.isfile(os.path.join(CORE_SRC, "lib.rs")):
        sys.stderr.write(f"sim-core-modules: no {CORE_SRC}/lib.rs\n")
        return 1
    r = analyze(ROOT, "--with-tests" in flags)
    if "--json" in flags:
        json.dump(r, sys.stdout, indent=2, sort_keys=True)
        sys.stdout.write("\n")
    else:
        sys.stdout.write(render(r, "--detail" in flags))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
