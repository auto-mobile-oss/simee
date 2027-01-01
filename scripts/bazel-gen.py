#!/usr/bin/env python3
"""Write the Bazel pilot's BUILD files from Cargo's metadata (docs/bazel.md).

For the crates in ROOTS and every workspace crate they build on (on x86_64 Linux), it writes the
crate's BUILD.bazel: its library (or the `simee` binary) and unit tests through `bazel/crate.bzl`,
with the features Cargo resolves for the workspace, the workspace crates it depends on, and the
files outside the crate that its tests read, found by scanning its sources for path literals. The
root BUILD.bazel gets one filegroup per crate for the files above `crates/` (docs, fixtures).

  scripts/bazel-gen.py            # rewrite the BUILD files
  scripts/bazel-gen.py --check    # exit 1 when a BUILD file is stale
  scripts/bazel-gen.py --packages # `-p <crate>` for each crate it covers, for the same `cargo test`
"""
import difflib, json, os, re, subprocess, sys, tomllib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TARGET = "x86_64-unknown-linux-gnu"
# The first two are what ships; nothing they build on needs the rest, each a root of its own.
ROOTS = [
    "simee",
    "simee-api",
    "simee-whep-tests",
    "simee-emu",
    "simee-aap",
    "simee-aapframe",
    "simee-emu-a64interp",
    "simee-emu-a64walk",
    "simee-emu-container",
    "simee-emu-diskmath",
    "simee-emu-fdt",
    "simee-emu-gicv3",
    "simee-emu-gpumath",
    "simee-emu-ioapic",
    "simee-emu-lapic",
    "simee-emu-netpkt",
    "simee-emu-pciaddr",
    "simee-emu-peermem",
    "simee-emu-pipeframe",
    "simee-emu-stubproto",
    "simee-emu-ticks",
    "simee-emu-virtq",
    "simee-emu-vsockcredit",
    "simee-emu-x86cache",
    "simee-emu-x86cpu",
    "simee-emu-x86diff",
    "simee-emu-x86gen",
    "simee-emu-x86interp",
    "simee-emu-x86math",
    "simee-emu-x86walk",
    "xtask",
]
# Tests that run `curl`, which grotz's build machine image (Ubuntu 24.04, by digest in MODULE.bazel)
# doesn't have.
CURL = {
    "simee-apple-tooling": [
        "runtime_fetch::instance_role::tests::over_http::",
        "runtime_fetch::s3::tests::over_http::",
        "runtime_fetch::s3::write::tests::over_http::",
        "runtime_fetch::tests::a_mirror_and_a_fake_are_read_through_get_from",
        "runtime_fetch::tests::a_mirrors_redirect_is_followed_only_to_https",
        "runtime_fetch::tests::a_slow_transfer_that_moves_is_not_ended",
        "runtime_fetch::tests::a_stalled_transfer_is_tried_again_and_resumed",
        "runtime_fetch::tests::a_try_that_brought_enough_has_the_retries_counted_anew",
        "runtime_fetch::tests::curl_downloads_from_a_local_server_and_bounds_the_size",
        "runtime_fetch::tests::curl_resumes_a_partial_file",
        "runtime_fetch::tests::fetch_text_reads_a_bounded_document",
    ],
    "simee-android": ["ctrlproxy_apk::tests::"],
    "simee-emu-sdk": ["tests::installs_system_images_with_sparse_disks", "hostart::tests::"],
    "simee-api": ["host_test::tests::install_fetches_the_pinned_runtime_once_and_runs_on_it"],
    "simee-api-tooling": [
        "tooling::apple_change::tests::native_sources::",
        "tooling::change::tests::staging_without_the_license_accepted_is_refused_naming_it_and_downloads_nothing",
    ],
}
# Unit tests Bazel skips, each with why.
SKIP = {
    "simee-api": [
        # Read paths relative to the working directory, which `cargo test` makes the crate's.
        "demo_list::tests::a_relative_dir_and_no_dir_resolve_from_the_working_directory",
        "sdk_arm::tests::sdk_arm_writes_the_channel_file_through_run_as_shaped_like_the_golden",
        # Lists demos/ by file type, and a local Bazel's runfiles are symlinks, not files.
        "demo_list::tests::the_shipped_clips_are_valid",
        # Checks a closed port stays closed, which another test thread of the same process can bind.
        "sdk_arm_ios::tests::sdk_arm_ios_disarm_removes_the_file_and_the_listener",
    ],
    "simee-emu": [
        # Reads Cargo.toml relative to the working directory.
        "args::tests::gpu_driver_names_an_existing_manifest_made_absolute",
        # Walks crates/ and apps/ for every `emu <flags>` an error names.
        "args::tests::every_emu_command_in_an_error_parses",
    ],
    "simee": [
        # Walks crates/, apps/ and desktop/src for every `simee <cmd>` an error names.
        "tests::every_simee_command_in_an_error_parses",
    ],
}
# Crates Bazel builds on the client, each with why: an `include_str!` there climbs above `crates/`,
# which grotz's build machines link into the work tree one top-level directory at a time.
LOCAL = {
    # sim-rtc's MediaMTX harness, included by `#[path]`, includes tests/mediamtx/mediamtx.yml.
    "simee-whep-tests",
    # The prototype models' tests include the generated files under ondevice/.
    "xtask",
}
# Files above `crates/` that the scan can't see, by crate: named in files a crate includes from another.
EXTRA = {
    "simee-whep-tests": ["tests/mediamtx/mediamtx.yml"],
    # Its test that it finds the repository root.
    "xtask": ["Cargo.toml"],
}
# Crates whose tests sweep so much that they need optimized code: unoptimized, simee-emu-x86gen's ran past Bazel's 300 s on
# grotz, where one action runs them all. MODULE.bazel does the same for the decoder they call, iced-x86.
# The translator's others run guests against a time limit, which three of simee-emu-x86soft's ran into there.
OPTIMIZED = {
    "simee-emu-x86cache",
    "simee-emu-x86cpu",
    "simee-emu-x86dec",
    "simee-emu-x86gen",
    "simee-emu-x86interp",
    "simee-emu-x86math",
    "simee-emu-x86run",
    "simee-emu-x86soft",
    "simee-emu-x86walk",
}
# What a crate's build script does on x86_64 Linux: set these cfgs. Bazel doesn't run the script.
CFGS = {
    "simee-emu": ["soft", "boots"],
    "simee-emu-vmm": ["hv_x86", "hv_kvm_x86", "boots"],
}
# Crates whose integration tests (`tests/`) Bazel runs, one target per file. The others' need Chromium (simee-whep-tests) or
# a Mac (simee-coresim).
INTEGRATION = {
    "simee",
    "simee-aap",
    "simee-api",
    "simee-audio",
    "simee-camera",
    "simee-core",
    "simee-emu",
    "simee-emu-container",
    "simee-emu-elfload",
    "simee-emu-ext4",
    "simee-emu-gfxstream",
    "simee-emu-hvf",
    "simee-emu-proto",
    "simee-emu-supervisor",
    "simee-emu-vmm",
    "simee-emu-x86dec",
    "simee-emu-x86diff",
    "simee-emu-x86interp",
    "simee-emu-x86run",
    "simee-emu-x86soft",
    "simee-encode",
    "simee-mcp",
    "simee-netshape",
    "simee-plan",
    "simee-prototype",
    "simee-recording",
    "simee-rtc",
}
# Integration test files Bazel leaves to Cargo, by crate, each with why.
INTEGRATION_SKIP = {
    # Every test in them is ignored or for a Mac: they need a device, the SDK or an installed runtime.
    "simee": {"e2e_host_app", "e2e_host_app_ios", "e2e_host_app_runs", "e2e_host_test", "e2e_prototype_host_art"},
    "simee-emu-vmm": {"device_stacks"},  # Runs `cargo tree` on the workspace.
}
# The codecs CI's `linux` job turns on for its tests. Their crates are optional dependencies, which crate_universe leaves
# out of @crates: they come from @codecs (bazel/codecs/Cargo.toml).
CODECS = "simee/openh264,simee/hevc,simee/vp8,simee/vp9,simee/av1,simee/aac,simee/opus"
# Crates whose tests check recordings with ffmpeg: they get it, and fail without it.
FFMPEG = {"simee-api", "simee-api-record", "simee-encode", "simee-recording"}
HEADER = "# Written by scripts/bazel-gen.py from Cargo's metadata; run it after a dependency or feature change.\n"



