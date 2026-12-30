"""One macro per workspace crate: the library (or binary) and its unit tests, from the crate's Cargo.toml.

scripts/bazel-gen.py writes each crate's call from Cargo's metadata; docs/bazel.md.
"""

load("@crates//:defs.bzl", "aliases", "all_crate_deps", crate_aliases = "aliases")
load("@rules_rust//cargo:defs.bzl", "extract_cargo_lints")
load("@rules_rust//rust:defs.bzl", "rust_binary", "rust_library", "rust_test")

# rustc leaves debug assertions and overflow checks out of optimized code unless it is told not to, and tests need both.
_OPTIMIZED = ["-Copt-level=2", "-Cdebug-assertions=on", "-Coverflow-checks=on"]

# Absolute, as tests require; `/proc/self/cwd` is a test's runfiles root. The tests look ffmpeg up themselves, before a
# child has another working directory.
_FFMPEG_ENV = {
    "PATH": "/proc/self/cwd/../%s/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin" % Label("@ffmpeg//:ffmpeg").repo_name,
    "SIMEE_REQUIRE_FFMPEG": "1",
}

def _flags(cfgs, optimized):
    """rustc's flags for a crate: the cfgs its build script sets on x86_64 Linux, and optimizations."""
    flags = _OPTIMIZED if optimized else []
    if not cfgs:
        return flags
    linux = ["--cfg=" + c for c in cfgs]
    return flags + select({"//bazel:linux_x86_64": linux, "//conditions:default": []})

def _common(test_skip):
    extract_cargo_lints(
        name = "lints",
        manifest = "Cargo.toml",
        workspace = "//:Cargo.toml",
    )
    # Every file of the crate but its Rust sources: what `include_str!` and the tests read (testdata,
    # fixtures, `native/` sources, pin files, a JSON schema in `src/`).
    files = native.glob(["**"], exclude = ["src/**/*.rs", "BUILD.bazel"], allow_empty = True)
    src_files = []
    native.filegroup(
        name = "testdata",
        srcs = files,
        visibility = ["//visibility:public"],
    )

    # `env!("CARGO_MANIFEST_DIR")` names the crate's directory under the working directory, which is
    # the work tree when rustc runs and the runfiles root when a test does. On Linux it goes through
    # /proc/self/cwd, so it is absolute, as Cargo's is and as some tests require, and still the same
    # on every machine (rules_rust's default names the build machine's own work directory, so the
    # same inputs would give a different library on each). `SIMEE_REPO_ROOT` is where tests that
    # look the checkout up at run time find it (sim-mcp's `repo_root`): the runfiles root.
    pkg = native.package_name()
    env = select({
        "@platforms//os:linux": {"CARGO_MANIFEST_DIR": "/proc/self/cwd/" + pkg},
        "//conditions:default": {"CARGO_MANIFEST_DIR": pkg},
    })
    # `RUST_MIN_STACK` is .cargo/config.toml's, which says why.
    test_env = {"CARGO_MANIFEST_DIR": pkg, "RUST_MIN_STACK": "8388608", "SIMEE_REPO_ROOT": "."}
    args = []
    for t in test_skip:
        args += ["--skip", t]
    return files, src_files, env, test_env, args

def _integration(tests, programs, no_harness, aliases, compile_data, data, deps, rustc_env, env, **kwargs):
    """A crate's integration tests: `tests` is each one's name to its root file, `programs` each program's name, as Cargo
    has it, to its target, and `no_harness` the tests with a `main` of their own."""

    # `env!("CARGO_BIN_EXE_<name>")` is the program among the test's runfiles. /proc/self/cwd as in `_common`: a test
    # that starts the program in another directory canonicalizes the path first.
    pkg = native.package_name()
    paths = select({
        "@platforms//os:linux": {"CARGO_BIN_EXE_" + p: "/proc/self/cwd/%s/%s" % (pkg, t[1:]) for p, t in programs.items()},
        "//conditions:default": {"CARGO_BIN_EXE_" + p: "%s/%s" % (pkg, t[1:]) for p, t in programs.items()},
    })
    sources = native.glob(["src/**/*.rs"])
    for test, root in tests.items():
        rust_test(
            name = "test_" + test,
            size = "medium",
            aliases = crate_aliases(normal = True, normal_dev = True, proc_macro_dev = True) | aliases,
            crate_name = test.replace("-", "_"),
            crate_root = root,
            srcs = native.glob(["tests/**/*.rs"]),
            compile_data = compile_data + sources,
            data = data + sources + programs.values(),
            # Cargo's folder for a crate's integration tests, where theirs can make files.
            rustc_env = rustc_env | paths | {"CARGO_TARGET_TMPDIR": "/tmp"},
            lint_config = ":lints",
            proc_macro_deps = all_crate_deps(proc_macro = True, proc_macro_dev = True),
            deps = all_crate_deps(normal = True, normal_dev = True) + deps,
            use_libtest_harness = test not in no_harness,
            # A `main` of its own can't list its tests, which bazel/one_process.sh asks for.
            env = env | ({"SIMEE_ONE_PROCESS": "0"} if test in no_harness else {}),
            **kwargs
        )

