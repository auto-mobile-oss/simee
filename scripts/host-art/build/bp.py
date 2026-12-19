"""A reader for Soong's Android.bp files, enough to build ART outside Soong.

Parses Blueprint (assignments, `+`, maps, lists, `select()`), collects every module of a tree,
and resolves one module's properties for a host: its defaults merged in order, then the
`target`, `arch`, `multilib` and ART `codegen` branches that apply. The build generator
(`gen.py`) asks it for sources, flags, include directories and dependencies.

No dependencies beyond the Python standard library. Run with `python3 -I`.
"""

from __future__ import annotations

import glob
import os
import re
from dataclasses import dataclass, field

TOKEN = re.compile(
    r"""
    (?P<ws>\s+|//[^\n]*|/\*.*?\*/)
  | (?P<str>"(?:[^"\\]|\\.)*"|`[^`]*`)
  | (?P<num>-?\d+)
  | (?P<ident>[A-Za-z_][A-Za-z0-9_.]*)
  | (?P<op>\+=|[{}\[\]():,=+@])
    """,
    re.S | re.X,
)


class ParseError(Exception):
    pass


def tokenize(text: str, path: str):
    pos, out = 0, []
    while pos < len(text):
        m = TOKEN.match(text, pos)
        if not m:
            line = text.count("\n", 0, pos) + 1
            raise ParseError(f"{path}:{line}: unexpected {text[pos:pos + 20]!r}")
        pos = m.end()
        kind = m.lastgroup
        if kind == "ws":
            continue
        val = m.group(kind)
        if kind == "str":
            val = val[1:-1].encode().decode("unicode_escape") if val[0] == '"' else val[1:-1]
        elif kind == "num":
            val = int(val)
        out.append((kind, val))
    out.append(("eof", None))
    return out


@dataclass
class Select:
    """An unresolved `select(condition, {cases})`; `Bp.value` picks a branch."""

    conds: list
    cases: list  # [(patterns tuple, value)]


@dataclass
class Bound:
    """A name an `any @ name` select pattern binds, standing for the matched value."""

    name: str


@dataclass
class Module:
    type: str
    props: dict
    dir: str  # tree-relative directory of the Android.bp


class Parser:
    def __init__(self, toks, path, variables):
        self.t, self.i, self.path, self.vars = toks, 0, path, variables

    def peek(self, k=0):
        return self.t[self.i + k]

    def eat(self, val=None):
        tok = self.t[self.i]
        if val is not None and tok[1] != val:
            raise ParseError(f"{self.path}: expected {val!r}, got {tok[1]!r}")
        self.i += 1
        return tok

    def file(self):
        mods = []
        while self.peek()[0] != "eof":
            kind, name = self.eat()
            nxt = self.peek()[1]
            if nxt in ("=", "+="):
                self.eat()
                v = self.expr()
                self.vars[name] = add(self.vars[name], v) if nxt == "+=" else v
            elif nxt in ("{", "("):
                close = "}" if nxt == "{" else ")"
                self.eat()
                props = self.props(close)
                mods.append(Module(name, props, ""))
            else:
                raise ParseError(f"{self.path}: unexpected {nxt!r} after {name}")
        return mods

    def props(self, close):
        out = {}
        while self.peek()[1] != close:
            _, key = self.eat()
            self.eat(":" if self.peek()[1] == ":" else "=")
            out[key] = self.expr()
            if self.peek()[1] == ",":
                self.eat()
        self.eat(close)
        return out

    def expr(self):
        v = self.atom()
        while self.peek()[1] == "+":
            self.eat()
            v = add(v, self.atom())
        return v

    def atom(self):
        kind, val = self.eat()
        if kind in ("str", "num"):
            return val
        if val == "[":
            items = []
            while self.peek()[1] != "]":
                items.append(self.expr())
                if self.peek()[1] == ",":
                    self.eat()
            self.eat("]")
            return items
        if val == "{":
            return self.props("}")
        if kind == "ident":
            if val in ("true", "false"):
                return val == "true"
            if val == "select":
                return self.select()
            if val == "unset":
                return None
            if val not in self.vars:
                raise ParseError(f"{self.path}: unknown variable {val}")
            return self.vars[val]
        raise ParseError(f"{self.path}: unexpected {val!r}")

    def select(self):
        self.eat("(")
        conds = []
        if self.peek()[1] == "(":
            self.eat("(")
            while self.peek()[1] != ")":
                conds.append(self.call())
                if self.peek()[1] == ",":
                    self.eat()
            self.eat(")")
        else:
            conds.append(self.call())
        self.eat(",")
        self.eat("{")
        cases = []
        while self.peek()[1] != "}":
            if self.peek()[1] == "(":
                self.eat("(")
                pats = []
                while self.peek()[1] != ")":
                    pats.append(self.pattern())
                    if self.peek()[1] == ",":
                        self.eat()
                self.eat(")")
            else:
                pats = [self.pattern()]
            self.eat(":")
            cases.append((tuple(pats), self.expr()))
            if self.peek()[1] == ",":
                self.eat()
        self.eat("}")
        if self.peek()[1] == ",":
            self.eat()
        self.eat(")")
        return Select(conds, cases)

    def call(self):
        _, fn = self.eat()
        self.eat("(")
        args = []
        while self.peek()[1] != ")":
            args.append(self.eat()[1])
            if self.peek()[1] == ",":
                self.eat()
        self.eat(")")
        return (fn, tuple(args))

    def pattern(self):
        kind, val = self.eat()
        if kind == "ident" and val == "any" and self.peek()[1] == "@":
            self.eat("@")
            _, name = self.eat()
            self.vars[name] = Bound(name)
            return ("any", name)
        if kind == "ident" and val in ("true", "false"):
            return val == "true"
        return val  # string, or the identifiers default / any


