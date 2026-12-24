#!/usr/bin/env python3
"""Pins the on-device Android build's Maven artifacts for Bazel, and bumps them.

    scripts/ondevice-bazel-pin.py GROUP:ARTIFACT:VERSION...   # bump (or add) these, then re-pin
    scripts/ondevice-bazel-pin.py androidx.compose:compose-bom:VERSION   # every artifact a BOM names
    scripts/ondevice-bazel-pin.py            # re-pin after a BUILD.bazel starts or stops using one
    scripts/ondevice-bazel-pin.py --no-repin ...   # only the list of versions (no Bazel)
    scripts/ondevice-bazel-pin.py --check    # fail when the files disagree (offline, no Bazel)

ondevice/android/maven.MODULE.bazel is where the versions are. It lists every artifact the build
uses, the transitive ones too, with `version_conflict_policy = "pinned"`: rules_jvm_external's
resolver picks the nearest version of a transitive dependency, not the highest as Gradle does, and
can't reconcile AndroidX's exact ranges. So this resolves instead: from the artifacts the BUILD files
name (`@maven//:...`), it follows what each one's module file or POM asks for, raises an artifact to
the highest version anything asks for, adds the ones a new version needs and drops the ones nothing
reaches. A bump takes the group's other artifacts at the same version along, and lowers nothing else. maven_install.json is the lock Bazel then writes, and
protoviewer/notices.json the third-party notices of what that app packages, from the POMs.

While the Gradle build is here (#4732), its version catalog has to agree: a bump rewrites
gradle/libs.versions.toml too, and --check compares the two (docs/bazel.md "On-device Android").
"""

import argparse
import json
import os
import re
import subprocess
import sys
import tomllib
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "bazel" / "android"))
sys.dont_write_bytecode = True

from maven_metadata import NotFound, Repository, version_key  # noqa: E402
from notices import notice, read_overrides, shown_artifacts  # noqa: E402

ANDROID = ROOT / "ondevice" / "android"
OUT = ANDROID / "maven.MODULE.bazel"
LOCK = ANDROID / "maven_install.json"
# The apps with a licenses screen: the package whose :notices_artifacts lists what the app packages, and
# its notices.json, which Bazel checks against that list as it builds the app (bazel/android/notices.bzl).
NOTICES = ["ondevice/android/protoviewer"]
CATALOG = ANDROID / "gradle" / "libs.versions.toml"

# Kotlin's own artifacts follow the compiler Bazel uses (kotlinc_version in
# ondevice/android/android.MODULE.bazel), whatever asks for another version.
KOTLIN = re.compile(r"^org\.jetbrains\.kotlin:kotlin-(stdlib|stdlib-jdk7|stdlib-jdk8|stdlib-common|reflect|test|test-junit|test-junit5|annotations-jvm|compose-compiler-plugin-embeddable)$")

# Where the version isn't the highest anything asks for. listenablefuture
# 9999.0-empty-to-avoid-conflict-with-guava is an empty jar for use only beside Guava (in the
# Robolectric tests); the APKs without Guava get 1.0's ListenableFuture.
PREFER = {"com.google.guava:listenablefuture": "1.0"}

# Artifacts Bazel must not list: the Robolectric android-all jars, which come from
# rules_robolectric's repositories, one per SDK (//bazel/android:defs.bzl), and BOMs, which are only
# version lists.
SKIP = re.compile(r"^org\.robolectric:android-all|-bom$")


def kotlin_version():
    call = re.search(r"kotlinc_version\((.*?)\n\)", (ANDROID / "android.MODULE.bazel").read_text(), re.S)
    return re.search(r'version = "([^"]+)"', call.group(1)).group(1)


def read_pins(text):
    """maven.MODULE.bazel's {g:a: version}."""
    block = text[text.index("    artifacts = [") : text.index("\n    ],")]
    return dict(c.rsplit(":", 1) for c in re.findall(r'^        "([^"]+)",$', block, re.M))


