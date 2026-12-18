# Bazel pilot

A pilot of a second build next to Cargo. It covers `simee-core` and the three crates below it:
`simee-trace`, `simee-a11y` and `simee-emu-proto`. The question is whether Bazel and
[grotz](https://github.com/tinkworks/grotz) make simee's CI faster. grotz is a remote cache and
x86_64 Linux build machine on Fly.io. Cargo stays the build every check and release uses.

```bash
bazel test //crates/...                 # the four crates' unit tests, on this machine
bazel test --config=rbe //crates/...    # the same, compiled and run on grotz (Linux x86_64)
```

`bazelisk`, or any `bazel` that reads `.bazelversion`, is the only thing to install. `--config=rbe`
needs a Linux x86_64 client. From a Mac, the test that runs locally (below) can't use the Linux
tools that grotz built.

## Using grotz

simee's tenant is the grotz app made by `tenant.sh create simee`. Its address and key go in
`user.bazelrc` at the repository root, which git ignores. Never commit either one: whoever knows the
address can wake the machine, and the key lets them build on it.

```
build:cache --remote_cache=grpcs://<app>.fly.dev
build:cache --remote_header=x-grotz-key=<key>
build:cache --remote_header=x-grotz-client=auto-mobile-oss/simee/<laptop|ci>
build:rbe --remote_executor=grpcs://<app>.fly.dev
```

CI is `.github/workflows/bazel.yml`. It runs on main and on pull requests that touch the four
crates or the Bazel files, using the repository secrets `GROTZ_APP` and `GROTZ_KEY`. It isn't part
of `ci-ok`. Its summary gives Bazel's time and Cargo's for the same tests. Without the secrets, for
example on a fork's pull request, Bazel builds on the runner with no cache.

## What it covers

- **Bazel files.** Each crate's library and its unit tests come from `simee_library`
  (`bazel/crate.bzl`). Third-party crates come from `Cargo.toml` and `Cargo.lock` through
  crate_universe, and `MODULE.bazel` names the toolchain that `rust-toolchain.toml` pins.
- **Same tests as Cargo.** Run locally on 2026-12-17, both ran 3,467 tests for `simee-core`, 309 for
  `simee-a11y`, 258 for `simee-trace` and 125 for `simee-emu-proto`.
- **Crate names.** A crate's Bazel `crate_name` is the name the workspace uses for it (`sim_core`),
  not the package name (`simee_core`).
- **The `testing` feature.** `simee-emu-proto` is built with `testing` on, because `simee-core`'s
  tests use it, and its library and tests must link the same build.
- **Files a test reads.** A test reads its crate's `testdata/`, `tests/`, `examples/`, and the
  non-Rust files in `src/`. A crate's `test_data` names other crates' `:testdata`, and
  `//:sim_core_test_files` lists the files outside `crates/`.
- **`simee-core`'s tests run on the client.** grotz's buildfarm workers link each top-level input
  directory into the work tree, so an `include_str!` that climbs above `crates/` (to `docs/` or
  `ondevice/`) leaves the input tree there. Their tag is `no-remote-exec` until grotz builds with
  real input directories. The build is still cached on grotz.

Not covered: the other crates, macOS-only code, features other than the defaults, doctests (off
in the workspace), and clippy.
