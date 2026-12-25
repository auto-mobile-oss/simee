// What mek (tinkworks/mek) checks on a pull request to simee, beside ci.yml (tinkworks/mek#158).
// `ci-ok` stays the required check, and nothing waits for this pipeline (the MEK_JOBS variable is unset).
//
// Since 2026-12-25 it runs ci.yml's Linux clippy, rustdoc and wasm jobs on mek's machines, as shadows: a trial of
// whether mek answers them sooner than ci.yml when each has a warm slot. It runs no tests: those are for Bazel on
// grotz (bazel.yml, docs/bazel.md), and mek runs only what grotz doesn't cover. The time of the `mek` check is then the
// time of that set, so a job that isn't in it doesn't belong here while the trial runs. What was cut (the tests, the rest of
// `checks`, `ondevice-android`, the Windows and KVM runs mek started on GitHub's runners) is in this file's history
// and in docs/development.md "mek". Don't name a job that was cut in MEK_JOBS: ci.yml would skip it and mek's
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

// ci.yml's Linux Rust jobs but its tests, one mek job for each cargo command. The wasm and feature builds run only
// when a crate they cover is reached (reach.crates is every crate when the plan can't tell).
const has = (name) => reach.crates.includes(name);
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
  // linux-lint
  lint({ when: rust, profile: "ci" }),
  docs({ when: rust, profile: "ci" }),
  lint({ when: rust && has("simee"), profile: "ci", features: [...codecs, ...emuCodecs] }),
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
];

await Promise.all([
  repoRules(),
  // ci.yml's lock-rules job, which mek owns: duplicates and sources warn, in all four lock files, and
  // desktop/Cargo.lock stays in step with the root one (`lock-rules stale`) when a lockfile changed.
  lockRules({
    second: ["desktop/Cargo.lock", "tear/Cargo.lock", "website/Cargo.lock"],
    stale: "desktop/Cargo.lock",
  }),
  ...jobs,
]);
