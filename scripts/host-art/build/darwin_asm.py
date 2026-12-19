"""Assembles one of ART's ELF-flavored AArch64 .S files for macOS (Mach-O).

    python3 -I darwin_asm.py --cc <cc> --out <obj> --depfile <d> -- <flags> -c <in.S>

AOSP stopped building ART's arm64 assembly for Darwin, so its sources use ELF-only syntax. Three
steps, with the same compiler:

1. Preprocess (`-E -x assembler-with-cpp`), writing the depfile ninja reads.
2. Rewrite the text for Mach-O: drop `.cfi_*` (x86 Darwin builds did the same, and they forbid
   ART's global labels inside a cfi block), drop `.type`/`.size`, `.hidden` becomes
   `.private_extern`, ELF sections map to Mach-O ones, `:lo12:SYM` becomes `SYM@PAGEOFF` and
   `adrp R, SYM` becomes `adrp R, SYM@PAGE`. `LOAD_PC_REL_ADDRESS` uses adrp+add, since Mach-O
   has no ADR relocation to another file.
3. Assemble once to learn the global and undefined symbols (from `nm`), prefix each with the
   Mach-O underscore throughout the text (`_ZN...` becomes `__ZN...`), and assemble again.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
import tempfile

SECTIONS = {
    ".rodata": "__TEXT,__const",
    ".text": "__TEXT,__text,regular,pure_instructions",
    ".data": "__DATA,__data",
    ".bss": "__DATA,__bss",
}


def rewrite(text: str) -> str:
    out = []
    for line in text.split("\n"):
        stmts = []
        for st in line.split(";"):
            s = st.strip()
            if re.match(r"\.(cfi_\w+|type|size)\b", s):
                continue
            m = re.match(r"\.hidden\s+(.*)", s)
            if m:
                st = ".private_extern " + m.group(1)
            m = re.match(r"\.section\s+([^,\s]+)(.*)", s)
            if m:
                name = m.group(1).strip('"')
                if name.startswith(".note"):
                    continue
                base = next((v for k, v in SECTIONS.items() if name == k or name.startswith(k + ".")), None)
                if base is None:
                    raise SystemExit(f"darwin_asm.py: no Mach-O section for {s!r}")
                st = ".section " + base
            stmts.append(st)
        line = ";".join(stmts)
        line = re.sub(r"#?:lo12:([\w.$]+)", r"\1@PAGEOFF", line)
        line = re.sub(r"(\badrp\s+[\w\\]+\s*,\s*)([\w.$\\]+)\s*$", r"\1\2@PAGE", line)
        line = re.sub(r"^(\s*)adr\s+\\reg\s*,\s*\\symbol\s*$", r"\1adrp \\reg, \\symbol@PAGE; add \\reg, \\reg, \\symbol@PAGEOFF", line)
        out.append(line)
    return "\n".join(out)


def run(cmd):
    r = subprocess.run(cmd, capture_output=True, text=True)
    return r.returncode, r.stdout, r.stderr


def symbols(obj: str) -> list[str]:
    _, outp, _ = run(["nm", "-gj", obj])
    _, und, _ = run(["nm", "-uj", obj])
    names = set(outp.split()) | set(und.split())
    return sorted((n for n in names if not n.startswith(("L", "l", "."))), key=len, reverse=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--cc", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--depfile", required=True)
    ap.add_argument("rest", nargs=argparse.REMAINDER)
    a = ap.parse_args()
    rest = a.rest[1:] if a.rest[:1] == ["--"] else a.rest
    ci = rest.index("-c")
    src = rest[ci + 1]
    flags = rest[:ci] + rest[ci + 2 :]
    cc = a.cc.split()
    with tempfile.TemporaryDirectory() as tmp:
        pre = os.path.join(tmp, "pre.s")
        rc, o, e = run(cc + flags + ["-E", "-x", "assembler-with-cpp", "-MD", "-MF", a.depfile, "-MT", a.out, src, "-o", pre])
        if rc:
            sys.stderr.write(e)
            return rc
        with open(pre) as f:
            text = rewrite(f.read())
        first = os.path.join(tmp, "first.s")
        with open(first, "w") as f:
            f.write(text)
        obj1 = os.path.join(tmp, "first.o")
        rc, o, e = run(cc + ["-c", "-x", "assembler", first, "-o", obj1])
        if rc:
            sys.stderr.write(f"{src}: first assembly of {first} failed\n{e}")
            keep = a.out + ".failed.s"
            with open(keep, "w") as f:
                f.write(text)
            sys.stderr.write(f"rewritten text kept at {keep}\n")
            return rc
        names = symbols(obj1)
        if names:
            pat = re.compile(r"(?<![\w.$])(" + "|".join(re.escape(n) for n in names) + r")(?![\w$])")
            text = pat.sub(lambda m: "_" + m.group(1), text)
        final = os.path.join(tmp, "final.s")
        with open(final, "w") as f:
            f.write(text)
        rc, o, e = run(cc + ["-c", "-x", "assembler", final, "-o", a.out])
        if rc:
            sys.stderr.write(f"{src}: final assembly failed\n{e}")
            with open(a.out + ".failed.s", "w") as f:
                f.write(text)
            return rc
    return 0


if __name__ == "__main__":
    sys.exit(main())