def simee_library(name, crate_name, deps = [], dev_deps = [], test_data = [], tags = [], test_tags = [], test_skip = [], crate_features = [], test_features = [], optimized = False, cfgs = [], integration = {}, integration_data = [], no_harness = [], programs = {}, codecs = [], ffmpeg = False):
    """A library crate and its `:unit` tests.

    `crate_name` is the name the workspace's other crates use (`sim_core` for `simee-core`).

    `deps` and `dev_deps` are the workspace's own crates; `test_data` names other crates' `:testdata`
    and the root's filegroups that this crate's tests read (its library's `include_str!`s too).
    `tags` go on the library and its test, `test_tags` on the `:unit` test only, and `test_skip`
    names unit tests Bazel doesn't run. `optimized` compiles the library and its tests with optimizations, checks kept.
    `cfgs` are what the crate's build script sets on x86_64 Linux. `integration` is the crate's
    integration tests, name to root file, each a target of its own (`:test_<name>`), and
    `integration_data` the files outside the crate that only they read. `codecs` are the crates its
    codec features need, and `ffmpeg` puts ffmpeg and ffprobe on its tests' PATH. `programs` are the
    crate's own programs that its integration tests start, name to root file, and `no_harness` its
    integration tests with a `main` of their own.
    """
    rustc_flags = _flags(cfgs, optimized)
    files, src_files, env, test_env, args = _common(test_skip)
    deps = deps + codecs
    tools = []
    if ffmpeg:
        tools = ["@ffmpeg//:ffmpeg"]
        test_env = test_env | _FFMPEG_ENV
    rust_library(
        name = name,
        srcs = native.glob(["src/**/*.rs"]),
        aliases = aliases(),
        compile_data = files + src_files + test_data,
        crate_features = crate_features,
        crate_name = crate_name,
        lint_config = ":lints",
        proc_macro_deps = all_crate_deps(proc_macro = True),
        rustc_env = env,
        rustc_flags = rustc_flags,
        tags = tags,
        visibility = ["//visibility:public"],
        deps = all_crate_deps(normal = True) + deps,
    )
    rust_test(
        name = "unit",
        size = "medium",
        tags = tags + test_tags,
        aliases = aliases(normal_dev = True, proc_macro_dev = True),
        args = args,
        crate = ":" + name,
        # The test compiles the library's sources again, with features of its own: the library's.
        crate_features = crate_features + test_features,
        compile_data = files + src_files + test_data,
        data = files + test_data + tools,
        env = test_env,
        rustc_env = env,
        rustc_flags = rustc_flags,
        lint_config = ":lints",
        proc_macro_deps = all_crate_deps(proc_macro_dev = True),
        deps = all_crate_deps(normal_dev = True) + dev_deps,
    )
    for program, root in programs.items():
        rust_binary(
            name = program,
            srcs = [root],
            # As in `_integration`: Cargo names the library by its package here.
            aliases = aliases() | {":" + name: name.replace("-", "_")},
            compile_data = files,
            crate_features = crate_features,
            crate_name = program.replace("-", "_"),
            crate_root = root,
            tags = tags,
            lint_config = ":lints",
            proc_macro_deps = all_crate_deps(proc_macro = True),
            rustc_env = env,
            rustc_flags = rustc_flags,
            visibility = ["//visibility:public"],
            deps = all_crate_deps(normal = True) + deps + [":" + name],
        )
    _integration(
        integration,
        {program: ":" + program for program in programs},
        no_harness,
        # A crate's own tests name it as Cargo does, by its package.
        aliases = {":" + name: name.replace("-", "_")},
        crate_features = crate_features + test_features,
        compile_data = files + src_files + test_data + integration_data,
        data = files + test_data + integration_data + tools,
        deps = deps + dev_deps + [":" + name],
        env = test_env,
        rustc_env = env,
        rustc_flags = rustc_flags,
        tags = tags + test_tags,
    )

def simee_binary(name, crate_name, deps = [], dev_deps = [], test_data = [], tags = [], test_tags = [], test_skip = [], crate_features = [], cfgs = [], integration = {}, integration_data = [], no_harness = [], program = None):
    """A binary crate (`src/main.rs`) and its tests; the arguments are `simee_library`'s, and `program` is the
    program's name where that isn't the crate's."""
    rustc_flags = _flags(cfgs, False)
    files, src_files, env, test_env, args = _common(test_skip)
    rust_binary(
        name = name,
        srcs = native.glob(["src/**/*.rs"]),
        aliases = aliases(),
        compile_data = files + src_files + test_data,
        crate_features = crate_features,
        crate_name = crate_name,
        crate_root = "src/main.rs",
        tags = tags,
        lint_config = ":lints",
        proc_macro_deps = all_crate_deps(proc_macro = True),
        rustc_env = env,
        rustc_flags = rustc_flags,
        visibility = ["//visibility:public"],
        deps = all_crate_deps(normal = True) + deps,
    )
    rust_test(
        name = "unit",
        size = "medium",
        tags = tags + test_tags,
        aliases = aliases(normal = True, normal_dev = True, proc_macro_dev = True),
        args = args,
        crate_features = crate_features,
        crate_name = crate_name,
        crate_root = "src/main.rs",
        srcs = native.glob(["src/**/*.rs"]),
        compile_data = files + src_files + test_data,
        data = files + test_data,
        env = test_env,
        rustc_env = env,
        rustc_flags = rustc_flags,
        lint_config = ":lints",
        proc_macro_deps = all_crate_deps(proc_macro = True, proc_macro_dev = True),
        deps = all_crate_deps(normal = True, normal_dev = True) + deps + dev_deps,
    )
    _integration(
        integration,
        {program or name: ":" + name},
        no_harness,
        aliases = {},
        crate_features = crate_features,
        compile_data = files + src_files + test_data + integration_data,
        data = files + test_data + integration_data,
        deps = deps + dev_deps,
        env = test_env,
        rustc_env = env,
        rustc_flags = rustc_flags,
        tags = tags + test_tags,
    )