def named_labels():
    """The artifacts the BUILD files name: {label's name: a file that names it}."""
    out = {}
    files = [f for d in (ROOT / "ondevice", ROOT / "bazel") for f in sorted(d.rglob("BUILD.bazel")) + sorted(d.rglob("*.bzl"))]
    for f in files:
        for name in re.findall(r"@maven//:([A-Za-z0-9_]+)", f.read_text()):
            out.setdefault(name, f.relative_to(ROOT))
    return out


def label_name(ga):
    return re.sub(r"[.:\-]", "_", ga)


def siblings(pins, ga):
    """The artifacts a bump of `ga` takes along: its group's others at the same version (Coil's
    coil-compose and coil-network-okhttp), which are released together."""
    group = ga.split(":")[0]
    return [other for other, version in pins.items() if ga in pins and other.split(":")[0] == group and version == pins[ga]]


def has(repo, coordinate):
    try:
        return bool(repo.pom(coordinate))
    except NotFound:
        return False


def resolve(pins, roots, repo, kotlin):
    """The artifacts reachable from `roots`, each at `pins`' version or the highest one asked for.

    Returns ({g:a: version}, {g:a: who asked for the version it was raised to or added at}).
    """
    versions, why = dict(pins), {}

    def fixed(ga):
        return kotlin if KOTLIN.match(ga) else PREFER.get(ga)

    def want(ga, version, by):
        have = fixed(ga) or versions.get(ga)
        if have is None or (version and not fixed(ga) and version_key(version) > version_key(have)):
            versions[ga], why[ga] = version, by
            return True
        versions[ga] = have
        return False

    while True:
        raised, seen, level, constraints = False, set(roots), sorted(roots), []
        while level:
            for ga in level:
                if not versions.get(ga) and not fixed(ga):
                    raise SystemExit(f"{ga} has no version ({why.get(ga, 'a BUILD file')} asks for it): name one (GROUP:ARTIFACT:VERSION)")
                versions[ga] = fixed(ga) or versions[ga]
            coordinates = [f"{ga}:{versions[ga]}" for ga in level]
            with ThreadPoolExecutor(16) as pool:
                found = list(pool.map(repo.requirements, coordinates))
            level = []
            for by, (deps, constrained) in zip(coordinates, found):
                constraints += [(ga, v, by) for ga, v in constrained]
                for ga, version in deps:
                    if SKIP.search(ga):
                        continue
                    raised |= want(ga, version, by)
                    if ga not in seen:
                        seen.add(ga)
                        level.append(ga)
        for ga, version, by in constraints:
            if ga in seen:
                raised |= want(ga, version, by)
        if not raised:
            return {ga: versions[ga] for ga in sorted(seen)}, why


def label(ga):
    return "@maven//:" + label_name(ga)


def variants(artifacts):
    """Multiplatform roots redirected to the Android variant, for the APKs.

    A Kotlin Multiplatform library's module file says which artifact is its Android variant.
    Bazel reads POMs, where a root (org.jetbrains.compose.ui:ui) depends on every platform's
    variant (skiko, ui-uikit) or on the JVM one (okhttp-jvm, window-core-jvm). Every root whose
    -android variant is listed, and that root's -jvm variant, point at the -android one, so
    one copy of each class goes in an APK.
    """
    gas = {a.rsplit(":", 1)[0] for a in artifacts}
    out = {}
    for ga in sorted(gas):
        if ga.endswith("-android"):
            root = ga[: -len("-android")]
            for other in (root, root + "-jvm"):
                if other not in gas or other == root:
                    out[other] = ga
    # A root with only a -jvm variant (mockk) is a JVM test library: point it at that.
    for ga in sorted(gas):
        if ga.endswith("-jvm"):
            root = ga[: -len("-jvm")]
            if root in gas and root not in out and root + "-android" not in gas:
                out[root] = ga
    return out


