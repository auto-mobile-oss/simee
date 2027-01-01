// What mek (tinkworks/mek) checks on a pull request to simee, beside ci.yml (tinkworks/mek#158).
// `ci-ok` stays the required check. A job with a `report` posts a check of its own as it ends, `mek / <report>`,
// and ci.yml's `mek-route` job takes those for the jobs the MEK_JOBS variable names: scripts/ci/mek-route.sh maps
// each ci.yml job to its reports, so change both together. Without an answer the job runs on GitHub's runners.
//
// It runs ci.yml's Linux Rust jobs on mek's machines, and `ondevice-android`. It runs `checks` and `script-tests` too, less what `checks-host` runs. What was cut (the Windows and KVM runs mek started on GitHub's
// runners) is in this file's history and in docs/development.md "mek". Don't name a job that was cut in MEK_JOBS: ci.yml would skip it and mek's
// verdict would pass without it.
//
// mek runs this on the files as they would be after the merge. The plan, repo-rules and lock-rules need no
// machine: they read the files from mek's git mirror of simee.
// `test({ on: "mac" })` runs the tests that can differ on macOS on the owner's Mac through mek's runner (tinkworks/mek#231,
// docs/runners.md there), beside ci.yml's `lint-test`; nothing waits for it.

// Files outside the crates that no rule below would cover, and an uncovered path runs everything. The Rust and desktop
// jobs keep running for them (tests read docs/api.md and clients/methods.json); `ondevice-android` reads none.
const shared = [".github/**", "*.md", "clients/**", "docs/*.md", "scripts/**"];

const { rust, desktop, ondevice, reach } = await plan({
  // Paths no build or test of the root workspace reads. Not `docs/api.md` or `docs/mcp.md`
  // (xtask's tests check them), nor `desktop/` (a CLI test reads its sources, ci-scope.py #3951).
  nothing: [
    "changelog.d/**",
    "docs/design/**",
    "docs/reference/**",
    "docs/research/**",
    "player/**",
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
        ...shared,
      ],
    },
    // The desktop workspace, the root crates it links and the 3D scene it draws with (player/scene, and the manifest that crate
    // inherits from; `nothing` above takes no path from a check that names it): mac-cross-lint's desktop clippy.
    desktop: {
      paths: [".cargo/**", "Cargo.lock", "Cargo.toml", "crates/**", "desktop/**", "player/Cargo.lock", "player/Cargo.toml", "player/scene/**", "rust-toolchain.toml", ...shared],
    },
    // scripts/ci/windows-scope.sh: the Windows test jobs run for a Windows-only file (sim-winpipe, emu-whpx, or a
    // path naming windows outside docs, website and desktop). No job here reads it; it stays because
    // a path no rule covers runs everything.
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
        "crates/sim-prototype/contract/**",
        "crates/sim-prototype/testdata/prototype-spec/**",
        "ondevice/**",
        "scripts/ondevice-bazel-pin.py",
        "scripts/ondevice-build.sh",
        "scripts/ondevice-test-failures.py",
      ],
    },
  },
  // The workspace crates the change reaches, from Cargo.lock and the crates' Cargo.toml (one-unit):
  // compared with ci-scope.py's `tests=` while both run.
  reach: true,
});

