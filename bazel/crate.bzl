"""One macro per workspace crate: the library and its unit tests, from the crate's Cargo.toml."""

load("@crates//:defs.bzl", "aliases", "all_crate_deps")
load("@rules_rust//cargo:defs.bzl", "extract_cargo_lints")
load("@rules_rust//rust:defs.bzl", "rust_library", "rust_test")

def simee_library(name, crate_name, deps = [], dev_deps = [], test_data = [], test_tags = [], crate_features = [], test_features = []):
    """A library crate and its `:unit` tests.

    `crate_name` is the name the workspace's other crates use (`sim_core` for `simee-core`).

    `deps` and `dev_deps` are the workspace's own crates; `test_data` names other crates' `:testdata`
    that this crate's tests read. `test_tags` go on the `:unit` test.
    """
    extract_cargo_lints(
        name = "lints",
        manifest = "Cargo.toml",
        workspace = "//:Cargo.toml",
    )
    files = native.glob(["testdata/**", "tests/**", "examples/**", "proptest-regressions/**"], allow_empty = True)

    # What `src/` holds besides Rust, for `include_str!` (an entitlements file, a JSON schema).
    src_files = native.glob(["src/**"], exclude = ["src/**/*.rs"], allow_empty = True)
    native.filegroup(
        name = "testdata",
        srcs = files,
        visibility = ["//visibility:public"],
    )

    # A test's `env!("CARGO_MANIFEST_DIR")` is a path relative to the runfiles root, where it runs.
    env = {"CARGO_MANIFEST_DIR": native.package_name()}
    rust_library(
        name = name,
        srcs = native.glob(["src/**/*.rs"]),
        aliases = aliases(),
        compile_data = files + src_files,
        crate_features = crate_features,
        crate_name = crate_name,
        lint_config = ":lints",
        proc_macro_deps = all_crate_deps(proc_macro = True),
        visibility = ["//visibility:public"],
        deps = all_crate_deps(normal = True) + deps,
    )
    rust_test(
        name = "unit",
        size = "medium",
        tags = test_tags,
        aliases = aliases(normal_dev = True, proc_macro_dev = True),
        crate = ":" + name,
        crate_features = test_features,
        compile_data = files + src_files + test_data,
        data = files + test_data,
        env = env,
        rustc_env = env,
        lint_config = ":lints",
        proc_macro_deps = all_crate_deps(proc_macro_dev = True),
        deps = all_crate_deps(normal_dev = True) + dev_deps,
    )