def render(pins):
    artifacts = sorted(f"{ga}:{v}" for ga, v in pins.items())
    lines = [
        "# The on-device Android build's Maven artifacts and their versions (docs/bazel.md \"On-device",
        "# Android\"): every artifact the BUILD files name, and every one those need. To bump or add one:",
        "#     scripts/ondevice-bazel-pin.py GROUP:ARTIFACT:VERSION",
        "# It writes this file and its lock, maven_install.json; an edit by hand skips what the new",
        "# version needs.",
        "",
        'maven = use_extension("@rules_jvm_external//:extensions.bzl", "maven")',
        "maven.install(",
        '    name = "maven",',
        '    aar_import_bzl_label = "@rules_android//rules:rules.bzl",',
        "    artifacts = [",
    ]
    lines += [f'        "{a}",' for a in artifacts]
    lines += [
        "    ],",
        "    fail_if_repin_required = True,",
        '    lock_file = "//ondevice/android:maven_install.json",',
        "    repositories = [",
        '        "https://maven.google.com",',
        '        "https://repo1.maven.org/maven2",',
        "    ],",
        '    resolver = "coursier",',
        "    use_starlark_android_rules = True,",
        '    version_conflict_policy = "pinned",',
        ")",
        'use_repo(maven, "maven")',
        "",
        "# Multiplatform roots and their -jvm variants, redirected to the -android variant",
        "# (scripts/ondevice-bazel-pin.py, variants()).",
    ]
    for coords, target in variants(artifacts).items():
        lines += [
            "maven.override(",
            '    name = "maven",',
            f'    coordinates = "{coords}",',
            f'    target = "{label(target)}",',
            ")",
        ]
    lines.append("")
    return "\n".join(lines)


def catalog_versions(text):
    """The version catalog's libraries the modules Bazel builds use: {g:a: (version, its [versions] key or None)}."""
    catalog = tomllib.loads(text)
    used = set()
    for f in ANDROID.rglob("build.gradle.kts"):
        if not (f.parent / "BUILD.bazel").exists():
            continue
        used.update(re.findall(r"\blibs\.([A-Za-z0-9.]+)", f.read_text()))
    aliases = {a for a in catalog["libraries"] if a.replace("-", ".") in used}
    for bundle, members in catalog.get("bundles", {}).items():
        if "bundles." + bundle.replace("-", ".") in used:
            aliases.update(members)
    out = {}
    for alias in sorted(aliases):
        lib = catalog["libraries"][alias]
        ga, version = lib.get("module") or f"{lib['group']}:{lib['name']}", lib.get("version")
        if isinstance(version, dict):
            out[ga] = (catalog["versions"][version["ref"]], version["ref"])
        elif version:
            out[ga] = (version, None)
    return out


def catalog_drift(text, pins, boms=None):
    """The catalog's libraries at another version than Bazel's: [(g:a, its version, Bazel's, key)]."""
    want = {**pins, **(boms or {})}
    return [
        (ga, version, want[ga], key)
        for ga, (version, key) in catalog_versions(text).items()
        if ga in want and want[ga] != version and not KOTLIN.match(ga)
    ]


def update_catalog(text, pins, boms):
    for _, _, version, key in catalog_drift(text, pins, boms):
        if key:
            text = re.sub(rf'(?m)^({re.escape(key)}\s*=\s*)"[^"]*"', rf'\g<1>"{version}"', text)
    return text


def problems(module, lock, labels, catalog):
    """What --check fails on: maven.MODULE.bazel against its lock, the BUILD files and the catalog."""
    out = []
    pins = read_pins(module)
    if module != render(pins):
        out.append("maven.MODULE.bazel is not as this script writes it (its order or its overrides)")
    # The lock marks the artifacts pinned here; the others are ones Coursier found itself, or another
    # Bazel module asked for.
    listed = {}
    for coordinate, _, _, *info in lock["artifacts"]:
        if info and any(r.get("force_version") for r in info[0].get("requests", [])):
            group, artifact, version = coordinate.split("@")[0].split(":")[:3]
            listed[f"{group}:{artifact}"] = version
    for ga in sorted(pins.keys() | listed.keys()):
        if pins.get(ga) != listed.get(ga):
            out.append(f"{ga} is {pins.get(ga, 'not listed')} in maven.MODULE.bazel and {listed.get(ga, 'not listed')} in maven_install.json")
    names = {label_name(ga) for ga in pins}
    out += [f"{where} names @maven//:{name}, which maven.MODULE.bazel doesn't list" for name, where in sorted(labels.items()) if name not in names]
    for ga, theirs, ours, _ in catalog_drift(catalog, pins):
        out.append(f"{ga} is {ours} in maven.MODULE.bazel and {theirs} in gradle/libs.versions.toml")
    return out