// ci.yml's Linux Rust jobs, one mek job for each cargo command. Smart about what they build: tests only for the
// crates the change reaches (reach.crates is every crate when the plan can't tell), the wasm and feature builds only
// when a crate they cover is reached.
const crates = reach.crates;
const has = (name) => crates.includes(name);
const codecs = ["simee/openh264", "simee/hevc", "simee/vp8", "simee/vp9", "simee/av1", "simee/aac", "simee/opus"];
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
  // linux-lint
  lint({ report: "linux-lint", when: rust, profile: "ci" }),
  // `rustdoc`, not `docs`: on a warm slot `cargo doc` merges every crate into the output of the job before it (a
  // median of 466 s, up to 941, over 23 merges, 2026-12-26); `rustdoc` writes none, and skips a crate that passed.
  rustdoc({ report: "linux-doc", when: rust, profile: "ci" }),
  lint({ report: "linux-lint-codecs", when: rust && (has("simee") || has("simee-emu")), profile: "ci", features: [...codecs, ...emuCodecs] }),
  // linux: every test of the workspace, as ci.yml's job runs them, on one machine: two would each build it all.
  // Not only the reached crates' tests, nor only those Bazel leaves out: `linux` runs them all. The ones that need a device or a
  // program these machines don't have skip themselves here and run in ci.yml's `linux-host` (scripts/ci/linux-host-tests.sh).
  // NEXTEST_PROFILE as ci.yml sets it: .config/nextest.toml's `ci` profile retries a failed test once, so a test that
  // fails once on a loaded machine shows as FLAKY, not red.
  test({
    report: "linux-tests",
    when: rust,
    profile: "ci",
    threads: 16,
    env: { SIMEE_REQUIRE_FFMPEG: "1", NEXTEST_PROFILE: "ci" },
    features: codecs,
  }),
  // linux-tls-off: the crates with `tls` and `inspect` again, with `simee` out of the selection so both are off.
  test({
    report: "linux-tls-off",
    when: rust && ["simee-netshape", "simee-mcp", "simee-api", "simee-api-record", "simee-api-stream", "simee-camera"].some(has),
    profile: "ci",
    threads: 8,
    env: { SIMEE_REQUIRE_FFMPEG: "1", NEXTEST_PROFILE: "ci" },
    packages: ["simee-netshape", "simee-mcp", "simee-api", "simee-api-record", "simee-api-stream", "simee-camera"],
  }),
  // wasm
  check({ report: "wasm", when: rust && (has("simee-core") || has("simee-body") || has("simee-recording")), target: "wasm32-unknown-unknown", packages: ["simee-core", "simee-body", "simee-recording"] }),
  // mac-cross-lint (root workspace, then the desktop's and its 3D scene's)
  lint({ report: "mac-lint", when: rust, ...mac }),
  // `docs`, not `rustdoc`: with a `cfg`, mek's `rustdoc` takes its own `with-cfg` for rustdoc and fails (2026-12-26).
  docs({ report: "mac-doc", when: rust, ...mac }),
  lint({
    report: "mac-lint-desktop",
    when: desktop,
    workspace: "desktop",
    target: "aarch64-apple-darwin",
    cfg: ["simee_no_apple_sdk"],
    env: { CC_aarch64_apple_darwin: "clang", LIBSQLITE3_SYS_USE_PKG_CONFIG: "1" },
    profile: "ci",
  }),
  // The desktop's 3D renderer, in the player's workspace: the desktop's clippy denies no warning in it.
  lint({
    report: "mac-lint-scene",
    when: desktop,
    workspace: "player",
    packages: ["simee-scene"],
    features: ["simee-scene/compose"],
    target: "aarch64-apple-darwin",
    cfg: ["simee_no_apple_sdk"],
    env: { CC_aarch64_apple_darwin: "clang", LIBSQLITE3_SYS_USE_PKG_CONFIG: "1" },
    profile: "ci",
  }),
  // windows-cross-lint, with plain cargo as in ci.yml: `xwin: false` keeps Microsoft's files out (tinkworks/mek#608).
  lint({
    report: "windows-cross-lint",
    when: rust,
    target: "x86_64-pc-windows-msvc",
    noDefaultFeatures: true,
    cfg: ["simee_no_cross_c"],
    xwin: false,
    profile: "ci",
  }),
];

// .config/macos-tests.txt's crates but simee-whep-tests, whose browser tests are a step of their own in
// lint-test. Of them, the ones this change reaches (one-unit, through plan's `reach`).
const MAC_CRATES = [
  "simee",
  "simee-android",
  "simee-api",
  "simee-api-android",
  "simee-api-base",
  "simee-api-camera",
  "simee-api-core",
  "simee-api-engine",
  "simee-api-record",
  "simee-api-stream",
  "simee-api-tooling",
  "simee-apk",
  "simee-apple-tooling",
  "simee-audio",
  "simee-body",
  "simee-bundle",
  "simee-camera",
  "simee-core",
  "simee-coresim",
  "simee-emu",
  "simee-emu-a64diff",
  "simee-emu-a64run",
  "simee-emu-avd",
  "simee-emu-container",
  "simee-emu-elfload",
  "simee-emu-hostart",
  "simee-emu-gfxstream",
  "simee-emu-hvf",
  "simee-emu-kvm",
  "simee-emu-sdk",
  "simee-emu-sparse",
  "simee-emu-supervisor",
  "simee-emu-vmm",
  "simee-emu-x86cache",
  "simee-emu-x86diff",
  "simee-emu-x86run",
  "simee-emu-x86soft",
  "simee-encode",
  "simee-guest",
  "simee-host",
  "simee-hostapp",
  "simee-hostclock",
  "simee-ios-guest",
  "simee-mcp",
  "simee-netshape",
  "simee-plan",
  "simee-prefs-links",
  "simee-recording",
  "simee-rtc",
  "simee-ui",
];
const onMac = MAC_CRATES.filter(has);
// Of those, only the tests that can behave differently on macOS than on Linux, where linux already runs every
// test (plan's reach.platforms.macos, one-unit's platforms scan): the tests under the modules and targets with
// a macOS cfg, or a whole crate whose manifest, build script or C differs. Every test of onMac when the plan
// can't tell.
const macos = reach.platforms?.macos;
const macCrates = !macos || macos.everything ? onMac : onMac.filter((c) => macos.crates.includes(c));
const macTerms = macCrates.map((c) => (macos && !macos.everything && macos.tests?.[c]) || `package(=${c})`);
// mek refuses a filter over 8192 bytes, even of a job whose `when` is false, and then no job of the run gets an answer. So the
// longest terms give way to their whole crates until it fits: more tests, never fewer. It refuses an empty one the same way: that is
// `none()`, for a change that reaches no crate of the Mac's.
const longestFirst = macTerms.map((_, i) => i).sort((a, b) => macTerms[b].length - macTerms[a].length);
for (const i of longestFirst) {
  if (macTerms.join(" | ").length <= 8192) break;
  macTerms[i] = `package(=${macCrates[i]})`;
}

