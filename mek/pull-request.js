// What mek (tinkworks/mek) checks on a pull request to simee, beside ci.yml (tinkworks/mek#158).
// simee hands mek one ci.yml job at a time (tinkworks/mek#161), and `ci-ok` stays the required check:
// it takes `mek / lockRules` for the lock-rules job (scripts/ci/mek-check.sh). The plan and repoRules
// are still shadows, compared with ci.yml's.
//
// mek runs this on the files as they would be after the merge. The plan, repo-rules and lock-rules
// need no machine: they read the files from mek's git mirror of simee. `format` runs on a Fly machine
// of mek's, with no network: a shadow of the `checks` job's three format steps, compared with them
// while both run, that nothing waits for yet (tinkworks/mek#161). `test` runs on the owner's Mac through
// mek's runner (tinkworks/mek#231, docs/runners.md there): a shadow of ci.yml's `lint-test`, the same
// way. Each job's check goes up as soon as it has its answer (tinkworks/mek#258), so lockRules' check,
// which ci-ok reads, never waits for a machine.
// `bazel` is a shadow of `ondevice-android` on a mek machine, which nothing waits for either.

// `checks`: cargo fmt --all --check, then rustfmt on the two other workspaces' entry files. Called first,
// before the plan is awaited: a machine job's machine starts at its call, so it boots while the plan
// and the rules are answered. On every pull request, as ci.yml's `checks` runs them.
const formats = [format(), format({ files: ["desktop/src/main.rs", "tear/src/main.rs"] })];

const { rust, reach, ondevice } = await plan({
  // Paths no build or test of the root workspace reads. Not `docs/api.md` or `docs/mcp.md`
  // (xtask's tests check them), nor `desktop/` (a CLI test reads its sources, ci-scope.py #3951).
  nothing: [
    "changelog.d/**",
    "docs/design/**",
    "docs/reference/**",
    "docs/research/**",
    "tear/**",
    "verify/**",
    "website/**",
  ],
  check: {
    rust: {
      paths: [
        ".cargo/**",
        ".config/**",
        "Cargo.lock",
        "Cargo.toml",
        "apps/**",
        "crates/**",
        "rust-toolchain.toml",
        "xtask/**",
      ],
    },
    // ci-scope.py's ONDEVICE: what the `ondevice-android` job reads.
    ondevice: {
      paths: [
        ".bazelignore",
        ".bazelrc",
        ".bazelversion",
        "BUILD.bazel",
        "MODULE.bazel",
        "bazel/**",
        "ondevice/**",
        "scripts/ondevice-bazel-pin.py",
        "scripts/ondevice-build.sh",
      ],
    },
  },
  // The workspace crates the change reaches, from Cargo.lock and the crates' Cargo.toml (one-unit):
  // compared with ci-scope.py's `tests=` while both run.
  reach: true,
});

// .config/macos-tests.txt's crates but simee-whep-tests, whose browser tests are a step of their own in
// lint-test. Of them, the ones this change reaches (one-unit, through plan's `reach`).
const MAC_CRATES = [
  "simee",
  "simee-android",
  "simee-api",
  "simee-api-camera",
  "simee-api-core",
  "simee-api-stream",
  "simee-api-tooling",
  "simee-apple-tooling",
  "simee-audio",
  "simee-body",
  "simee-bundle",
  "simee-camera",
  "simee-core",
  "simee-coresim",
  "simee-emu",
  "simee-emu-avd",
  "simee-emu-container",
  "simee-emu-gfxstream",
  "simee-emu-hvf",
  "simee-emu-sdk",
  "simee-emu-sparse",
  "simee-emu-vmm",
  "simee-encode",
  "simee-host",
  "simee-hostclock",
  "simee-mcp",
  "simee-netshape",
  "simee-plan",
  "simee-prefs-links",
  "simee-recording",
  "simee-rtc",
];
const onMac = MAC_CRATES.filter((name) => reach.crates.includes(name));

await Promise.all([
  repoRules(),
  // ci.yml's lock-rules job, which mek owns: duplicates and sources warn, in all four lock files, and
  // desktop/Cargo.lock stays in step with the root one (`lock-rules stale`) when a lockfile changed.
  lockRules({
    second: ["desktop/Cargo.lock", "tear/Cargo.lock", "website/Cargo.lock"],
    stale: "desktop/Cargo.lock",
  }),
  formats[0],
  formats[1],
  // A shadow of `ondevice-android` (tinkworks/mek#230): the APKs and every module's unit tests, as
  // scripts/ondevice-build.sh --bazel --test builds them. mek's fetch phase downloads the Bazel it
  // pins, fetches with the network (the SDK too: Bazel pins it, bazel/android/sdk.bzl) and keeps the
  // repository cache in its bucket by the module files' hash; the build then runs offline, reading
  // grotz through mek job's proxy. It runs on one of simee's warm slots (its output base outgrows a
  // clean machine's 8 GB disk) and waits for one when both are busy.
  bazel({
    when: ondevice,
    command: "test",
    configs: ["android", "ci"],
    targets: [
      "//ondevice/android:apks",
      "//ondevice/android/auto-mobile-sdk:tests",
      "//ondevice/android/control-proxy:tests",
      "//ondevice/android/junit-runner:tests",
      "//ondevice/android/protocol:tests",
      "//ondevice/android/protoviewer:tests",
      "//ondevice/android/prototype-app-shell:tests",
      "//ondevice/android/prototype-compose:tests",
      "//ondevice/android/prototype-saved:tests",
      "//ondevice/android/test-plan-validation:tests",
    ],
  }),
  // lint-test (crates)'s tests on the owner's Mac, as a user of their own with no network, on the `ci`
  // profile: the crates of .config/macos-tests.txt (MAC_CRATES) that the change reaches. Every test of
  // each, as main's runs; ci.yml's PR filter within a crate (ci-scope.py mac-filter) is a script mek
  // doesn't run. Not here yet: lint-test's MediaMTX binary (scripts/mediamtx-fetch.sh,
  // SIMEE_REQUIRE_MEDIAMTX), so simee-rtc's MediaMTX tests skip on the Mac's job.
  test({
    when: rust && onMac.length > 0,
    on: "mac",
    profile: "ci",
    packages: onMac,
  }),
]);
