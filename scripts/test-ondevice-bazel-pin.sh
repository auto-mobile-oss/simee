#!/usr/bin/env bash
# Tests for scripts/ondevice-bazel-pin.py, bazel/android/maven_metadata.py and notices.py (#4732): the
# versions a bump picks, on artifacts made here, what --check reports, and an app's notices. Last, --check on the tree itself:
# maven.MODULE.bazel, maven_install.json, and the BUILD files agree. Offline.
#
#   scripts/test-ondevice-bazel-pin.sh
set -uo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)

python3 -I - "$root" <<'PY' || exit 1
import importlib.util
import json
import sys
import unittest
from pathlib import Path
from unittest import mock

sys.dont_write_bytecode = True
root = Path(sys.argv.pop(1))
spec = importlib.util.spec_from_file_location("pin", root / "scripts" / "ondevice-bazel-pin.py")
pin = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pin)
notices = sys.modules["notices"]


def pom(deps="", extra="", module=False):
    mark = "<!-- published-with-gradle-metadata -->" if module else ""
    return f'<project xmlns="http://maven.apache.org/POM/4.0.0">{mark}{extra}<dependencies>{deps}</dependencies></project>'.encode()


def dep(coordinate, extra=""):
    g, a, v = (coordinate + ":").split(":")[:3]
    version = f"<version>{v}</version>" if v else ""
    return f"<dependency><groupId>{g}</groupId><artifactId>{a}</artifactId>{version}{extra}</dependency>"


def module(name, *variants):
    return json.dumps({"component": {"module": name}, "variants": list(variants)}).encode()


def variant(deps=(), constraints=(), platform="androidJvm", **more):
    def refs(coordinates):
        return [dict(zip(("group", "module"), c.split(":")), version={"requires": c.split(":")[2]}) for c in coordinates]
    return {"attributes": {"org.jetbrains.kotlin.platform.type": platform, "org.gradle.usage": "java-runtime"},
            "dependencies": refs(deps), "dependencyConstraints": refs(constraints), **more}


def resolve(files, pins, roots=("g:app",)):
    """files: {coordinate: POM bytes, or (POM bytes, module bytes)}."""
    def read(coordinate, ext):
        both = files.get(coordinate)
        both = both if isinstance(both, tuple) else (both, None)
        return both[0 if ext == "pom" else 1]
    return pin.resolve(pins, set(roots), pin.Repository(read), "2.5.0")


