#!/usr/bin/env python3
"""An app's third-party notices, in the format AboutLibraries' Gradle plugin writes.

The file scripts/ondevice-bazel-pin.py keeps (protoviewer/notices.json) says what each Maven
artifact's POM does: its name, owner and license. Bazel runs this to make the app's resource from
it, and fails when the file isn't the artifacts the app packages (bazel/android/notices.bzl).
"""

import argparse
import json
import re
import sys
from pathlib import Path

# A POM's license URL or name, for each SPDX license an app here may ship.
SPDX = {
    "Apache-2.0": re.compile(r"apache\.org/licenses/LICENSE-2\.0|^(The )?Apache( Software)?( License)?,? (Version )?2\.0$|^Apache-2\.0$", re.I),
    "BSD-2-Clause": re.compile(r"opensource\.org/licenses/BSD-2-Clause|^BSD-2-Clause$", re.I),
}

# What an artifact holds beyond its POM's license: the version whose files were read, and the licenses
# (license-config/licenses/) of the code inside it. MapLibre's native library is built from some 40
# projects, and its Java utilities ship an MIT license while their POMs say Apache (#4098).
WITHIN = {
    "org.maplibre.gl:android-sdk": ("13.8.0", ["LicenseRef-MapLibre-Native-core", "LicenseRef-MapLibre-Native-vendored"]),
    "org.maplibre.gl:android-sdk-geojson": ("6.0.1", ["LicenseRef-MapLibre-java"]),
    "org.maplibre.gl:android-sdk-turf": ("6.0.1", ["LicenseRef-MapLibre-java"]),
    "org.maplibre.gl:maplibre-android-gestures": ("0.0.4", ["LicenseRef-MapLibre-gestures"]),
}


def shown_artifacts(coordinates, overrides):
    """{g:a: version} as a reader knows them: a Multiplatform library by its own name, not its
    Android or JVM artifact's. `overrides` is maven.MODULE.bazel's {name: the variant it stands for}."""
    names = {}
    for name, target in sorted(overrides.items()):
        if not name.endswith("-jvm"):
            names.setdefault(target, name)
    out = {}
    for coordinate in coordinates:
        group, artifact, version = coordinate.split("@")[0].split(":")[:3]
        out[names.get(f"{group}:{artifact}", f"{group}:{artifact}")] = version
    return out


def read_overrides(module):
    """maven.MODULE.bazel's overrides, {g:a: g:a}."""
    pins = re.findall(r'^        "([^":]+:[^":]+):[^"]+",$', module, re.M)
    by_label = {re.sub(r"[.:\-]", "_", ga): ga for ga in pins}
    found = re.findall(r'coordinates = "([^"]+)",\s*target = "@maven//:([^"]+)"', module)
    # An override of an artifact that isn't listed is there for what a POM names; nobody asked for it.
    return {name: by_label[target] for name, target in found if target in by_label and name in pins}


def notice(pom):
    """One library's notice, from its POM (maven_metadata.Pom)."""

    def value(path):
        e = pom.first(path)
        return pom.expand(e.text or "").strip() if e is not None else ""

    def fields(**named):
        return {k: v for k, v in named.items() if v}

    ga = f"{pom.group}:{pom.artifact}"
    developers = pom.first("developers")
    licenses = []
    for e in pom.first("licenses") or []:
        url, name = (pom.expand(e.findtext(t) or "").strip() for t in ("url", "name"))
        known = [spdx for spdx, pattern in SPDX.items() if pattern.search(url) or pattern.search(name)]
        licenses += known or [name or url]
    out = {"uniqueId": ga, "artifactVersion": pom.version}
    out.update(fields(name=value("name") or ga, description=value("description"), website=value("url")))
    out["developers"] = [
        # Gson's developer is an organization with no name of its own.
        fields(name=pom.expand(d.findtext("name") or d.findtext("organization") or "").strip(), organisationUrl=pom.expand(d.findtext("organizationUrl") or "").strip())
        for d in (developers if developers is not None else [])
    ]
    organization = fields(name=value("organization/name"), url=value("organization/url"))
    if organization:
        out["organization"] = organization
    scm = fields(connection=value("scm/connection"), developerConnection=value("scm/developerConnection"), url=value("scm/url"))
    if scm:
        out["scm"] = scm
    out["licenses"] = sorted(set(licenses + WITHIN.get(ga, ("", []))[1]))
    out["funding"] = []
    return out


def problems(notices, artifacts, licenses):
    """Why `notices` can't ship with `artifacts`."""
    have = {n["uniqueId"]: n["artifactVersion"] for n in notices}
    out = []
    for ga in sorted(have.keys() | artifacts.keys()):
        if have.get(ga) != artifacts.get(ga):
            out.append(f"{ga}: the app has {artifacts.get(ga, 'none')}, the notices {have.get(ga, 'none')}")
    for n in notices:
        if not n["licenses"]:
            out.append(f"{n['uniqueId']} declares no license")
        read, within = WITHIN.get(n["uniqueId"], (n["artifactVersion"], []))
        if read != n["artifactVersion"]:
            out.append(f"{n['uniqueId']}: the licenses of the code inside were read at {read}, not {n['artifactVersion']} (WITHIN in notices.py)")
        out += [f"{n['uniqueId']} lacks the license of code inside it: {l}" for l in within if l not in n["licenses"]]
        out += [f"{n['uniqueId']}'s license isn't reviewed: {l}" for l in n["licenses"] if l not in licenses]
    return out


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--artifacts", type=Path, required=True)
    p.add_argument("--pins", type=Path, required=True)
    p.add_argument("--notices", type=Path, required=True)
    p.add_argument("--license", type=Path, action="append", default=[])
    p.add_argument("--out", type=Path, required=True)
    args = p.parse_args()
    licenses = {}
    for f in args.license:
        text = json.loads(f.read_text())
        licenses[text["spdxId"]] = {**text, "internalHash": text["hash"]}
    notices = json.loads(args.notices.read_text())["libraries"]
    artifacts = shown_artifacts(args.artifacts.read_text().split(), read_overrides(args.pins.read_text()))
    found = problems(notices, artifacts, licenses)
    if found:
        print("notices: " + "\nnotices: ".join(found), file=sys.stderr)
        print("notices: run scripts/ondevice-bazel-pin.py; a new license is reviewed first (docs/bazel.md)", file=sys.stderr)
        return 1
    args.out.write_text(json.dumps({"libraries": notices, "licenses": licenses}, ensure_ascii=False, separators=(",", ":")))
    return 0


if __name__ == "__main__":
    sys.exit(main())