def exists_exact(rel):
    """Whether ROOT/rel exists with this exact case: macOS's file system ignores case and Linux's
    doesn't, so a path a test spells differently (`demos/Net`) must not count here either."""
    cur = ROOT
    for part in rel.split("/"):
        try:
            if part not in os.listdir(cur):
                return False
        except NotADirectoryError:
            return False
        cur = os.path.join(cur, part)
    return True

def metadata(*args):
    out = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--filter-platform", TARGET, "--locked", *args],
        cwd=ROOT, check=True, capture_output=True, text=True,
    ).stdout
    return json.loads(out)


def literals(path):
    try:
        text = open(path, encoding="utf-8").read()
    except (UnicodeDecodeError, OSError):
        return []
    # A `format!` path ("ondevice/test/fixtures/{name}") stands for the files of its directory.
    out = []
    for lit in re.findall(r'"([A-Za-z0-9_./{}-]+)"', text):
        # `format!("{}/../../x", env!("CARGO_MANIFEST_DIR"))`: the hole is the crate's directory.
        if lit.startswith("{}/"):
            lit = lit[3:]
        # `concat!(env!("CARGO_MANIFEST_DIR"), "/../../x")`: the same, joined.
        elif lit.startswith("/../"):
            lit = lit[1:]
        if "{" in lit:
            head = lit[: lit.index("{")]
            if "/" in head:
                out.append(head[: head.rindex("/")] + "/*")
        else:
            out.append(lit)
    return out