class Resolve(unittest.TestCase):
    def test_the_highest_version_asked_for_wins_and_brings_what_it_needs(self):
        files = {
            "g:app:1": pom(dep("g:a:1.0") + dep("g:b:1.0")),
            "g:a:1.0": pom(dep("g:c:1.9")),
            "g:b:1.0": pom(dep("g:c:[1.10]")),
            "g:c:1.9": pom(dep("g:old:1")),
            "g:c:1.10": pom(dep("g:new:1")),
            "g:old:1": pom(), "g:new:1": pom(),
        }
        got, why = resolve(files, {"g:app": "1"})
        self.assertEqual(got, {"g:app": "1", "g:a": "1.0", "g:b": "1.0", "g:c": "1.10", "g:new": "1"})
        self.assertEqual(why["g:c"], "g:b:1.0")

    def test_a_pin_is_never_lowered_and_one_nothing_reaches_is_dropped(self):
        files = {"g:app:1": pom(dep("g:a:1.0")), "g:a:2.0": pom()}
        got, _ = resolve(files, {"g:app": "1", "g:a": "2.0", "g:gone": "1"})
        self.assertEqual(got, {"g:app": "1", "g:a": "2.0"})

    def test_a_constraint_raises_only_what_is_used(self):
        files = {
            "g:app:1": pom(dep("g:a:2") + dep("g:sib:1")),
            "g:a:2": (pom(module=True), module("a", variant(constraints=["g:sib:2", "g:unused:2"]))),
            "g:sib:1": pom(), "g:sib:2": pom(),
        }
        self.assertEqual(resolve(files, {"g:app": "1"})[0], {"g:app": "1", "g:a": "2", "g:sib": "2"})

    def test_a_multiplatform_library_is_its_android_variant(self):
        at = lambda name: {"available-at": {"group": "g", "module": name, "version": "1"}}
        files = {
            "g:app:1": (pom(module=True), module("app", variant(**at("app-jvm"), platform="jvm"), variant(**at("app-android")),
                                                 variant(["g:testkit:1"], capabilities=[{"name": "app-testkit"}]))),
            "g:app-android:1": pom(),
        }
        self.assertEqual(resolve(files, {"g:app": "1"})[0], {"g:app": "1", "g:app-android": "1"})

    def test_a_pom_takes_versions_from_its_parent_and_boms(self):
        bom = "<dependencyManagement><dependencies>%s</dependencies></dependencyManagement>"
        files = {
            "g:app:1": pom(dep("g:a") + dep("g:b") + dep("g:t:1", "<scope>test</scope>") + dep("g:o:1", "<optional>true</optional>"),
                           "<parent><groupId>g</groupId><artifactId>parent</artifactId><version>1</version></parent>"),
            "g:parent:1": pom("", "<properties><a.v>3</a.v></properties>" + bom % (
                dep("g:a:${a.v}") + dep("g:x-bom:1", "<type>pom</type><scope>import</scope>"))),
            "g:x-bom:1": pom("", bom % dep("g:b:4")),
            "g:a:3": pom(), "g:b:4": pom(),
        }
        self.assertEqual(resolve(files, {"g:app": "1"})[0], {"g:app": "1", "g:a": "3", "g:b": "4"})

    def test_kotlins_artifacts_follow_the_compiler(self):
        files = {"g:app:1": pom(dep("org.jetbrains.kotlin:kotlin-stdlib:9.9")), "org.jetbrains.kotlin:kotlin-stdlib:2.5.0": pom()}
        self.assertEqual(resolve(files, {"g:app": "1"})[0]["org.jetbrains.kotlin:kotlin-stdlib"], "2.5.0")

    def test_versions_order_as_gradle_orders_them(self):
        order = ["1.0-alpha01", "1.0-beta02", "1.0-rc01", "1.0", "1.0.1", "1.2", "1.10"]
        self.assertEqual(sorted(reversed(order), key=pin.version_key), order)


    def test_a_bump_takes_its_groups_artifacts_of_the_same_version_along(self):
        pins = {"g:a": "1", "g:b": "1", "g:c": "2", "h:d": "1"}
        self.assertEqual(sorted(pin.siblings(pins, "g:a")), ["g:a", "g:b"])
        self.assertEqual(pin.siblings(pins, "g:new"), [])


class Check(unittest.TestCase):
    pins = {"g:a": "1", "g:a-android": "1"}
    lock = {"artifacts": [["g:a:1", "", 0, {"requests": [{"force_version": True}]}],
                          ["g:a-android:1@aar", "", 0, {"requests": [{"force_version": True}]}],
                          ["g:found:3", "", 0], ["g:other:3", "", 0, {"requests": [{}]}]]}

    def problems(self, module=None, lock=None, labels=None):
        return pin.problems(module or pin.render(self.pins), lock or self.lock, labels or {"g_a": "BUILD"})

    def test_files_that_agree(self):
        self.assertEqual(self.problems(), [])

    def test_a_version_edited_by_hand(self):
        found = self.problems(pin.render({**self.pins, "g:a": "2"}))
        self.assertEqual(found, ["g:a is 2 in maven.MODULE.bazel and 1 in maven_install.json"])

    def test_an_artifact_no_list_has(self):
        self.assertIn("BUILD names @maven//:g_b, which", self.problems(labels={"g_b": "BUILD"})[0])

    def test_a_missing_override(self):
        module = pin.render(self.pins).replace('coordinates = "g:a"', 'coordinates = "g:z"')
        self.assertIn("overrides", self.problems(module)[0])


