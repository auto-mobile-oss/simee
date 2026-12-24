// What mek (tinkworks/mek) checks on a pull request to simee, beside ci.yml (tinkworks/mek#158).
// simee hands mek one ci.yml job at a time (tinkworks/mek#161), and `ci-ok` stays the required check:
// it takes `mek / lockRules` for the lock-rules job and `mek / ondevice-android` for the `ondevice-android` job
// (scripts/ci/mek-check.sh, scripts/ci/job-scope.sh). The plan and repoRules
// are still shadows, compared with ci.yml's.
//
// mek runs this on the files as they would be after the merge. The plan, repo-rules and lock-rules
// need no machine: they read the files from mek's git mirror of simee. `format` runs on a Fly machine
// of mek's, with no network: a shadow of the `checks` job's three format steps, compared with them
// while both run, that nothing waits for yet (tinkworks/mek#161). Each job's check goes up as soon as
// it has its answer (tinkworks/mek#258), so lockRules' check, which ci-ok reads, never waits for a machine.
// `bazel` is `ondevice-android` on a mek machine, with `report: "ondevice-android"` (tinkworks/mek#455): mek posts
// `mek / ondevice-android` the moment it ends, and the ci.yml job takes that check (scripts/ci/job-scope.sh), running
// itself only when mek posts none in time. The rest of
// ci.yml's pull request jobs (checks, linux-lint, linux, linux-tls-off, wasm, mac-cross-lint) are shadows here
// too, so the `MEK_JOBS` switch can hand any of them to mek; what mek can't run yet is listed in
// docs/development.md "mek".
// `test({ on: "mac" })` runs lint-test's crates on the owner's Mac through mek's runner (tinkworks/mek#231,
// docs/runners.md there), a shadow of ci.yml's `lint-test` the same way.

// `checks`: cargo fmt --all --check, then rustfmt on the two other workspaces' entry files. Called first,
// before the plan is awaited: a machine job's machine starts at its call, so it boots while the plan
// and the rules are answered. On every pull request, as ci.yml's `checks` runs them.
const formats = [format(), format({ files: ["desktop/src/main.rs", "tear/src/main.rs"] })];

