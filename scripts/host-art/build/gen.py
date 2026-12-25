"""Generates a ninja build of host ART from an AOSP source tree, without Soong.

    python3 -I gen.py --tree <aosp tree> --out <dir> [--os linux_glibc|darwin] [--arch x86_64|arm64]
                      [--config config.toml-like JSON] target...

Reads the tree's Android.bp files with `bp.py`, resolves each target's dependency closure for
the host, runs the genrules it can run directly (operator_out sources, mterp/nterp assembly,
asm_defines.h, aconfig flag stubs), and writes `<out>/build.ninja`: one static archive per
static library, one shared library per shared one, and the binaries asked for. `overrides.json`
beside this file holds what Soong decides in Go (ART's codegen, global flags) and the modules
simee replaces with stubs.
"""

from __future__ import annotations

import argparse
import json
import os
import shlex
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import bp  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
CC_EXT = (".c", ".cc", ".cpp", ".S", ".s")
LIB_TYPES_SHARED = ("cc_library", "cc_library_shared", "art_cc_library", "cc_library_host_shared")
LIB_TYPES_STATIC = ("cc_library_static", "art_cc_library_static", "cc_library_host_static")
BIN_TYPES = ("cc_binary", "art_cc_binary", "cc_binary_host")
HDR_TYPES = ("cc_library_headers",)


def q(path: str) -> str:
    return path.replace("$", "$$").replace(" ", "$ ").replace(":", "$:")