def outside_files(pkg_dir, sub="src", skip=()):
    """Files outside `pkg_dir` that its sources (or, with "tests", its integration tests) name by a path that exists (relative to the source
    file, the crate or the repository root)."""
    found = set()
    src = os.path.join(ROOT, pkg_dir, sub)
    for base, _, files in os.walk(src):
        for f in files:
            if not f.endswith(".rs") or f[:-3] in skip:
                continue
            for lit in literals(os.path.join(base, f)):
                if "/" not in lit and not lit.startswith(".."):
                    continue
                star = lit.endswith("/*")
                for start in (base, os.path.join(ROOT, pkg_dir), ROOT):
                    p = os.path.normpath(os.path.join(start, lit[:-2] if star else lit))
                    rel = os.path.relpath(p, ROOT)
                    if rel.startswith("..") or rel == "." or not exists_exact(rel):
                        continue
                    if rel == pkg_dir or rel.startswith(pkg_dir + "/"):
                        break
                    found.add(rel + "/*" if star and os.path.isdir(p) else rel)
                    break
    return found


def package_of(path):
    """The nearest directory above `path`, below the root, with a BUILD file of its own; else None."""
    while path := os.path.dirname(path):
        if os.path.isfile(os.path.join(ROOT, path, "BUILD.bazel")):
            return path
    return None


def outside_deps(m):
    """Each workspace crate's dependencies from outside the workspace, by name."""
    pk, ws = {p["id"]: p["name"] for p in m["packages"]}, set(m["workspace_members"])
    return {pk[n["id"]]: {pk[d["pkg"]] for d in n["deps"] if d["pkg"] not in ws} for n in m["resolve"]["nodes"] if n["id"] in ws}


def pins():
    """What the two copies of a pin disagree on: ffmpeg's, and the codec crates' versions."""
    def read(f):
        return open(os.path.join(ROOT, f), encoding="utf-8").read()

    fetch, module = read("scripts/ci/ffmpeg-fetch.sh"), read("MODULE.bazel")
    for name in ("TAG", "ASSET", "SHA256"):
        if (value := re.search(rf"^{name}=(\S+)$", fetch, re.M)[1]) not in module:
            yield f"MODULE.bazel's ffmpeg isn't scripts/ci/ffmpeg-fetch.sh's: {name}={value}"

    def lock(f):
        return set(re.findall(r'^name = "(.+)"\nversion = "(.+)"\nsource', read(f), re.M))

    for name, version in sorted(lock("bazel/codecs/Cargo.lock") - lock("Cargo.lock")):
        yield (f"bazel/codecs/Cargo.lock has {name} {version}, which Cargo.lock hasn't: copy Cargo.lock over it and run "
               "`cargo metadata --format-version 1 >/dev/null` in bazel/codecs")


