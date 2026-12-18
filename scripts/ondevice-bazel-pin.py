#!/usr/bin/env python3
"""Pins the on-device Android build's Maven artifacts for Bazel to the versions Gradle resolves.

    scripts/ondevice-bazel-pin.py            # rewrite ondevice/android/maven.MODULE.bazel and repin
    scripts/ondevice-bazel-pin.py --check    # fail if the list is stale (no repin)
    scripts/ondevice-bazel-pin.py --no-repin # rewrite the list only

Gradle stays the source of truth for versions (ondevice/android/gradle/libs.versions.toml). This
runs Gradle's resolution for every module's debug and unit-test classpaths
(ondevice/android/bazel/resolved-deps.init.gradle), takes each artifact at the highest version any
module resolves, and lists every one of them in maven.MODULE.bazel with
`version_conflict_policy = "pinned"`. rules_jvm_external's resolver picks the nearest version of a
transitive dependency, not the highest as Gradle does, and can't reconcile AndroidX's exact
ranges; pinning the whole resolved set makes the two builds agree (docs/bazel.md "On-device
Android").

It also copies ProtoViewer's third-party notices, which the AboutLibraries Gradle plugin generates
(in strict mode: an unreviewed license fails it), to ondevice/android/protoviewer/bazel/, where
Bazel's build packages them as res/raw/aboutlibraries.json.
"""

import argparse
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ANDROID = ROOT / "ondevice" / "android"
OUT = ANDROID / "maven.MODULE.bazel"
LICENSES = ANDROID / "protoviewer" / "bazel" / "res" / "raw" / "aboutlibraries.json"
LICENSES_GRADLE = ANDROID / "protoviewer" / "build" / "generated" / "aboutLibraries" / "debug" / "res" / "raw" / "aboutlibraries.json"

# Kotlin's own artifacts follow the compiler Bazel uses (KOTLIN_VERSION in
# ondevice/android/android.MODULE.bazel), not the Gradle plugin's.
KOTLIN_VERSION = "2.5.0"
KOTLIN_GROUP_ARTIFACTS = re.compile(r"^org\.jetbrains\.kotlin:kotlin-(stdlib|stdlib-jdk7|stdlib-jdk8|stdlib-common|reflect|test|test-junit|test-junit5|annotations-jvm)$")

# What Bazel needs that no Gradle classpath lists: the Compose compiler plugin (a Gradle plugin
# there) and the Kotlin compiler's own test helpers.
EXTRA = [
    "org.jetbrains.kotlin:kotlin-compose-compiler-plugin-embeddable:" + KOTLIN_VERSION,
]

# Where one global version can't be the highest any module resolves. listenablefuture
# 9999.0-empty-to-avoid-conflict-with-guava is an empty jar Gradle picks only beside Guava (in the
# Robolectric tests); the APKs without Guava get 1.0's ListenableFuture.
PREFER = {"com.google.guava:listenablefuture": "1.0"}

# Artifacts Gradle resolves that Bazel must not list: the Robolectric android-all jars, which come
# from rules_robolectric's repositories, one per SDK (//bazel/android:defs.bzl), and BOMs, which are
# only version lists (Gradle has already applied them).
SKIP = re.compile(r"^org\.robolectric:android-all|-bom$")


def version_key(v):
    """Orders Maven versions well enough for the ones Gradle resolves here."""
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
    return parts


def resolve():
    with tempfile.TemporaryDirectory() as d:
        env = dict(os.environ)
        cmd = [
            "./gradlew", "-q", "--no-configuration-cache",
            "-I", str(ANDROID / "bazel" / "resolved-deps.init.gradle"),
            f"-DbazelDepsDir={d}", "bazelResolvedDeps", ":protoviewer:prepareLibraryDefinitionsDebug",
        ]
        subprocess.run(cmd, cwd=ANDROID, env=env, check=True, stdout=sys.stderr)
        best = {}
        for f in Path(d).glob("*.txt"):
            for line in f.read_text().split():
                g, a, v = line.split(":")
                ga = f"{g}:{a}"
                if SKIP.search(ga):
                    continue
                if KOTLIN_GROUP_ARTIFACTS.match(ga):
                    v = KOTLIN_VERSION
                if ga not in best or version_key(v) > version_key(best[ga]):
                    best[ga] = v
    best.update(PREFER)
    for coord in EXTRA:
        g, a, v = coord.split(":")
        best[f"{g}:{a}"] = v
    return sorted(f"{ga}:{v}" for ga, v in best.items())


def label(ga):
    return "@maven//:" + re.sub(r"[.:\-]", "_", ga)


def variants(artifacts):
    """Multiplatform roots redirected to the Android variant Gradle picks for the APKs.

    Gradle picks a Kotlin Multiplatform library's Android variant from Gradle module metadata.
    Bazel reads POMs, where a root (org.jetbrains.compose.ui:ui) depends on every platform's
    variant (skiko, ui-uikit) or on the JVM one (okhttp-jvm, window-core-jvm). Every root whose
    -android variant Gradle resolves, and that root's -jvm variant, point at the -android one, so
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


def render(artifacts):
    lines = [
        "# Generated by scripts/ondevice-bazel-pin.py from Gradle's resolution; don't edit by hand.",
        "# The on-device Android build's Maven artifacts (docs/bazel.md \"On-device Android\"): every",
        "# artifact a module's debug or unit-test classpath resolves, at the highest version Gradle",
        "# resolves it. maven_install.json is the lock.",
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
        "# Multiplatform roots and their -jvm variants, redirected to the -android variant Gradle",
        "# resolves (scripts/ondevice-bazel-pin.py, variants()).",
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


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--check", action="store_true")
    p.add_argument("--no-repin", action="store_true")
    args = p.parse_args()
    text = render(resolve())
    licenses = LICENSES_GRADLE.read_bytes()
    if args.check:
        stale = [f for f, want in ((OUT, text.encode()), (LICENSES, licenses)) if not f.exists() or f.read_bytes() != want]
        for f in stale:
            print(f"{f.relative_to(ROOT)} is stale: run scripts/ondevice-bazel-pin.py", file=sys.stderr)
        return 1 if stale else 0
    OUT.write_text(text)
    LICENSES.parent.mkdir(parents=True, exist_ok=True)
    LICENSES.write_bytes(licenses)
    print(f"wrote {OUT.relative_to(ROOT)} and {LICENSES.relative_to(ROOT)}", file=sys.stderr)
    if not args.no_repin:
        subprocess.run(["bazel", "run", "@maven//:pin"], cwd=ROOT, env=dict(os.environ, REPIN="1"), check=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
