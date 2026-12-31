#!/usr/bin/env python3
"""Check each crate's MAP.md against its source files (#1763).

AGENTS.md's Map is one line per crate; the module-by-module description lives in
<crate>/MAP.md, one bullet per module, sorted by file name. This checks that

  - every workspace member (and desktop, website, player and its crates, tear, xtask, scripts) has a
    MAP.md, and AGENTS.md's Map links it;
  - every top-level module under src/ (scripts/: every script) is named in the crate's MAP.md,
    unless scripts/check-map-baseline.txt lists it (modules that predate the check; the list only
    shrinks: a listed module that is now named is an error, delete its line);
  - no bullet leads with a file or directory that does not exist.

  scripts/check-map.py            # check; exit 1 with what to fix
  scripts/check-map.py --list     # print the modules missing from MAPs (to regenerate the baseline)
"""
import os, re, sys

ROOT = os.environ.get("SIMEE_MAP_ROOT") or os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BASELINE = os.path.join(ROOT, "scripts", "check-map-baseline.txt")
SKIP_FILES = {"lib.rs", "main.rs", "mod.rs", "build.rs"}


def members():
    out = []
    for top in ("crates", "apps", "player"):
        base = os.path.join(ROOT, top)
        for d in sorted(os.listdir(base)):
            if os.path.isfile(os.path.join(base, d, "Cargo.toml")):
                out.append(f"{top}/{d}")
    return out + ["desktop", "website", "player", "tear", "xtask", "scripts"]


def modules(crate):
    """Top-level modules: src/*.rs and src/*/ (scripts/: its files), as map names."""
    base = os.path.join(ROOT, crate)
    if crate == "scripts":
        return sorted(
            f for f in os.listdir(base)
            if os.path.isfile(os.path.join(base, f)) and f.endswith((".sh", ".py"))
        ) + sorted(d + "/" for d in os.listdir(base) if os.path.isdir(os.path.join(base, d)))
    src = os.path.join(base, "src")
    if not os.path.isdir(src):
        return []
    mods = set()
    for e in os.listdir(src):
        p = os.path.join(src, e)
        if os.path.isdir(p):
            mods.add(e + "/")
        elif e.endswith(".rs") and e not in SKIP_FILES:
            mods.add(e)
    # `foo.rs` beside `foo/` is one module, named by either.
    return sorted(m for m in mods if not (m.endswith(".rs") and m[:-3] + "/" in mods))


def named(text):
    """Every backticked name in a map, as written and by its last path component."""
    names = set()
    for tok in re.findall(r"`([^`]+)`", text):
        tok = tok.strip()
        names.add(tok)
        names.add(tok.rstrip("/").rsplit("/", 1)[-1] + ("/" if tok.endswith("/") else ""))
    return names


def is_named(mod, names):
    bare = mod.rstrip("/")
    return mod in names or bare in names or bare + ".rs" in names or bare + "/" in names


def main():
    errors, missing_all = [], []
    base = set(l.strip() for l in open(BASELINE)) if os.path.exists(BASELINE) else set()
    agents = open(os.path.join(ROOT, "AGENTS.md")).read()
    for crate in members():
        mp = os.path.join(ROOT, crate, "MAP.md")
        if not os.path.exists(mp):
            errors.append(f"{crate}: no MAP.md; add one (one bullet per module) and link it from AGENTS.md's Map")
            continue
        if f"({crate}/MAP.md)" not in agents:
            errors.append(f"{crate}: AGENTS.md's Map doesn't link {crate}/MAP.md; add a one-line entry")
        text = open(mp).read()
        names = named(text)
        for m in modules(crate):
            key = f"{crate}/{m}"
            if is_named(m, names):
                if key in base:
                    errors.append(f"{key}: now named in {crate}/MAP.md; delete it from scripts/check-map-baseline.txt")
            else:
                missing_all.append(key)
                if key not in base:
                    errors.append(f"{key}: not named in {crate}/MAP.md; add a bullet `- `{m}`: what it does` in sorted place")
        for line in text.splitlines():
            lead = re.match(r"- `([^`\s:]+)`", line)
            if not lead:
                continue
            n = lead.group(1)
            if not re.search(r"\.\w+$|/$", n) or "::" in n or "*" in n or n.startswith("docs/"):
                continue
            c = os.path.join(ROOT, crate)
            if not any(os.path.exists(os.path.join(c, sub, n)) for sub in ("src", "", "native", "tests", "examples")):
                errors.append(f"{crate}/MAP.md: names `{n}`, which doesn't exist; remove or fix the bullet")
    if "--list" in sys.argv:
        print("\n".join(missing_all))
        return 0
    for e in errors:
        print("check-map:", e, file=sys.stderr)
    return 1 if errors else 0


sys.exit(main())