def buildable(module_type: str) -> bool:
    """Module types gen.py builds from; they win over same-named ndk_library, prebuilts, etc."""
    return module_type.startswith(("cc_library", "art_cc", "cc_binary", "cc_object", "cc_defaults", "genrule", "gensrcs", "filegroup", "cc_genrule", "cc_aconfig"))


def bind(v, binds):
    if isinstance(v, Bound):
        return binds.get(v.name)
    if isinstance(v, list):
        return [bind(x, binds) for x in v]
    if isinstance(v, dict):
        return {k: bind(x, binds) for k, x in v.items()}
    return v


def add(a, b):
    if a is None:
        return b
    if b is None:
        return a
    if isinstance(a, (Select, Bound, tuple)) or isinstance(b, (Select, Bound, tuple)):
        return ("+", a, b)
    if isinstance(a, dict) and isinstance(b, dict):
        out = dict(a)
        for k, v in b.items():
            out[k] = add(out.get(k), v) if k in out else v
        return out
    return a + b


def merge(base, over):
    """Soong's property merge: lists append, maps merge, scalars from `over` win."""
    out = dict(base)
    for k, v in over.items():
        if k in out and isinstance(out[k], list) and isinstance(v, list):
            out[k] = out[k] + v
        elif k in out and isinstance(out[k], dict) and isinstance(v, dict):
            out[k] = merge(out[k], v)
        else:
            out[k] = v
    return out


@dataclass
class Host:
    """What the build targets: `os` is linux_glibc or darwin, `arch` x86_64 or arm64."""

    os: str = "linux_glibc"
    arch: str = "x86_64"
    config: dict = field(default_factory=dict)  # select() answers: {("fn", args): value}

    def target_keys(self):
        keys = ["host", "not_windows"]
        if self.os == "linux_glibc":
            keys += ["linux", "linux_glibc", "glibc", "host_linux", "linux_glibc_" + self.arch, "linux_" + self.arch]
        else:
            keys += ["darwin", "darwin_" + self.arch]
        return keys