def unwatched(root_groups):
    """The files above crates/ that tests read and a pull request can change without starting bazel.yml."""
    workflow = open(os.path.join(ROOT, ".github/workflows/bazel.yml"), encoding="utf-8").read()
    paths = re.findall(r'^      - "(.+)"$', workflow.split("\n  pull_request:\n", 1)[1].split("\n  workflow_dispatch:", 1)[0], re.M)
    for srcs, _ in root_groups.values():
        for src in srcs:
            # `glob(["docs/**"], ...)`, "docs/api.md" or "//ondevice/android/protocol:src/x.kt".
            f = src.split('"')[1].removeprefix("//").replace(":", "/")
            if f not in paths and not any(p.endswith("/**") and f.startswith(p[:-2]) for p in paths):
                yield f


def main():
    check = "--check" in sys.argv
    if wrong := list(pins()):
        print("\n".join(wrong), file=sys.stderr)
        return 1
    m = metadata("--features", CODECS)
    without = outside_deps(metadata())
    codecs = {n: deps - without[n] for n, deps in outside_deps(m).items()}
    pk = {p["id"]: p for p in m["packages"]}
    ws_ids = set(m["workspace_members"])
    by_name = {pk[i]["name"]: pk[i] for i in ws_ids}
    nodes = {n["id"]: n for n in m["resolve"]["nodes"]}
    pkg_dir = {n: os.path.relpath(os.path.dirname(p["manifest_path"]), ROOT) for n, p in by_name.items()}

    # The name a crate goes by in the workspace (`sim_core`), from how its dependents rename it.
    extern = {}
    for p in by_name.values():
        for d in p["dependencies"]:
            if d["name"] in by_name:
                extern[d["name"]] = (d.get("rename") or d["name"]).replace("-", "_")

    def ws_deps(name, kind):
        node = nodes[by_name[name]["id"]]
        out = set()
        for d in node["deps"]:
            dep = pk[d["pkg"]]["name"]
            if dep in by_name and any(k["kind"] == kind for k in d["dep_kinds"]):
                out.add(dep)
        return out

    seen, order = set(), []

    def walk(n):
        if n in seen:
            return
        seen.add(n)
        for d in sorted(ws_deps(n, None) | ws_deps(n, "dev")):
            walk(d)
        order.append(n)

    for r in ROOTS:
        walk(r)

    if "--packages" in sys.argv:
        print(" ".join(f"-p {n}" for n in order))
        return 0

    def label(n):
        return f"//{pkg_dir[n]}:{n}"

    builds = {}
    root_groups = {}
    def data_labels(n, found, suffix):
        """The labels a target of crate `n` needs for the files in `found`, with a root filegroup for those above crates/."""
        d = pkg_dir[n]
        data, top = set(), set()
        for f in sorted(found):
            owner = next((x for x in by_name if f.startswith(pkg_dir[x] + "/")), None)
            if owner:
                inner = f[len(pkg_dir[owner]) + 1:]
                if owner in seen and not (inner.startswith("src/") and inner.endswith(".rs")):
                    data.add(f"//{pkg_dir[owner]}:testdata")
            elif f.startswith(".") or f.split("/")[0] in ("crates", "apps", "desktop", "website", "player", "tear", "target") or f.startswith("ondevice/out"):
                continue
            elif f.startswith("ondevice/ios/") and os.path.isdir(os.path.join(ROOT, f)):
                continue  # A folder of the iOS package, which tests read on a Mac only.
            elif f.endswith("/*"):
                top.add(f'glob(["{f}"])')
            elif os.path.isdir(os.path.join(ROOT, f)):
                if home := package_of(f + "/x"):
                    raise SystemExit(f"{d} reads {f}/, a folder of the package //{home}, which no glob of the root's can reach")
                # docs/ holds images no test reads.
                ex = ', exclude = ["**/*.png", "**/*.jpg", "**/*.gif", "**/*.mp4"]' if f.startswith("docs") else ""
                top.add(f'glob(["{f}/**"]{ex})')
            elif home := package_of(f):
                # Another package's file, which that package exports.
                top.add(f'"//{home}:{f[len(home) + 1:]}"')
            else:
                top.add(f'"{f}"')
        # A file or directory under a directory already listed is in its glob (Bazel refuses duplicates).
        deep = [g.split('"')[1][:-3] for g in top if g.startswith("glob") and g.split('"')[1].endswith("/**")]
        flat = [g.split('"')[1][:-2] for g in top if g.startswith("glob") and g.split('"')[1].endswith("/*")]

        def covered(t):
            p = t.split('"')[1]
            if t.startswith("glob"):
                p = p.rsplit("/", 1)[0]
                return any(p.startswith(x + "/") for x in deep)
            return any(p.startswith(x + "/") for x in deep) or os.path.dirname(p) in flat

        top = {t for t in top if not covered(t)}
        group = n.replace("-", "_") + suffix
        if top:
            root_groups[group] = (sorted(top), d)
            data.add(f"//:{group}")
        return data

    for n in order:
        p = by_name[n]
        d = pkg_dir[n]
        features = sorted(f for f in nodes[p["id"]]["features"] if f != "default")
        deps = sorted(label(x) for x in ws_deps(n, None))
        dev = sorted(label(x) for x in ws_deps(n, "dev") - ws_deps(n, None))
        data = data_labels(n, outside_files(d) | set(EXTRA.get(n, [])), "_repo_files")
        lib = any("lib" in t["kind"] for t in p["targets"])
        args = [
            f'    name = "{n}",',
            f'    crate_name = "{extern.get(n, n.replace("-", "_"))}",',
        ]
        if features:
            args.append(f"    crate_features = {json.dumps(features)},")
        if n in CFGS:
            args.append(f"    cfgs = {json.dumps(CFGS[n])},")
        if codecs[n]:
            args.append("    codecs = [\n" + "".join(f'        "@codecs//:{x}",\n' for x in sorted(codecs[n])) + "    ],")
        if n in FFMPEG:
            args.append("    ffmpeg = True,")
        if n in OPTIMIZED:
            args.append("    optimized = True,")
        if deps:
            args.append("    deps = [\n" + "".join(f'        "{x}",\n' for x in deps) + "    ],")
        if dev:
            args.append("    dev_deps = [\n" + "".join(f'        "{x}",\n' for x in dev) + "    ],")
        if data:
            args.append("    test_data = [\n" + "".join(f'        "{x}",\n' for x in sorted(data)) + "    ],")
        if n in LOCAL:
            args.append('    tags = ["no-remote-exec"],')
        skip = SKIP.get(n, []) + CURL.get(n, [])
        if skip:
            args.append("    test_skip = [\n" + "".join(f'        "{x}",\n' for x in skip) + "    ],")
        tests = sorted((t for t in p["targets"] if t["kind"] == ["test"] and t["name"] not in INTEGRATION_SKIP.get(n, ())), key=lambda t: t["name"]) if n in INTEGRATION else []
        if tests:
            root = os.path.join(ROOT, d)
            args.append("    integration = {\n" + "".join(f'        "{t["name"]}": "{os.path.relpath(t["src_path"], root)}",\n' for t in tests) + "    },")
            if more := data_labels(n, outside_files(d, "tests", INTEGRATION_SKIP.get(n, ())), "_integration_files") - data:
                args.append("    integration_data = [\n" + "".join(f'        "{x}",\n' for x in sorted(more)) + "    ],")
            with open(p["manifest_path"], "rb") as f:
                own_main = sorted(t["name"] for t in tomllib.load(f).get("test", []) if not t.get("harness", True))
            if own_main:
                args.append(f"    no_harness = {json.dumps(own_main)},")
            bins = {t["name"]: os.path.relpath(t["src_path"], root) for t in p["targets"] if t["kind"] == ["bin"]}
            started = "".join(open(t["src_path"], encoding="utf-8").read() for t in tests)
            if not lib and list(bins) != [n]:
                (program,) = bins
                args.append(f'    program = "{program}",')
            elif lib and (own := {b: f for b, f in sorted(bins.items()) if f"CARGO_BIN_EXE_{b}\"" in started}):
                args.append("    programs = {\n" + "".join(f'        "{b}": "{f}",\n' for b, f in own.items()) + "    },")
        macro = "simee_library" if lib else "simee_binary"
        builds[os.path.join(d, "BUILD.bazel")] = (
            HEADER + f'load("//bazel:crate.bzl", "{macro}")\n\nexports_files(["Cargo.toml"])\n\n'
            + f"{macro}(\n" + "\n".join(args) + "\n)\n"
        )

    root = HEADER + 'exports_files([\n    "Cargo.toml",\n    "Cargo.lock",\n])\n'
    # The on-device builds' tests read the shared fixtures, schemas and benchmark specs at the paths
    # AutoMobile's modules expect. A BUILD file at ondevice/ would take those files from the groups
    # below, so the root package serves them (docs/bazel.md "On-device iOS").
    root += (
        "\n# Files the on-device builds' tests read outside their own packages (ondevice/MAP.md).\n"
        "filegroup(\n    name = \"ondevice_test_data\",\n"
        '    srcs = glob([\n        "ondevice/benchmark/**",\n        "ondevice/schemas/**",\n        "ondevice/test/**",\n    ]),\n'
        '    visibility = ["//ondevice:__subpackages__"],\n)\n'
        "\n# The icons' R8 rules are made from its `iconName` list.\n"
        'exports_files(\n    ["ondevice/schemas/prototype-spec-contract.json"],\n'
        '    visibility = ["//ondevice/android/prototype-app-shell:__subpackages__"],\n)\n'
        "\n# The JSON schemas the Android protocol module carries as Java resources and the iOS prototype agent as text.\n"
        "filegroup(\n    name = \"ondevice_schemas\",\n"
        '    srcs = [\n'
        + "".join(f'        "ondevice/schemas/prototype-{n}.json",\n' for n in ("asset-contract", "platform-permissions", "spec-contract"))
        + "    ],\n"
        '    visibility = [\n        "//ondevice/android/protocol:__pkg__",\n        "//ondevice/ios/prototype-agent:__pkg__",\n    ],\n)\n'
    )
    for g, (srcs, d) in sorted(root_groups.items()):
        literal = [s for s in srcs if s.startswith('"')]
        globs = [s for s in srcs if not s.startswith('"')]
        parts = []
        if literal:
            parts.append("[\n" + "".join(f"        {s},\n" for s in literal) + "    ]")
        parts += globs
        root += (
            f"\n# Files above crates/ that {d}'s tests read.\nfilegroup(\n    name = \"{g}\",\n"
            f"    srcs = {' + '.join(parts)},\n    visibility = [\"//{d}:__pkg__\"],\n)\n"
        )
    builds["BUILD.bazel"] = root
    if missing := sorted(set(unwatched(root_groups))):
        print("tests read these, but .github/workflows/bazel.yml's `pull_request.paths` doesn't name them:", *missing, sep="\n  ",
              file=sys.stderr)
        return 1

    stale = []
    for path, text in sorted(builds.items()):
        full = os.path.join(ROOT, path)
        old = open(full).read() if os.path.exists(full) else None
        if old != text:
            stale.append(path)
            if check:
                # What differs, so a check that fails only on another host (CI) says why.
                sys.stdout.writelines(difflib.unified_diff(
                    (old or "").splitlines(True), text.splitlines(True), f"a/{path}", f"b/{path}"))
            if not check:
                with open(full, "w") as f:
                    f.write(text)
    if check and stale:
        print("stale (run scripts/bazel-gen.py):", *stale, sep="\n  ")
        return 1
    if not check:
        print(f"{len(builds)} BUILD files, {len(stale)} changed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
