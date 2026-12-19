// What mek (tinkworks/mek) checks on a pull request to simee, beside ci.yml (tinkworks/mek#158).
// simee hands mek one ci.yml job at a time (tinkworks/mek#161), and `ci-ok` stays the required check:
// it takes `mek / lockRules` for the lock-rules job (scripts/ci/mek-check.sh). The plan and repoRules
// are still shadows, compared with ci.yml's.
//
// mek runs this on the files as they would be after the merge. Only the functions that need no
// machine read the files from mek's git mirror of simee: the plan, repo-rules and lock-rules. `test`
// runs on the owner's Mac through mek's runner (tinkworks/mek#231, docs/runners.md there): a shadow of
// ci.yml's `lint-test`, compared with it while both run, that nothing waits for.
const { rust } = await plan({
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
  },
  // The workspace crates the change reaches, from Cargo.lock and the crates' Cargo.toml (one-unit):
  // compared with ci-scope.py's `tests=` while both run.
  reach: true,
});

await Promise.all([
  repoRules(),
  // ci.yml's lock-rules job, which mek owns: duplicates and sources warn, in all four lock files, and
  // desktop/Cargo.lock stays in step with the root one (`lock-rules stale`) when a lockfile changed.
  lockRules({
    second: ["desktop/Cargo.lock", "tear/Cargo.lock", "website/Cargo.lock"],
    stale: "desktop/Cargo.lock",
  }),
  // lint-test (crates)'s tests on the owner's Mac, as a user of their own with no network: the crates of
  // .config/macos-tests.txt but simee-whep-tests (its own step there), on the `ci` profile. Every test
  // of them, as main's runs; the PR filter (ci-scope.py mac-filter) is a script mek doesn't run.
  // Not here yet: lint-test's MediaMTX binary (scripts/mediamtx-fetch.sh, SIMEE_REQUIRE_MEDIAMTX), so
  // simee-rtc's MediaMTX tests skip on the Mac's job.
  test({
    when: rust,
    on: "mac",
    profile: "ci",
    packages: [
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
    ],
  }),
]);