class Gen:
    def __init__(self, tree, out, host, overrides):
        self.tree, self.out, self.host, self.ov = os.path.abspath(tree), os.path.abspath(out), host, overrides
        self.bp = bp.Bp(self.tree)
        self.bp.load(overrides["dirs"])
        self.props: dict[str, dict] = {}
        self.kind: dict[str, str] = {}  # name -> static|shared|headers|binary|stub
        self.order: list[str] = []
        self.gen_srcs: dict[str, list[str]] = {}
        self.gen_incs: dict[str, list[str]] = {}
        self.notes: list[str] = []
        # `drop` is a list for every host, or {"all": [...], "<os>": [...]}
        self.drop = set(self.per_os(overrides.get("drop", [])))

    def per_os(self, v):
        """A list for every host, or a {"all": [...], "<os>": [...], "<os>_<arch>": [...]} dict of lists."""
        if isinstance(v, dict):
            return list(v.get("all", [])) + list(v.get(self.host.os, [])) + list(v.get(f"{self.host.os}_{self.host.arch}", []))
        return list(v)

    # ---- module graph

    def p(self, name):
        name = name.split("#")[0]
        if name not in self.props:
            if name in self.ov.get("system_libs", {}):
                self.props[name] = {"name": name}
            elif name in self.ov.get("stubs", {}):
                self.props[name] = {"name": name, "stub": True}
            else:
                self.props[name] = bp.merge(
                    self.bp.resolve(name, self.host, tuple(self.ov["codegen"].get(self.host.arch, []))),
                    self.ov.get("extra_props", {}).get(name, {}),
                )
                # `drop_whole_static`: archives this library doesn't take in, the shared build serving instead
                gone = self.per_os(self.ov.get("drop_whole_static", {}).get(name, []))
                if gone:
                    self.props[name]["whole_static_libs"] = [d for d in self.props[name]["whole_static_libs"] if d not in gone]
                    self.props[name]["shared_libs"] = (self.props[name].get("shared_libs") or []) + [d for d in gone if not d.endswith("_stubdata")]
        return self.props[name]

    def deps(self, name, keys=("shared_libs", "static_libs", "whole_static_libs", "header_libs")):
        p = self.p(name)
        out = []
        for k in keys:
            for d in p.get(k) or []:
                d = d.split("#")[0]
                if d in self.drop or d == name:
                    continue
                if d not in out:
                    out.append(d)
        return out

    def walk(self, roots, record=True):
        seen = set(self.kind) if not record else set()
        order = self.order if record else []

        def visit(n, how):
            n = n.split("#")[0]
            if n in seen:
                if how in ("static_libs", "whole_static_libs") and self.kind.get(n) == "shared":
                    self.kind[n] = "both"
                elif how == "shared_libs" and self.kind.get(n) == "static" and self.bp.module(n).type not in LIB_TYPES_STATIC:
                    self.kind[n] = "both"
                return
            seen.add(n)
            if n in self.ov.get("stubs", {}):
                self.kind[n] = "stub"
                order.append(n)
                return
            if n in self.ov.get("system_libs", {}):
                self.kind[n] = "system"
                return
            m = self.bp.module(n)
            if m is None:
                self.notes.append(f"missing module {n} (needed as {how})")
                return
            p = self.p(n)
            if p.get("enabled") is False and n not in self.ov.get("force_enable", []):
                self.notes.append(f"{n} is disabled for {self.host.os}")
            if m.type in HDR_TYPES or how == "header_libs":
                self.kind[n] = "headers"
            elif m.type in BIN_TYPES:
                self.kind[n] = "binary"
            elif m.type == "cc_aconfig_library":
                self.kind[n] = "aconfig"
                self.aconfig(n)
                order.append(n)
                return
            elif how in ("static_libs", "whole_static_libs") or m.type in LIB_TYPES_STATIC:
                self.kind[n] = "static"
            else:
                self.kind[n] = "shared"
            for k in ("shared_libs", "static_libs", "whole_static_libs", "header_libs"):
                for d in p.get(k) or []:
                    if d.split("#")[0] in self.drop:
                        continue
                    visit(d, k)
            order.append(n)

        for r in roots:
            visit(r, "root")

    # ---- includes and flags

    def exported_dirs(self, name, seen=None):
        """Include dirs a dependent of `name` sees, following re-exports."""
        seen = seen if seen is not None else set()
        if name in seen:
            return []
        seen.add(name)
        p = self.p(name)
        if self.kind.get(name) == "system":
            return []
        if p.get("stub") or self.kind.get(name) == "aconfig":
            return [os.path.join(self.out, "stubs", name, "include")]
        m = self.bp.module(name)
        out = [os.path.join(m.dir, d) for d in (p.get("export_include_dirs") or []) + (p.get("export_system_include_dirs") or [])]
        out += self.gen_incs.get(name, [])
        reexport = ("export_header_lib_headers", "export_shared_lib_headers", "export_static_lib_headers", "export_generated_headers")
        if name not in self.ov.get("no_reexport", []):
            reexport += ("whole_static_libs",)
        for k in reexport:
            for d in p.get(k) or []:
                d = d.split("#")[0]
                if d in self.drop:
                    continue
                if self.bp.module(d) or d in self.ov.get("stubs", {}):
                    out += self.exported_dirs(d, seen)
                elif d in self.gen_incs:
                    out += self.gen_incs[d]
        # header-only libraries also re-export what their header_libs export when asked
        return out

    def includes(self, name):
        p = self.p(name)
        m = self.bp.module(name)
        dirs = [m.dir]
        dirs += [os.path.join(m.dir, d) for d in (p.get("local_include_dirs") or [])]
        dirs += [os.path.join(m.dir, d) for d in (p.get("export_include_dirs") or [])]
        dirs += list(p.get("include_dirs") or [])
        for d in self.deps(name):
            if self.bp.module(d) or d in self.ov.get("stubs", {}):
                dirs += self.exported_dirs(d)
        for g in p.get("generated_headers") or []:
            dirs += self.gen_incs.get(g, [])
        dirs += self.ov.get("extra_includes", {}).get(name, [])
        dirs += self.ov.get("global_includes", [])
        dirs += [os.path.join(HERE, d) for d in self.per_os(self.ov.get("shim_includes", []))]
        seen, out = set(), []
        for d in dirs:
            path = d if os.path.isabs(d) else os.path.join(self.tree, d)
            if path not in seen:
                seen.add(path)
                out.append(path)
        return out

    # ---- generated sources

    def run(self, cmd, cwd=None):
        r = subprocess.run(cmd, shell=True, cwd=cwd or self.tree, capture_output=True, text=True, executable="/bin/bash")
        if r.returncode != 0:
            raise SystemExit(f"genrule failed: {cmd}\n{r.stderr[-3000:]}")
        return r.stdout

    def tool(self, name):
        """A python_binary_host's main file, or a tool_files path."""
        m = self.bp.module(name)
        if m is not None:
            p = self.bp._resolve(m, self.host, ())
            main = p.get("main") or (p.get("srcs") or [None])[0]
            return "python3 -I " + shlex.quote(os.path.join(self.tree, m.dir, main))
        return None

    def genrule(self, name, owner_dir=None):
        """Runs a genrule or gensrcs module; returns the files it made."""
        if name in self.gen_srcs:
            return self.gen_srcs[name]
        if name in self.ov.get("genrules", {}):
            spec = self.ov["genrules"][name]
            outs = getattr(self, "gen_" + spec["handler"])(name, spec)
            self.gen_srcs[name] = outs
            return outs
        m = self.bp.module(name)
        if m is None:
            raise SystemExit(f"unknown generated source {name}")
        p = self.bp._resolve(m, self.host, ())
        gen_dir = os.path.join(self.out, "gen", name)
        os.makedirs(gen_dir, exist_ok=True)
        srcs = bp.expand_srcs(self.bp, m.dir, p.get("srcs"), p.get("exclude_srcs") or (), self.host)
        srcs = [s for x in srcs for s in (self.genrule(x[1:]) if x.startswith(":") else [os.path.join(self.tree, x)])]
        cmd = p["cmd"]

        def locate(c):
            import re

            def sub(mm):
                arg = mm.group(1)
                if not arg:
                    t = (p.get("tools") or p.get("tool_files"))[0]
                    arg = t
                t = self.tool(arg)
                if t:
                    return t
                path = os.path.join(self.tree, m.dir, arg)
                return ("python3 -I " if arg.endswith(".py") else "") + shlex.quote(path)

            return re.sub(r"\$\(location ?([^)]*)\)", sub, c)

        cmd = locate(cmd).replace("$(genDir)", gen_dir)
        outs = []
        if m.type == "gensrcs":
            ext = p.get("output_extension")
            for s in srcs:
                rel = os.path.relpath(s, os.path.join(self.tree, m.dir)) if s.startswith(self.tree) else os.path.basename(s)
                o = os.path.join(gen_dir, os.path.join(m.dir, rel) if s.startswith(self.tree) else rel)
                if ext:
                    o = os.path.splitext(o)[0] + "." + ext
                os.makedirs(os.path.dirname(o), exist_ok=True)
                inp = os.path.relpath(s, self.tree) if s.startswith(self.tree) else s
                self.run(cmd.replace("$(in)", shlex.quote(inp)).replace("$(out)", shlex.quote(o)))
                outs.append(o)
        else:
            outs = [os.path.join(gen_dir, o) for o in p.get("out") or []]
            for o in outs:
                os.makedirs(os.path.dirname(o), exist_ok=True)
            c = cmd.replace("$(in)", " ".join(shlex.quote(s) for s in srcs)).replace("$(out)", " ".join(shlex.quote(o) for o in outs))
            self.run(c)
        self.gen_srcs[name] = outs
        hdr_dirs = p.get("export_include_dirs") or ["."]
        self.gen_incs[name] = [os.path.join(gen_dir, d) for d in hdr_dirs]
        return outs

    def gen_asm_defines(self, name, spec):
        """cpp-define-generator: compile asm_defines.cc to assembly, extract the #defines."""
        gen_dir = os.path.join(self.out, "gen", name)
        os.makedirs(gen_dir, exist_ok=True)
        src = os.path.join(self.tree, spec["src"])
        owner = spec["flags_from"]
        self.walk([owner], record=False)
        flags = " ".join(shlex.quote(x) for x in self.ov["art_cflags"]) + " " + " ".join(f for f in self.cflags(owner, src) if f != "-S") + " " + " ".join("-I" + shlex.quote(d) for d in self.includes(owner))
        s_file = os.path.join(gen_dir, "asm_defines.s")
        self.run(f"{self.cxx} {flags} -S -o {shlex.quote(s_file)} {shlex.quote(src)}")
        h = os.path.join(gen_dir, "asm_defines.h")
        self.run(f"python3 -I {shlex.quote(os.path.join(self.tree, spec['tool']))} {shlex.quote(s_file)} > {shlex.quote(h)}")
        self.gen_incs[name] = [gen_dir]
        return []

    def aconfig(self, name):
        """A cc_aconfig_library as a header whose flags all read false (no release config here)."""
        import re

        p = self.p(name)
        decl = self.bp.module(p["aconfig_declarations"])
        dp = self.bp._resolve(decl, self.host, ())
        d = os.path.join(self.out, "stubs", name, "include")
        os.makedirs(d, exist_ok=True)
        pkg = dp["package"]
        flags = []
        for src in dp.get("srcs") or []:
            with open(os.path.join(self.tree, decl.dir, src)) as f:
                flags += re.findall(r'flag\s*{[^}]*?name:\s*"([a-z0-9_]+)"', f.read(), re.S)
        c = pkg.replace(".", "_")
        ns = pkg.replace(".", "::")
        lines = ["#pragma once", "#include <stdbool.h>", "#ifdef __cplusplus", f"namespace {ns} {{"]
        lines += [f"constexpr inline bool {fl}() {{ return false; }}" for fl in flags]
        lines += ["}", 'extern "C" {', "#endif"]
        lines += [f"static inline bool {c}_{fl}(void) {{ return false; }}" for fl in flags]
        lines += [f"#define {c.upper()}_{fl.upper()} false" for fl in flags]
        lines += ["#ifdef __cplusplus", "}", "#endif", ""]
        with open(os.path.join(d, c + ".h"), "w") as f:
            f.write("\n".join(lines))
        self.gen_incs[name] = [d]

    # ---- flags

    def cflags(self, name, src):
        p = self.p(name)
        g = self.ov["global"]
        f = list(g["cflags"]) + list(g.get(self.host.os, {}).get("cflags", []))
        f += os.environ.get("HOST_ART_CFLAGS", "").split()  # experiments: -DART_HEAP_WINDOW=1 on Linux
        f += [x for x in (p.get("cflags") or []) if x not in self.ov.get("bad_flags", [])]
        if src.endswith((".cc", ".cpp")):
            f += list(g["cppflags"])
            f += [x for x in (p.get("cppflags") or []) if x not in self.ov.get("bad_flags", [])]
            if p.get("rtti"):
                f = [x for x in f if x != "-fno-rtti"]
        elif src.endswith(".c"):
            f += list(g["conlyflags"]) + list(p.get("conlyflags") or [])
        else:
            f += list(p.get("asflags") or [])
        extra = []
        if src.endswith((".c", ".cc", ".cpp")):
            # flags for C and C++ only (a force-included header), never assembly
            extra = list(g.get(self.host.os, {}).get("c_cxx_flags", []))
            extra = [x.replace("{shims}", HERE) for x in extra]
            extra += self.per_os(self.ov.get("extra_cflags", {}).get(name, []))
        m = self.bp.module(name)
        if m is not None and m.type.startswith("art_cc"):
            f = list(self.ov["art_cflags"]) + f
        # __FILE__ in a log line or a check names the source, not this machine's directories.
        f += [f"-ffile-prefix-map={d}/=" for d in (self.out, self.tree, HERE)]
        return [shlex.quote(y) for x in f for y in (shlex.split(x) if " " in x and not x.startswith("-D") else [x])] + [shlex.quote(x) for x in extra]

    # ---- ninja

    def write(self, roots):
        self.cc = os.environ.get("CC") or self.ov["cc"][self.host.os]
        self.cxx = os.environ.get("CXX") or self.ov["cxx"][self.host.os]
        self.walk(roots)
        # stubs and handler genrules first, so their include dirs exist
        for n in self.order:
            if self.kind.get(n) == "stub":
                self.genrule(n)
        for n in self.order:
            if self.kind.get(n) in ("stub", "system", "aconfig"):
                continue
            for g in self.p(n).get("generated_headers") or []:
                self.genrule(g)
        lines = [
            f"cc = {self.cc}",
            f"cxx = {self.cxx}",
            "rule cc\n  command = $cc -MD -MF $out.d $flags -c $in -o $out\n  depfile = $out.d\n  deps = gcc\n  description = CC $out",
            "rule cxx\n  command = $cxx -MD -MF $out.d $flags -c $in -o $out\n  depfile = $out.d\n  deps = gcc\n  description = CXX $out",
            f"rule ar\n  command = rm -f $out && {self.ov['ar'][self.host.os]} $out $in\n  description = AR $out",
            # Mach-O's assembler takes no ELF directives: darwin_asm.py preprocesses and rewrites
            f"rule darwin_asm\n  command = python3 -I {shlex.quote(os.path.join(HERE, 'darwin_asm.py'))} --cc $cc --out $out --depfile $out.d -- $flags -c $in\n  depfile = $out.d\n  deps = gcc\n  description = AS $out",
            "rule so\n  command = $cxx -shared -o $out $in $libs $ldflags\n  description = SO $out",
            "rule bin\n  command = $cxx -o $out $in $libs $ldflags\n  description = LINK $out",
            "rule alias\n  command = ln -sf $$(basename $in) $out\n  description = LN $out",
        ]
        outputs = {}
        for n in self.order:
            k = self.kind[n]
            if k in ("headers", "stub", "aconfig"):
                continue
            p = self.p(n)
            m = self.bp.module(n)
            srcs = bp.expand_srcs(self.bp, m.dir, p.get("srcs"), p.get("exclude_srcs") or (), self.host)
            files = []
            for s in srcs:
                if s.startswith(":"):
                    files += self.genrule(s[1:])
                else:
                    files.append(os.path.join(self.tree, s))
            for g in p.get("generated_sources") or []:
                files += self.genrule(g)
            for g in p.get("generated_headers") or []:
                self.genrule(g)
            files += [os.path.join(self.tree, s) for s in self.per_os(self.ov.get("extra_srcs", {}).get(n, []))]
            drop = set(self.per_os(self.ov.get("drop_srcs", {}).get(n, [])))
            files = list(dict.fromkeys(f for f in files if f.endswith(CC_EXT) and os.path.relpath(f, self.tree) not in drop))
            incs = " ".join("-I" + q(d) for d in self.includes(n))
            objs = []
            for f in files:
                rel = os.path.relpath(f, self.tree) if f.startswith(self.tree) else os.path.relpath(f, self.out)
                o = os.path.join("obj", n, rel + ".o")
                rule = "cc" if f.endswith((".c", ".S", ".s")) else "cxx"
                # ART's x86_64 assembly still has its Darwin support; its arm64 assembly does not
                if self.host.os == "darwin" and self.host.arch == "arm64" and f.endswith((".S", ".s")):
                    rule = "darwin_asm"
                flags = " ".join(self.cflags(n, f))
                lines.append(f"build {q(o)}: {rule} {q(f)}\n  flags = {flags} {incs}")
                objs.append(o)
            outputs[n] = objs
        # archives, shared libraries, binaries
        def link_inputs(n, seen=None):
            """Static archives (whole first) and shared libs a link of `n` needs."""
            whole, static, shared = [], [], []
            p = self.p(n)
            for d in p.get("whole_static_libs") or []:
                d = d.split("#")[0]
                if d in outputs or self.kind.get(d) == "stub":
                    whole.append(d)
            for d in p.get("static_libs") or []:
                d = d.split("#")[0]
                if d in outputs or self.kind.get(d) == "stub":
                    static.append(d)
            for d in p.get("shared_libs") or []:
                d = d.split("#")[0]
                if d in outputs or self.kind.get(d) == "stub":
                    shared.append(d)
            return whole, static, shared

        def archive(n):
            return f"lib/{n}.a"

        def sofile(n):
            return f"lib/{n}{self.ov['so_ext'][self.host.os]}"

        def static_closure(n, seen):
            """Static libs reachable through static/whole deps, which a final link must include."""
            out = []
            w, s, _ = link_inputs(n)
            for d in w + s:
                if d in seen:
                    continue
                seen.add(d)
                out.append(d)
                out += static_closure(d, seen)
            return out

        def system_flags(n, seen):
            out = []
            p = self.p(n)
            for k in ("shared_libs", "static_libs", "whole_static_libs"):
                for d in p.get(k) or []:
                    d = d.split("#")[0]
                    if self.kind.get(d) == "system":
                        out += self.ov["system_libs"][d].get(self.host.os, [])
                    elif d not in seen and self.kind.get(d) in ("static", "both") and k != "shared_libs":
                        seen.add(d)
                        out += system_flags(d, seen)
            return out

        def shared_closure(n, seen):
            out = []
            w, s, sh = link_inputs(n)
            for d in sh:
                if d not in out:
                    out.append(d)
            for d in w + s:
                if d in seen:
                    continue
                seen.add(d)
                for x in shared_closure(d, seen):
                    if x not in out:
                        out.append(x)
            return out

        for n in self.order:
            k = self.kind[n]
            if k in ("headers", "aconfig"):
                continue
            objs = outputs.get(n, [])
            if k == "stub":
                continue
            if k in ("static", "both"):
                lines.append(f"build {archive(n)}: ar {' '.join(q(o) for o in objs)}")
            if k in ("shared", "both", "binary"):
                w, s, sh = link_inputs(n)
                statics = [d for d in static_closure(n, set()) if d not in w and d in outputs]
                shareds = [d for d in shared_closure(n, set()) if d in outputs and self.kind.get(d) in ("shared", "both")]
                ws = [archive(d) for d in w if d in outputs]
                libs = ""
                if ws:
                    tmpl = self.ov["whole_archive"][self.host.os]
                    if tmpl.startswith("{each:"):
                        prefix = tmpl[len("{each:"):-1]
                        libs += " ".join(prefix + w for w in ws) + " "
                    else:
                        libs += tmpl.format(" ".join(ws)) + " "
                libs += " ".join(archive(d) for d in statics) + " "
                libs += " ".join(sofile(d) for d in shareds)
                ldflags = " ".join(self.ov["global"]["ldflags"] + self.ov["global"].get(self.host.os, {}).get("ldflags", []))
                ldflags += " " + " ".join(self.per_os(self.ov.get("extra_ldflags", {}).get(n, [])) + sorted(set(system_flags(n, set()))))
                implicit = " ".join([archive(d) for d in w + statics if d in outputs] + [sofile(d) for d in shareds])
                out = sofile(n) if k != "binary" else f"bin/{n}"
                rule = "so" if k != "binary" else "bin"
                if rule == "so":
                    ldflags += " " + self.ov["soname"][self.host.os].format(os.path.basename(out))
                lines.append(f"build {out}: {rule} {' '.join(q(o) for o in objs)} | {implicit}\n  libs = {libs}\n  ldflags = {ldflags}")
                if rule == "so" and self.host.os == "darwin":
                    # ART and libcore dlopen "libfoo.so" by name; dyld takes a Mach-O under any name
                    lines.append(f"build lib/{n}.so: alias {out}")
        os.makedirs(self.out, exist_ok=True)
        with open(os.path.join(self.out, "build.ninja"), "w") as f:
            f.write("\n".join(lines) + "\n")
        with open(os.path.join(self.out, "modules.txt"), "w") as f:
            for n in self.order:
                f.write(f"{n}\t{self.kind[n]}\t{len(outputs.get(n, []))}\n")
        for note in self.notes:
            print(note)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--tree", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--os", default="linux_glibc")
    ap.add_argument("--arch", default="x86_64")
    ap.add_argument("--overrides", default=os.path.join(HERE, "overrides.json"))
    ap.add_argument("targets", nargs="+")
    a = ap.parse_args()
    with open(a.overrides) as f:
        ov = json.load(f)
    host = bp.Host(a.os, a.arch, {tuple(json.loads(k)): v for k, v in ov.get("select", {}).items()})
    Gen(a.tree, a.out, host, ov).write(a.targets)


if __name__ == "__main__":
    main()
