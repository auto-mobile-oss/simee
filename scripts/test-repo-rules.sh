#!/usr/bin/env bash
# scripts/repo-rules.sh on a copy of the tree: the rules pass as written, a planted `unsafe` outside
# the listed places fails, and a version that drifts from scripts/cloud-env-setup.sh fails (#4004).
set -euo pipefail
here=$(cd "$(dirname "$0")/.." && pwd)
case "$(uname -s)" in Linux | Darwin) ;; *)
  echo "test-repo-rules: skipped: no repo-rules build for $(uname -s)"
  exit 0
  ;;
esac
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
# The files the rules read, as they are now (tracked and new), in a repository of its own: repo-rules reads git's file list.
# Fixtures and test data come too (about 7,000 files, 5 MB): the fixture-provenance rule reads which directories exist.
(cd "$here" && git ls-files -z --cached --others --exclude-standard -- "*.rs" "*Cargo.toml" ".github/workflows/*.yml" ".github/actions/lint-tools/action.yml" scripts/cloud-env-setup.sh rust-toolchain.toml repo-rules.toml verify/aeneas-release verify/lakefile.lean AGENTS.md "*MAP.md" "*/testdata/*" "*/fixtures/*" docs/automobile-tool-matrix.md clients/methods.json player/js/package.json player/js/package-lock.json player/js/src/modules.ts "scripts/*" "*.m" "*.c" "*.h" "*/snapshots/*" | tar --null -T - -cf -) | tar -xf - -C "$root"
git -C "$root" init -q
git -C "$root" add -A
check() { REPO_RULES_ROOT="$root" "$here/scripts/repo-rules.sh" 2>&1; }

check >/dev/null || {
  echo "test-repo-rules: the tree's own rules failed" >&2
  check >&2
  exit 1
}

expect_fail() { # <what> <message fragment>
  local out
  if out=$(check); then
    echo "test-repo-rules: expected a failure: $1" >&2
    exit 1
  fi
  grep -qF -- "$2" <<<"$out" || {
    echo "test-repo-rules: wrong message for $1: $out" >&2
    exit 1
  }
}

printf 'fn f() { unsafe { } }\n' >>"$root/crates/sim-core/src/lib.rs"
expect_fail "unsafe outside the list" "[unsafe]"
(cd "$here" && cp crates/sim-core/src/lib.rs "$root/crates/sim-core/src/lib.rs")

sed -i.bak 's/^NEXTEST_V=.*/NEXTEST_V=0.0.1/' "$root/scripts/cloud-env-setup.sh"
expect_fail "a nextest version that drifted" "[cargo-nextest]"
(cd "$here" && cp scripts/cloud-env-setup.sh "$root/scripts/cloud-env-setup.sh")

sed -i.bak 's/cargo-llvm-cov@[0-9.]*/cargo-llvm-cov/' "$root/.github/workflows/ci.yml"
expect_fail "a tool CI installs without a version" "cargo-llvm-cov"
echo "test-repo-rules: ok"