class Bp:
    def __init__(self, root: str):
        self.root = root
        self.modules: dict[str, Module] = {}
        self.dupes: dict[str, list[Module]] = {}

    def load(self, dirs):
        for top in dirs:
            for base, subdirs, files in os.walk(os.path.join(self.root, top), followlinks=True):
                subdirs[:] = [d for d in subdirs if not d.startswith(".") and d not in ("test", "tests")]
                if "Android.bp" not in files:
                    continue
                rel = os.path.relpath(base, self.root)
                variables: dict = {}
                mods = self._parse(os.path.join(base, "Android.bp"), variables)
                done: set[str] = set()
                while todo := [e for e in variables.get("build") or [] if e not in done]:
                    for extra in todo:  # an included file may name more includes
                        done.add(extra)
                        mods += self._parse(os.path.join(base, extra), variables)
                for m in mods:
                    m.dir = rel
                    name = m.props.get("name")
                    if isinstance(name, str):
                        old = self.modules.get(name)
                        if old is None or (not buildable(old.type) and buildable(m.type)):
                            self.modules[name] = m
                        else:
                            self.dupes.setdefault(name, []).append(m)

    @staticmethod
    def _parse(path, variables):
        with open(path, encoding="utf-8") as f:
            text = f.read()
        try:
            return Parser(tokenize(text, path), path, variables).file()
        except ParseError as e:
            print(f"skipping {e}")
            return []

    def value(self, v, host: Host):
        """Resolves select() and select concatenations to plain values."""
        if isinstance(v, Select):
            answers = tuple(host.config.get(c, None) for c in v.conds)
            for pats, val in v.cases:
                if all(p == "default" or isinstance(p, tuple) and a is not None or p == a for p, a in zip(pats, answers)):
                    binds = {p[1]: a for p, a in zip(pats, answers) if isinstance(p, tuple)}
                    return self.value(bind(val, binds), host)
            return None
        if isinstance(v, tuple) and v and v[0] == "+":
            return add(self.value(v[1], host), self.value(v[2], host))
        if isinstance(v, dict):
            return {k: self.value(x, host) for k, x in v.items()}
        if isinstance(v, list):
            out = []
            for x in v:
                x = self.value(x, host)
                if isinstance(x, list):
                    out += x
                elif x is not None:
                    out.append(x)
            return out
        return v

    def module(self, name: str) -> Module | None:
        return self.modules.get(name.split("#")[0])

    def resolve(self, name: str, host: Host, extra_codegen=("arm64", "x86_64")) -> dict:
        """The module's properties for `host`, with defaults and branches folded in."""
        m = self.module(name)
        if m is None:
            raise KeyError(name)
        return self._resolve(m, host, extra_codegen)

    def _resolve(self, m: Module, host: Host, codegen) -> dict:
        props = self.value(m.props, host)
        base = {}
        for d in props.get("defaults", []) or []:
            dm = self.module(d)
            if dm is None:
                continue
            base = merge(base, self._resolve(dm, host, codegen))
        props = merge(base, {k: v for k, v in props.items() if k != "defaults"})
        return fold(props, host, codegen)


def fold(props: dict, host: Host, codegen) -> dict:
    out = {k: v for k, v in props.items() if k not in ("target", "arch", "multilib", "codegen")}
    branches = []
    target = props.get("target") or {}
    for key in host.target_keys():
        if key in target:
            branches.append(target[key])
    arch = props.get("arch") or {}
    if host.arch in arch:
        branches.append(arch[host.arch])
    multilib = props.get("multilib") or {}
    if "lib64" in multilib:
        branches.append(multilib["lib64"])
    cg = props.get("codegen") or {}
    for c in codegen:
        if c in cg:
            branches.append(cg[c])
    for b in branches:
        if isinstance(b, dict):
            out = merge(out, fold(b, host, codegen))
    return out


def expand_srcs(bp: Bp, mdir: str, srcs, excludes=(), host: Host | None = None) -> list[str]:
    """Tree-relative paths of a module's srcs: globs expanded, `:filegroup` references followed."""
    out = []
    root = bp.root
    for s in srcs or []:
        if s.startswith(":"):
            fg = bp.module(s[1:])
            if fg is None or fg.type not in ("filegroup", "cc_genrule", "genrule"):
                out.append(s)  # generated: the caller handles it
                continue
            fp = bp._resolve(fg, host or Host(), ())
            if fg.type == "filegroup":  # srcs are relative to the module's dir; `path` only names outputs
                out += expand_srcs(bp, fg.dir, fp.get("srcs"), fp.get("exclude_srcs") or (), host)
            else:
                out.append(s)
            continue
        pat = os.path.join(root, mdir, s)
        if any(ch in s for ch in "*?["):
            hits = sorted(glob.glob(pat, recursive=True))
            out += [os.path.relpath(h, root) for h in hits]
        else:
            out.append(os.path.normpath(os.path.join(mdir, s)))
    ex = set(expand_srcs(bp, mdir, [e for e in excludes if not e.startswith(":")], (), host)) if excludes else set()
    return [p for p in out if p not in ex]
