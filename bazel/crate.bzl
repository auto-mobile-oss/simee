"""One macro per workspace crate: the library (or binary) and its unit tests, from the crate's Cargo.toml.

scripts/bazel-gen.py writes each crate's call from Cargo's metadata; docs/bazel.md.
"""

load("@crates//:defs.bzl", "aliases", "all_crate_deps")
load("@rules_rust//cargo:defs.bzl", "extract_cargo_lints")
load("@rules_rust//rust:defs.bzl", "rust_binary", "rust_library", "rust_test")
load("@rules_shell//shell:sh_test.bzl", "sh_test")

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
    # `RUST_MIN_STACK` is .cargo/config.toml's: a debug build's clap parser for every `simee` command
    # overflows a test thread's default 2 MiB.
    test_env = {"CARGO_MANIFEST_DIR": pkg, "RUST_MIN_STACK": "8388608", "SIMEE_REPO_ROOT": "."}
    args = []
    for t in test_skip:
        args += ["--skip", t]
    return files, src_files, env, test_env, args

def simee_library(name, crate_name, deps = [], dev_deps = [], test_data = [], tags = [], test_tags = [], test_skip = [], crate_features = [], test_features = []):
    """A library crate and its `:unit` tests.

    `crate_name` is the name the workspace's other crates use (`sim_core` for `simee-core`).

    `deps` and `dev_deps` are the workspace's own crates; `test_data` names other crates' `:testdata`
    and the root's filegroups that this crate's tests read (its library's `include_str!`s too).
    `tags` go on the library and its test, `test_tags` on the `:unit` test only, and `test_skip`
    names unit tests Bazel doesn't run.
    """
    files, src_files, env, test_env, args = _common(test_skip)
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
        tags = tags,
        visibility = ["//visibility:public"],
        deps = all_crate_deps(normal = True) + deps,
    )
    rust_test(
        name = "unit_bin",
        size = "medium",
        tags = tags + test_tags + ["manual"],
        aliases = aliases(normal_dev = True, proc_macro_dev = True),
        crate = ":" + name,
        # The test compiles the library's sources again, with features of its own: the library's.
        crate_features = crate_features + test_features,
        compile_data = files + src_files + test_data,
        data = files + test_data,
        env = test_env,
        rustc_env = env,
        lint_config = ":lints",
        proc_macro_deps = all_crate_deps(proc_macro_dev = True),
        deps = all_crate_deps(normal_dev = True) + dev_deps,
    )
    _unit(args, files + test_data, tags + test_tags, test_env)

def simee_binary(name, crate_name, deps = [], dev_deps = [], test_data = [], tags = [], test_tags = [], test_skip = [], crate_features = []):
    """A binary crate (`src/main.rs`) and its `:unit` tests; the arguments are `simee_library`'s."""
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
        visibility = ["//visibility:public"],
        deps = all_crate_deps(normal = True) + deps,
    )
    rust_test(
        name = "unit_bin",
        size = "medium",
        tags = tags + test_tags + ["manual"],
        aliases = aliases(normal = True, normal_dev = True, proc_macro_dev = True),
        crate_features = crate_features,
        crate_name = crate_name,
        crate_root = "src/main.rs",
        srcs = native.glob(["src/**/*.rs"]),
        compile_data = files + src_files + test_data,
        data = files + test_data,
        env = test_env,
        rustc_env = env,
        lint_config = ":lints",
        proc_macro_deps = all_crate_deps(proc_macro = True, proc_macro_dev = True),
        deps = all_crate_deps(normal = True, normal_dev = True) + deps + dev_deps,
    )
    _unit(args, files + test_data, tags + test_tags, test_env)

def _unit(args, data, tags, env):
    """`:unit`, `:unit_bin` run by bazel/test.sh, which gives it a TMPDIR of its own."""
    sh_test(
        name = "unit",
        size = "medium",
        srcs = ["//bazel:test.sh"],
        args = ["$(rootpath :unit_bin)"] + args,
        data = [":unit_bin"] + data,
        env = env,
        tags = tags,
    )
