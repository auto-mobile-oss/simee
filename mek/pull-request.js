// What mek (tinkworks/mek) checks on a pull request to simee, beside ci.yml (tinkworks/mek#158).
// Shadow only: mek posts these checks and nothing requires them. `ci-ok` stays the required check
// until simee hands mek one ci.yml job at a time (tinkworks/mek#161).
//
// mek runs this on the files as they would be after the merge. Only the functions that need no
// machine are here: the plan, repo-rules and lock-rules. They read the repository through GitHub's
// API: nothing builds and no script runs.
await plan({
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
  // As ci.yml's `lock-rules` job: duplicates and sources warn, in all four lock files.
  lockRules({ second: ["desktop/Cargo.lock", "tear/Cargo.lock", "website/Cargo.lock"] }),
]);
