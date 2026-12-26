// What mek (tinkworks/mek) checks on a pull request to simee, beside ci.yml (tinkworks/mek#158).
// `ci-ok` stays the required check. A job with a `report` posts a check of its own as it ends, `mek / <report>`,
// and ci.yml's `mek-route` job takes those for the jobs the MEK_JOBS variable names: scripts/ci/mek-route.sh maps
// each ci.yml job to its reports, so change both together. Without an answer the job runs on GitHub's runners.
//
// It runs ci.yml's Linux Rust jobs and nothing else on mek's machines; `linux`'s tests are shadows, which nothing
// waits for. What was cut (the rest of `checks`, `ondevice-android`, the Windows and KVM runs mek started on GitHub's
// runners) is in this file's history and in docs/development.md "mek". Don't name a job that was cut in MEK_JOBS: ci.yml would skip it and mek's
// verdict would pass without it.
//
// mek runs this on the files as they would be after the merge. The plan, repo-rules and lock-rules need no
// machine: they read the files from mek's git mirror of simee.

const { rust, desktop, reach } = await plan({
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
    // path naming windows outside docs, website and desktop). No job here reads it or `ondevice`; they stay because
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
const codecs = ["simee/openh264", "simee/hevc", "simee/vp9", "simee/av1"];
const emuCodecs = ["simee-emu/openh264", "simee-emu/hevc", "simee-emu/vp9", "simee-emu/av1"];
// The tests Bazel runs on grotz (bazel.yml, docs/bazel.md), which mek leaves to it: the library tests of these crates and
// `simee`'s binary tests. Not grotz's, so mek keeps them: integration tests, every other crate, and the tests below that
// need the codecs, ffmpeg or curl, or that bazel/crate.bzl skips. ci.yml's `linux` still gates all of them. When a
// crate gets a Bazel target, or loses it, change this list.
const onGrotz = [
  "simee-a11y",
  "simee-android",
  "simee-api",
  "simee-api-camera",
  "simee-api-core",
  "simee-audio",
  "simee-body",
  "simee-bundle",
  "simee-core",
  "simee-debug",
  "simee-emu-adbframe",
  "simee-emu-avd",
  "simee-emu-blockmath",
  "simee-emu-erofsmath",
  "simee-emu-ext4",
  "simee-emu-guestclock",
  "simee-emu-hvf",
  "simee-emu-proto",
  "simee-emu-rammap",
  "simee-emu-sparse",
  "simee-host",
  "simee-hostclock",
  "simee-mcp",
  "simee-netshape",
  "simee-plan",
  "simee-png",
  "simee-prefs-links",
  "simee-prototype",
  "simee-rtc",
  "simee-trace",
  "simee-whep-tests",
];
const notOnGrotz = [
  `not ((kind(lib) & (${onGrotz.map((name) => `package(=${name})`).join(" + ")})) + binary_id(=simee::bin/simee))`,
  "(package(=simee-api) & test(/^(record|scene_record|transcode|demo_render|demo_list|sdk_arm|sdk_arm_ios|host_test)::/))",
  "(package(=simee-android) & test(/^ctrlproxy_apk::/))",
  "(package(=simee-mcp) & test(/^docs_gen::/))",
  "(package(=simee) & test(/every_simee_command_in_an_error_parses$/))",
].join(" + ");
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
  // linux: the reached crates' tests that grotz doesn't run, with the codecs when the CLI is one of them.
  // NEXTEST_PROFILE as ci.yml sets it: .config/nextest.toml's `ci` profile retries a failed test once, so a test that
  // fails once on a loaded machine shows as FLAKY, not red. NEXTEST_NO_TESTS: grotz may have all of a change's tests.
  test({
    when: rust && crates.length > 0,
    profile: "ci",
    threads: 8,
    filter: notOnGrotz,
    env: { SIMEE_REQUIRE_FFMPEG: "1", NEXTEST_PROFILE: "ci", NEXTEST_NO_TESTS: "pass" },
    ...(reach.everything ? {} : { packages: crates }),
    ...(has("simee") ? { features: codecs } : {}),
  }),
  // linux-tls-off: the crates with `tls` and `inspect` again, with `simee` out of the selection so both are off.
  // grotz builds them with both on, so all their tests stay here.
  test({
    report: "linux-tls-off",
    when: rust && ["simee-netshape", "simee-mcp", "simee-api", "simee-api-stream", "simee-camera"].some(has),
    profile: "ci",
    threads: 8,
    env: { SIMEE_REQUIRE_FFMPEG: "1", NEXTEST_PROFILE: "ci" },
    packages: ["simee-netshape", "simee-mcp", "simee-api", "simee-api-stream", "simee-camera"],
  }),
  // wasm
  check({ report: "wasm", when: rust && (has("simee-core") || has("simee-body")), target: "wasm32-unknown-unknown", packages: ["simee-core", "simee-body"] }),
  // mac-cross-lint (root workspace, then the desktop's)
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
  // windows-cross-lint: the workspace's clippy for Windows through cargo-xwin.
  lint({ report: "windows-cross-lint", when: rust, target: "x86_64-pc-windows-msvc", noDefaultFeatures: true, profile: "ci" }),
];

await Promise.all([
  // Needs no machine, so its check comes first: `mek-route` reads any check as the sign that mek is at work.
  repoRules({ report: "repo-rules" }),
  // ci.yml's lock-rules job, which mek owns: duplicates and sources warn, in all four lock files, and
  // desktop/Cargo.lock stays in step with the root one (`lock-rules stale`) when a lockfile changed.
  lockRules({
    second: ["desktop/Cargo.lock", "tear/Cargo.lock", "website/Cargo.lock"],
    stale: "desktop/Cargo.lock",
  }),
  ...jobs,
]);
