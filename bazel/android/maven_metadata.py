"""Reads what a Maven artifact's repository says about it: its dependencies and its POM.

For scripts/ondevice-bazel-pin.py (docs/bazel.md "On-device Android"), which picks the versions
Bazel pins. An artifact published by Gradle has a module file (.module) beside its POM, and AndroidX
and Compose say things only there: which artifact is a Multiplatform library's Android one, and the
constraints that keep a group's artifacts on one version. Everything else has a POM alone.
"""

import json
import re
import urllib.error
import urllib.request
import xml.etree.ElementTree as ET

REPOSITORIES = ["https://maven.google.com", "https://repo1.maven.org/maven2"]


class NotFound(Exception):
    """No repository has the artifact."""


def fetch(coordinate, ext):
    """The bytes of g:a:v's .pom or .module, or None when no repository has it."""
    group, artifact, version = coordinate.split(":")
    path = f"{group.replace('.', '/')}/{artifact}/{version}/{artifact}-{version}.{ext}"
    for repo in REPOSITORIES:
        for attempt in range(3):
            try:
                with urllib.request.urlopen(f"{repo}/{path}", timeout=60) as r:
                    return r.read()
            except urllib.error.HTTPError as e:
                if e.code == 404:
                    break
                if attempt == 2:
                    raise
            except (urllib.error.URLError, TimeoutError):
                if attempt == 2:
                    raise
    return None


def version_key(v):
    """Orders versions as Gradle does, for the ones Maven artifacts here have."""
    parts = []
    for tok in re.split(r"[.\-+]", v):
        if tok.isdigit():
            parts.append((2, int(tok), ""))
        else:
            m = re.match(r"^([a-zA-Z]+)(\d*)$", tok)
            qual = {"alpha": -4, "a": -4, "beta": -3, "b": -3, "rc": -2, "cr": -2, "m": -5, "snapshot": -6}
            if m and m.group(1).lower() in qual:
                parts.append((qual[m.group(1).lower()], int(m.group(2) or 0), ""))
            else:
                parts.append((1, 0, tok))
    return parts + [(0, 0, "")]


def floor(version):
    """The lowest version a requirement accepts: `1.2`, `[1.2]` and `[1.2,2.0)` all give 1.2."""
    version = (version or "").strip()
    if version[:1] in "[(":
        version = version[1:].rstrip("])").split(",")[0].strip()
    return version


class Pom:
    """A POM with its parents applied."""

    def __init__(self, repo, coordinate):
        self.group, self.artifact, self.version = coordinate.split(":")
        self.repo = repo
        data = repo.raw(coordinate, "pom")
        if data is None:
            raise NotFound(coordinate)
        self.gradle_metadata = b"published-with-gradle-metadata" in data
        root = ET.fromstring(data)
        for e in root.iter():  # drop the namespace
            e.tag = e.tag.split("}", 1)[-1]
        self.root = root
        p = root.find("parent")
        self.parent = repo.pom(":".join(text(p, t) for t in ("groupId", "artifactId", "version"))) if p is not None else None

    def properties(self):
        props = dict(self.parent.properties()) if self.parent else {}
        props.update({e.tag: (e.text or "").strip() for e in self.root.findall("properties/*")})
        return props

    def expand(self, value):
        """`value` with its ${...} replaced."""
        props = dict(self.properties())
        for prefix in ("project.", "pom.", ""):
            props.update({prefix + "groupId": self.group, prefix + "artifactId": self.artifact, prefix + "version": self.version})
        if self.parent:
            props.update({"project.parent.version": self.parent.version, "project.parent.groupId": self.parent.group})
        for _ in range(8):
            new = re.sub(r"\$\{([^}]+)}", lambda m: props.get(m.group(1), m.group(0)), value)
            if new == value:
                break
            value = new
        return value

    def chain(self):
        """This POM, then its parents, nearest first."""
        p = self
        while p:
            yield p
            p = p.parent

    def first(self, path):
        """The nearest element at `path`, with the POM it is in."""
        for p in self.chain():
            e = p.root.find(path)
            if e is not None and (len(e) or (e.text or "").strip()):
                return e
        return None

    def managed(self):
        """dependencyManagement's versions, BOMs it imports included: {g:a: version}."""
        out = {}
        for p in self.chain():
            for d in p.root.findall("dependencyManagement/dependencies/dependency"):
                g, a, v = (self.expand(text(d, t)) for t in ("groupId", "artifactId", "version"))
                if text(d, "scope") == "import":
                    for ga, managed in self.repo.pom(f"{g}:{a}:{v}").managed().items():
                        out.setdefault(ga, managed)
                else:
                    out.setdefault(f"{g}:{a}", v)
        return out

    def dependencies(self):
        """(g:a, version) for each dependency an app that uses this one needs."""
        managed = None
        out = []
        for p in self.chain():
            for d in p.root.findall("dependencies/dependency"):
                if text(d, "scope") not in ("", "compile", "runtime") or text(d, "optional") == "true":
                    continue
                g, a, v = (self.expand(text(d, t)) for t in ("groupId", "artifactId", "version"))
                if not v:
                    managed = self.managed() if managed is None else managed
                    v = managed.get(f"{g}:{a}", "")
                out.append((f"{g}:{a}", floor(v)))
        return out