class Notices(unittest.TestCase):
    apache = "<licenses><license><name>Apache 2</name><url>https://www.apache.org/licenses/LICENSE-2.0.txt</url></license></licenses>"

    def notice(self, extra):
        parent = "<parent><groupId>g</groupId><artifactId>parent</artifactId><version>1</version></parent><name>A</name>"
        files = {"g:a:1": pom(extra=parent), "g:parent:1": pom(extra=extra)}
        return notices.notice(pin.Repository(lambda c, ext: files.get(c) if ext == "pom" else None).pom("g:a:1"))

    def test_a_notice_is_the_pom_with_its_parents(self):
        got = self.notice(self.apache + "<name>Parent</name><url>https://a.example/${project.version}</url>"
                          "<developers><developer><name>Ann</name></developer></developers>")
        self.assertEqual(got, {"uniqueId": "g:a", "artifactVersion": "1", "name": "A", "website": "https://a.example/1",
                               "developers": [{"name": "Ann"}], "licenses": ["Apache-2.0"], "funding": []})

    def test_a_developer_without_a_name_goes_by_its_organization(self):
        got = self.notice(self.apache + "<developers><developer><id>g</id><organization>Google</organization></developer></developers>")
        self.assertEqual(got["developers"], [{"name": "Google"}])

    def test_a_library_is_shown_by_its_own_name_not_its_variants(self):
        module = pin.render({"g:a": "1", "g:a-android": "1", "g:b": "1"})
        shown = notices.shown_artifacts(["g:a-android:1@aar", "g:b:1"], notices.read_overrides(module))
        self.assertEqual(shown, {"g:a": "1", "g:b": "1"})

    def test_a_missing_library_and_an_unreviewed_license_fail(self):
        ok = self.notice(self.apache)
        self.assertEqual(notices.problems([ok], {"g:a": "1"}, {"Apache-2.0": {}}), [])
        self.assertEqual(notices.problems([ok], {"g:a": "2"}, {"Apache-2.0": {}}), ["g:a: the app has 2, the notices 1"])
        self.assertEqual(notices.problems([ok], {"g:a": "1", "g:b": "1"}, {"Apache-2.0": {}}), ["g:b: the app has 1, the notices none"])
        self.assertEqual(notices.problems([self.notice("")], {"g:a": "1"}, {"Apache-2.0": {}}), ["g:a declares no license"])
        mit = self.notice("<licenses><license><name>MIT</name></license></licenses>")
        self.assertEqual(notices.problems([mit], {"g:a": "1"}, {"Apache-2.0": {}}), ["g:a's license isn't reviewed: MIT"])

    def test_the_text_names_each_library_and_has_each_license_it_needs_once(self):
        ok = self.notice(self.apache + "<developers><developer><name>Ann</name></developer></developers>")
        licenses = {l: {"name": l, "url": f"https://{l}.example", "content": f"text of {l}\n"} for l in ("Apache-2.0", "MIT")}
        text = notices.as_text("The app", [ok, {**ok, "uniqueId": "g:b"}], licenses)
        self.assertIn("\ng:a 1, Ann: Apache-2.0\ng:b 1, Ann: Apache-2.0\n", text)
        self.assertEqual((text.count("text of Apache-2.0"), text.count("text of MIT")), (1, 0))

    def test_code_inside_an_artifact_has_its_licenses_at_the_version_they_were_read(self):
        with mock.patch.dict(notices.WITHIN, {"g:a": ("1", ["LicenseRef-Inside"])}):
            got = self.notice(self.apache)
            self.assertEqual(got["licenses"], ["Apache-2.0", "LicenseRef-Inside"])
            reviewed = {"Apache-2.0": {}, "LicenseRef-Inside": {}}
            self.assertEqual(notices.problems([got], {"g:a": "1"}, reviewed), [])
            lacking = {**got, "licenses": ["Apache-2.0"]}
            self.assertEqual(notices.problems([lacking], {"g:a": "1"}, reviewed), ["g:a lacks the license of code inside it: LicenseRef-Inside"])
            newer = {**got, "artifactVersion": "2"}
            self.assertIn("were read at 1, not 2", notices.problems([newer], {"g:a": "2"}, reviewed)[0])


unittest.main(verbosity=1)
PY

python3 -I "$root/scripts/ondevice-bazel-pin.py" --check || exit 1
echo "ok   the tree's Maven versions agree"