const { rust, ondevice, desktop, windows, reach } = await plan({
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
    // The desktop workspace and the root crates it links: mac-cross-lint's desktop clippy.
    desktop: {
      paths: [".cargo/**", "Cargo.lock", "Cargo.toml", "crates/**", "desktop/**", "rust-toolchain.toml"],
    },
    // scripts/ci/windows-scope.sh: the Windows test jobs run for a Windows-only file (sim-winpipe, emu-whpx, or a
    // path naming windows outside docs, website and desktop). The `ci:windows` label is read below.
    windows: {
      paths: ["crates/sim-winpipe/**", "crates/emu-whpx/**", "**/*windows*", "**/*Windows*"],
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

// The rest of ci.yml's pull request jobs, as shadows each job's MEK_JOBS switch can hand over (#4478). Smart about
// what they build: tests only for the crates the change reaches (reach.crates is every crate when the plan can't
// tell), the wasm and feature builds only when a crate they cover is reached.
const crates = reach.crates;
const has = (name) => crates.includes(name);
const codecs = ["simee/openh264", "simee/hevc", "simee/vp9", "simee/av1"];
const emuCodecs = ["simee-emu/openh264", "simee-emu/hevc", "simee-emu/vp9", "simee-emu/av1"];
// The macOS cross-lint's options: AGENTS.md's command, with no Apple SDK.
const mac = {
  target: "aarch64-apple-darwin",
  noDefaultFeatures: true,
  cfg: ["simee_no_apple_sdk"],
  env: { LIBSQLITE3_SYS_USE_PKG_CONFIG: "1" },
  profile: "ci",
};
const jobs = [
  // checks: the steps besides format, repo-rules and lock-rules (above).
  // scripts/check-feature-unification.py's three commands build every registry dependency with one feature set.
  features({
    runs: [
      { function: "lint" },
      { function: "lint", features: [...codecs, ...emuCodecs] },
      { function: "docs" },
    ],
  }),
  // desktop/, website/ and tear/ lockfiles still match the root crates they link (`cargo metadata --locked`).
  check({ locked: true, workspace: "desktop" }),
  check({ locked: true, workspace: "website" }),
  check({ locked: true, workspace: "tear" }),
  // The Python client against its fake server (#4126), and `scripts/ci-scope.py check` as a test.
  pythonTest({ paths: ["clients/python/tests", "scripts/pytests"] }),
  // scripts/lint.sh --require shellcheck shfmt actionlint yamllint (typos and lychee wait on mek).
  shellLint({ tools: ["shellcheck", "shfmt", "actionlint", "yamllint"] }),
  // linux-lint
  lint({ when: rust, profile: "ci" }),
  docs({ when: rust, profile: "ci" }),
  lint({ when: rust && has("simee"), profile: "ci", features: [...codecs, ...emuCodecs] }),
  // linux: the reached crates' tests, with the codecs when the CLI is one of them, in two shares on two machines
  // (every other test each, from one build). NEXTEST_PROFILE as ci.yml sets it: .config/nextest.toml's `ci` profile
  // retries a failed test once, so a test that fails once on a loaded machine shows as FLAKY, not red.
  ...["1/2", "2/2"].map((partition) =>
    test({
      when: rust && crates.length > 0,
      profile: "ci",
      threads: 8,
      partition,
      env: { SIMEE_REQUIRE_FFMPEG: "1", NEXTEST_PROFILE: "ci" },
      ...(reach.everything ? {} : { packages: crates }),
      ...(has("simee") ? { features: codecs } : {}),
    }),
  ),
  // linux-tls-off: the crates with `tls` and `inspect` again, with `simee` out of the selection so both are off.
  test({
    when: rust && ["simee-netshape", "simee-mcp", "simee-api", "simee-api-stream", "simee-camera"].some(has),
    profile: "ci",
    threads: 8,
    env: { SIMEE_REQUIRE_FFMPEG: "1", NEXTEST_PROFILE: "ci" },
    packages: ["simee-netshape", "simee-mcp", "simee-api", "simee-api-stream", "simee-camera"],
  }),
  // wasm
  check({ when: rust && (has("simee-core") || has("simee-body")), target: "wasm32-unknown-unknown", packages: ["simee-core", "simee-body"] }),
  // mac-cross-lint (root workspace, then the desktop's)
  lint({ when: rust, ...mac }),
  docs({ when: rust, ...mac }),
  lint({
    when: desktop,
    workspace: "desktop",
    target: "aarch64-apple-darwin",
    cfg: ["simee_no_apple_sdk"],
    env: { CC_aarch64_apple_darwin: "clang", LIBSQLITE3_SYS_USE_PKG_CONFIG: "1" },
    profile: "ci",
  }),
  // windows-cross-lint: the workspace's clippy for Windows through cargo-xwin.
  lint({ when: rust, target: "x86_64-pc-windows-msvc", noDefaultFeatures: true, profile: "ci" }),
  // kvm-arm64-smoke's clippy; its smoke boot needs KVM and runs on GitHub (below).
  lint({ when: rust, target: "aarch64-unknown-linux-gnu", profile: "ci" }),
  // checks: spelling and in-repository links, and every scripts/**/test-*.sh but those another workflow runs
  // (scripts/script-tests-exceptions.txt).
  textLint({ tools: ["typos", "lychee"] }),
  shellTest({
    paths: ["scripts/test-*.sh", "scripts/*/test-*.sh"],
    exclude: [
      "scripts/test-windows-matrix-summary.sh",
      "scripts/test-x86-boot-stage.sh",
      "scripts/bench/test-renderer-compare.sh",
      "scripts/bench/test-linux-history.sh",
    ],
  }),
  // What mek's machines can't run (no Windows, no /dev/kvm) runs on GitHub's runners, started by mek at the merge
  // through scripts/ci-dispatch's workflows, with its conclusion in mek's verdict (owner's choice, 2026-12-19).
  actions({
    when: windows || (change.labels || []).includes("ci:windows"),
    workflow: "ci-dispatch.yml",
    inputs: { workflow: "ci", jobs: "windows,windows-openh264" },
  }),
  actions({ when: rust && has("simee-emu-vmm"), workflow: "ci-dispatch.yml", inputs: { workflow: "ci", jobs: "kvm-arm64-smoke" } }),
  actions({ when: rust && has("simee-emu-kvm"), workflow: "mek-kvm.yml" }),
];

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
const onMac = MAC_CRATES.filter(has);
// Of those, only the tests that can behave differently on macOS than on Linux, where linux already runs every
// test (plan's reach.platforms.macos, one-unit's platforms scan): the tests under the modules and targets with
// a macOS cfg, or a whole crate whose manifest, build script or C differs. Every test of onMac when the plan
// can't tell.
const macos = reach.platforms?.macos;
const macCrates = !macos || macos.everything ? onMac : onMac.filter((c) => macos.crates.includes(c));
const macTerms = macCrates.map((c) => (macos && !macos.everything && macos.tests?.[c]) || `package(=${c})`);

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
  ...jobs,
  // `ondevice-android` (tinkworks/mek#230): the APKs and every module's unit tests, as
  // scripts/ondevice-build.sh --test android builds them. mek's fetch phase downloads the Bazel it
  // pins, fetches with the network (the SDK too: Bazel pins it, bazel/android/sdk.bzl) and keeps the
  // repository cache in its bucket by the module files' hash; the build then runs offline, reading
  // grotz through mek job's proxy. It runs on one of simee's warm slots (its output base outgrows a
  // clean machine's 8 GB disk) and waits for one when both are busy.
  bazel({
    report: "ondevice-android", // the name scripts/ci/job-scope.sh maps the job to: `mek / ondevice-android`
    when: ondevice,
    command: "test",
    configs: ["android", "ci"],
    targets: [
      "//ondevice/android:apks",
      "//bazel/android/testing:runner_test",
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
  // profile: of the crates of .config/macos-tests.txt (MAC_CRATES) that the change reaches, the tests
  // that can differ on macOS (macTerms). Not here yet: lint-test's MediaMTX binary
  // (scripts/mediamtx-fetch.sh, SIMEE_REQUIRE_MEDIAMTX), so simee-rtc's MediaMTX tests skip on the Mac's job.
  test({
    when: rust && macTerms.length > 0,
    on: "mac",
    profile: "ci",
    packages: macCrates,
    filter: macTerms.join(" | "),
  }),
]);