def text(element, tag):
    return (element.findtext(tag) or "").strip() if element is not None else ""


def module_requirements(module):
    """A Gradle module file's (dependencies, constraints, BOMs), each a list of (g:a, version), for an
    Android app: a library's Android variants, or its JVM ones when it has no other."""
    def platform(v):
        return v.get("attributes", {}).get("org.jetbrains.kotlin.platform.type", "")

    # A variant with a capability of another name is one a build asks for by it: kotlin-test's TestNG
    # half, a library's test fixtures.
    own = module.get("component", {}).get("module")
    libraries = [
        v for v in module.get("variants", [])
        if own in [c.get("name") for c in v.get("capabilities", [])] + ([] if v.get("capabilities") else [own])
        and v.get("attributes", {}).get("org.gradle.category", "library") == "library"
        and v.get("attributes", {}).get("org.gradle.usage", "java-runtime") in ("java-api", "java-runtime")
        and platform(v) in ("androidJvm", "jvm", "")
    ]
    android = [
        v for v in libraries
        if platform(v) == "androidJvm" or v.get("attributes", {}).get("org.gradle.jvm.environment") == "android"
    ]
    deps, constraints, boms = [], [], []
    for v in android or libraries:
        at = v.get("available-at")
        if at:
            deps.append((f"{at['group']}:{at['module']}", at["version"]))
        for kind, out in (("dependencies", deps), ("dependencyConstraints", constraints)):
            for d in v.get(kind, []):
                want = d.get("version", {})
                version = floor(want.get("strictly") or want.get("requires") or want.get("prefers"))
                is_bom = d.get("attributes", {}).get("org.gradle.category") in ("platform", "enforced-platform")
                (boms if is_bom else out).append((f"{d['group']}:{d['module']}", version))
    return deps, constraints, boms


class Repository:
    """The repositories, each file read once."""

    def __init__(self, read=fetch):
        self.read = read
        self.files = {}
        self.poms = {}
        self.asked = {}

    def raw(self, coordinate, ext):
        key = (coordinate, ext)
        if key not in self.files:
            self.files[key] = self.read(coordinate, ext)
        return self.files[key]

    def pom(self, coordinate):
        if coordinate not in self.poms:
            self.poms[coordinate] = Pom(self, coordinate)
        return self.poms[coordinate]

    def requirements(self, coordinate):
        """What g:a:v asks for: (dependencies, constraints), each a list of (g:a, version)."""
        if coordinate not in self.asked:
            self.asked[coordinate] = self.read_requirements(coordinate)
        return self.asked[coordinate]

    def read_requirements(self, coordinate):
        pom = self.pom(coordinate)
        module = self.raw(coordinate, "module") if pom.gradle_metadata else None
        if module is None:
            return pom.dependencies(), []
        deps, constraints, boms = module_requirements(json.loads(module))
        for ga, version in boms:
            constraints = constraints + sorted(self.pom(f"{ga}:{version}").managed().items())
        named = dict(constraints)
        return [(ga, version or named.get(ga, "")) for ga, version in deps], constraints