await Promise.all([
  // Needs no machine, so its check comes first: `mek-route` reads any check as the sign that mek is at work.
  repoRules({ report: "repo-rules" }),
  // ci.yml's lock-rules job, which mek owns: duplicates and sources warn, in every lock file, and
  // desktop/Cargo.lock stays in step with the root one (`lock-rules stale`) when a lockfile changed.
  lockRules({
    second: ["desktop/Cargo.lock", "player/Cargo.lock", "tear/Cargo.lock", "website/Cargo.lock"],
    stale: "desktop/Cargo.lock",
  }),
  ...jobs,
  // ondevice-android, without host_app's tests, which ci.yml's `host-app` runs. The targets are the ones scripts/ondevice-build.sh --test builds (scripts/ci/test-mek-check.sh compares
  // them). mek fetches with the network and builds offline on a warm slot, reading grotz through mek job's proxy.
  bazel({
    report: "ondevice-android", // the name scripts/ci/mek-route.sh maps the job to
    when: ondevice,
    command: "test",
    // grotz-keys: the platform GitHub's job builds for on grotz, so its results are found in the cache (.bazelrc).
    configs: ["android", "ci", "grotz-keys"],
    targets: [
      "//ondevice/android:apks",
      "//ondevice/android:dependency_boundaries",
      "//bazel/android/testing:runner_test",
      "//bazel/android/testing:host_art_dexer_test",
      "//ondevice/android/protocol:tests",
      "//ondevice/android/test-plan-validation:tests",
      "//ondevice/android/junit-runner:tests",
      "//ondevice/android/prototype-compose:tests",
      "//ondevice/android/prototype-map-maplibre:tests",
      "//ondevice/android/prototype-video-media3:tests",
      "//ondevice/android/prototype-recorder:tests",
      "//ondevice/android/prototype-saved:tests",
      "//ondevice/android/prototype-app-shell:tests",
      "//ondevice/android/prototype-app-shell/map:tests",
      "//ondevice/android/protoviewer:tests",
      "//ondevice/android/auto-mobile-sdk:tests",
      "//ondevice/android/control-proxy:tests",
    ],
  }),
  // Most of ci.yml's `checks` and its `script-tests`, on every change. `together` runs its checks side by side on one machine. The rest
  // of the two (scripts/ci/checks.sh's `repo` and `dex` lanes, and the links) runs in ci.yml's `checks-host`, which waits for these
  // reports: change them together with scripts/ci/mek-route.sh.
  together({
    checks: [
      { function: "textLint", report: "checks-text", tools: ["typos"] },
      { function: "shellLint", report: "checks-shell", tools: ["shellcheck", "shfmt", "actionlint", "yamllint"] },
      { function: "format", report: "checks-fmt" },
      { function: "format", report: "checks-fmt-files", files: ["desktop/src/main.rs", "tear/src/main.rs", "player/core-web/src/lib.rs", "player/scene/src/lib.rs", "player/scene-web/src/lib.rs"] },
      { function: "check", report: "checks-lock-desktop", locked: true, workspace: "desktop" },
      { function: "check", report: "checks-lock-website", locked: true, workspace: "website" },
      { function: "check", report: "checks-lock-player", locked: true, workspace: "player" },
      { function: "check", report: "checks-lock-tear", locked: true, workspace: "tear" },
      { function: "pythonTest", report: "checks-python-tests", paths: ["clients/python/tests"] },
      { function: "pythonLint", report: "checks-python-lint", workspace: "clients/python" },
      { function: "goFormat", report: "checks-go-fmt", workspace: "clients/go" },
      { function: "goTest", report: "checks-go-test", workspace: "clients/go" },
    ],
  }),
  shellTest({
    report: "script-tests",
    paths: ["scripts/**/test-*.sh"],
    excludeFile: "scripts/script-tests-exceptions.txt",
    firstFile: "scripts/script-tests-slow.txt",
  }),
  // lint-test (crates)'s tests on the owner's Mac, as a user of their own with no network, on the `ci`
  // profile: of the crates of .config/macos-tests.txt (MAC_CRATES) that the change reaches, the tests
  // that can differ on macOS (macTerms). Not here yet: lint-test's MediaMTX binary
  // (scripts/mediamtx-fetch.sh, SIMEE_REQUIRE_MEDIAMTX), so simee-rtc's MediaMTX tests skip on the Mac's job.
  test({
    when: rust && macTerms.length > 0,
    on: "mac",
    // A failure, or no runner asking for work, leaves `mek` green: its title then counts "1 advisory job failed" and its
    // table names the job. Take this out when something is to rely on the job.
    advisory: true,
    profile: "ci",
    packages: macCrates,
    filter: macTerms.join(" | ") || "none()",
  }),
]);