def write_notices(repo):
    """Each app's notices.json, from its artifacts' POMs."""
    overrides = read_overrides(OUT.read_text())
    for package in NOTICES:
        target = f"//{package}:notices_artifacts"
        subprocess.run(["bazel", "build", "--config=android", target], cwd=ROOT, check=True)
        listed = (ROOT / "bazel-bin" / package / "notices_artifacts.txt").read_text().split()
        shown = shown_artifacts(listed, overrides)
        with ThreadPoolExecutor(16) as pool:
            poms = list(pool.map(repo.pom, [f"{ga}:{v}" for ga, v in sorted(shown.items())]))
        text = json.dumps({"libraries": [notice(p) for p in poms]}, ensure_ascii=False, indent=1)
        (ROOT / package / "notices.json").write_text(text + "\n")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("bumps", nargs="*", metavar="GROUP:ARTIFACT:VERSION")
    p.add_argument("--check", action="store_true")
    p.add_argument("--no-repin", action="store_true")
    args = p.parse_args()
    before = OUT.read_text()
    if args.check:
        if args.bumps:
            p.error("--check takes no artifacts")
        found = problems(before, json.loads(LOCK.read_text()), named_labels(), CATALOG.read_text())
        for problem in found:
            print(f"ondevice-bazel-pin: {problem}", file=sys.stderr)
        if found:
            print("ondevice-bazel-pin: run scripts/ondevice-bazel-pin.py (docs/bazel.md \"On-device Android\")", file=sys.stderr)
        return 1 if found else 0

    repo = Repository()
    old = read_pins(before)
    pins, named, boms = dict(old), set(), {}
    for coordinate in args.bumps:
        if not re.fullmatch(r"[^:\s]+:[^:\s]+:[^:\s]+", coordinate):
            p.error(f"{coordinate}: want GROUP:ARTIFACT:VERSION")
        ga, version = coordinate.rsplit(":", 1)
        try:
            if ga.endswith("-bom"):
                boms[ga] = version
                pins.update({k: v for k, v in repo.pom(coordinate).managed().items() if k in pins})
                continue
            repo.pom(coordinate)
        except NotFound:
            p.error(f"{coordinate}: no repository has it")
        if KOTLIN.match(ga):
            p.error(f"{ga} follows kotlinc_version in ondevice/android/android.MODULE.bazel")
        pins.update({sibling: version for sibling in siblings(old, ga) if has(repo, f"{sibling}:{version}")})
        pins[ga] = version
        named.add(ga)
    by_label = {label_name(ga): ga for ga in pins}
    labels = named_labels()
    unknown = [f"{where} names @maven//:{name}: add it (GROUP:ARTIFACT:VERSION)" for name, where in labels.items() if name not in by_label]
    if unknown:
        p.error("\n".join(unknown))
    new, why = resolve(pins, {by_label[n] for n in labels} | named, repo, kotlin_version())
    for ga in sorted(old.keys() | new.keys()):
        if old.get(ga) != new.get(ga):
            by = f"  ({why[ga]} asks for it)" if ga in why and ga in new else ""
            print(f"{ga}  {old.get(ga, 'new')} -> {new.get(ga, 'dropped')}{by}", file=sys.stderr)
    for ga in named:
        if new[ga] != pins[ga]:
            print(f"note: {ga} stays at {new[ga]}: {why[ga]} asks for it", file=sys.stderr)
    OUT.write_text(render(new))
    catalog = CATALOG.read_text()
    updated = update_catalog(catalog, new, boms)
    if updated != catalog:
        CATALOG.write_text(updated)
        print(f"updated {CATALOG.relative_to(ROOT)}", file=sys.stderr)
    if not args.no_repin:
        subprocess.run(["bazel", "run", "@maven//:pin"], cwd=ROOT, env=dict(os.environ, REPIN="1"), check=True)
        write_notices(repo)
    return 0


if __name__ == "__main__":
    sys.exit(main())
