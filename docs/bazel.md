# Bazel pilot

A pilot of a second build next to Cargo. It covers `simee` and `simee-api` and the 31 workspace
crates they build on for x86_64 Linux: 33 crates, each library's unit tests and `simee`'s binary
tests. The question is whether Bazel and
[grotz](https://github.com/tinkworks/grotz) make simee's CI faster. grotz is a remote cache and
x86_64 Linux build machine on Fly.io. Cargo stays the build every check and release uses.

```bash
bazel test //crates/... //apps/...                 # the unit tests, on this machine
bazel test --config=rbe //crates/... //apps/...    # the same, compiled and run on grotz (Linux x86_64)
scripts/bazel-gen.py                               # rewrite the BUILD files after a Cargo change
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

CI is `.github/workflows/bazel.yml`. It runs on main and on pull requests that touch the crates
or the Bazel files, using the repository secrets `GROTZ_APP` and `GROTZ_KEY`. It isn't part
of `ci-ok`. Its summary gives Bazel's time and Cargo's for the same tests. Without the secrets, for
example on a fork's pull request, Bazel builds on the runner with no cache.

## What it covers

- **BUILD files from Cargo.** `scripts/bazel-gen.py` writes every crate's `BUILD.bazel` and the
  root's from `cargo metadata`: the workspace crates each one depends on, the features Cargo
  resolves for the workspace on x86_64 Linux, and the files outside the crate that its sources
  name by path. CI checks they are current (`--check`). Each crate goes through `simee_library`
  or `simee_binary` (`bazel/crate.bzl`). Third-party crates come from `Cargo.toml` and
  `Cargo.lock` through crate_universe, and `MODULE.bazel` names the toolchain that
  `rust-toolchain.toml` pins. The two workspace build scripts (`simee-encode`, `simee`) do nothing
  on Linux, so Bazel doesn't run them.
- **Same tests as Cargo, nearly.** CI runs `cargo test --lib --bins` on the same crates
  (`scripts/bazel-gen.py --packages`). Bazel skips some, listed with their reasons in
  `scripts/bazel-gen.py`: one reads the whole source tree, two read paths relative to the working
  directory (Cargo runs tests in the crate's directory, Bazel in the runfiles root), one lists
  `demos/` by file type, which a local Bazel's symlinked runfiles fail, one checks that a closed
  port stays closed (another test thread can take it), and the tests that run
  `curl` (in 4 crates), which grotz's build machine image lacks.
- **Tests share a process.** A Bazel test target runs its crate's tests as `cargo test` does, on
  threads of one process; CI's `cargo nextest` gives each test a process. Tests that hold a file
  lock or a port while another test spawns a child can flake under threads
  (`pool_runner`'s busy pool, `launchd_env`'s lock), as they would under `cargo test`.
- **Crate names.** A crate's Bazel `crate_name` is the name the workspace uses for it (`sim_core`),
  not the package name (`simee_core`).
- **Features.** A library and its tests build with the features Cargo turns on for the whole
  workspace (`simee-emu-proto`'s `testing`, `simee-api`'s `inspect`), so a library and everything
  linking it agree.
- **`CARGO_MANIFEST_DIR`** is `/proc/self/cwd/<crate>` on Linux: absolute, as some tests need, and
  the same on every machine, so a build machine's work directory never ends up in a library.
- **Files a test reads.** A crate's targets see every file of the crate but its Rust sources. A
  crate's `test_data` adds other crates' `:testdata` and a root filegroup for the files above
  `crates/` (docs, demos, ondevice fixtures) that its sources name.
- **Nothing climbs above `crates/` at compile time.** grotz's buildfarm workers link each
  top-level input directory into the work tree, so an `include_str!("../../../docs/api.md")`
  leaves the input tree there: `crates/..` is the link's parent, not the work tree. Tests read such
  files at run time instead (`CARGO_MANIFEST_DIR` joined, which `scripts/ci-scope.py` follows), where the
  whole runfiles tree is one directory. The one exception, `simee-whep-tests` (its `#[path]` module
  from `simee-rtc` includes `tests/mediamtx/mediamtx.yml`), is tagged `no-remote-exec` and builds
  on the client.
- **rules_rust is patched** (`bazel/rules_rust-build-script-data.patch`, by `single_version_override`
  in `MODULE.bazel`). crate_universe gives each third-party build script its crate's whole tree as
  `data`, and rules_rust 0.75 added every transitive dependency's build script data to every rustc
  action. `simee-api`'s compile had 5,695 inputs, 4,361 of them other crates' files (tests,
  READMEs, licenses); with the patch it has 1,383. A crate's own build script data and every
  dependency's `OUT_DIR` are still inputs. grotz materializes every input of every action
  (tinkworks/grotz#33), so this is most of its input setup time for simee.
- **Not the same as Cargo's profile.** Cargo's `[profile.dev]` settings (16 codegen units, line
  tables, opt-level 2 or 3 for a few hot dependencies) aren't carried over: Bazel builds
  `fastbuild` with rules_rust's defaults.

Not covered: the other crates (the emulator, desktop, website), macOS-only code, integration
tests, features other than the workspace's resolution, doctests (off in the workspace), and clippy.
