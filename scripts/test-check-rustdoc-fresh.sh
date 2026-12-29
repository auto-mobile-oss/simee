#!/usr/bin/env bash
# scripts/check-rustdoc-fresh.py on small workflows written here: a job with ci-setup that removes the
# doc directory before its first `cargo doc` and after its last passes; one that doesn't is named; a
# job with no ci-setup, or with no `cargo doc`, is left alone; the repository's own ci.yml passes.
set -euo pipefail
command -v python3 >/dev/null 2>&1 || {
  echo "test-check-rustdoc-fresh: skipped: python3 not installed"
  exit 0
}
here="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

check() { python3 -I "$here/check-rustdoc-fresh.py" "$@" 2>&1; }

cat >"$tmp/good.yml" <<'Y'
jobs:
  lint:
    steps:
      - uses: tinkworks/ci-setup@abc # v1
      # cargo doc is slow with a restored directory
      - run: rm -rf target/doc
      - run: cargo doc --locked
      - run: cargo doc --locked --message-format=json
      - run: rm -rf target/doc target/aarch64-apple-darwin/doc
  mac:
    steps:
      - run: cargo doc --locked
Y
check "$tmp/good.yml" >/dev/null || {
  echo "test-check-rustdoc-fresh: a job that removes the doc directory failed" >&2
  exit 1
}

cat >"$tmp/nobefore.yml" <<'Y'
jobs:
  lint:
    steps:
      - uses: tinkworks/ci-setup@abc # v1
      - run: cargo doc --locked
      - run: rm -rf target/doc
Y
if out=$(check "$tmp/nobefore.yml"); then
  echo "test-check-rustdoc-fresh: expected a failure for a job with no removal before cargo doc" >&2
  exit 1
fi
grep -q "lint: \`cargo doc\` (line 3 of the job) runs with no \`rm -rf target/doc\` step before it" <<<"$out" || {
  echo "test-check-rustdoc-fresh: wrong message: $out" >&2
  exit 1
}

cat >"$tmp/noafter.yml" <<'Y'
jobs:
  lint:
    steps:
      - uses: tinkworks/ci-setup@abc # v1
      - run: rm -rf target/doc
      - run: cargo doc --locked
Y
if out=$(check "$tmp/noafter.yml"); then
  echo "test-check-rustdoc-fresh: expected a failure for a job that saves the doc directory" >&2
  exit 1
fi
grep -q "no \`rm -rf target/doc\` step after the last \`cargo doc\`" <<<"$out" || {
  echo "test-check-rustdoc-fresh: wrong message: $out" >&2
  exit 1
}

# The workflow as committed.
(cd "$here/.." && check .github/workflows/ci.yml >/dev/null) || {
  echo "test-check-rustdoc-fresh: ci.yml fails the check" >&2
  exit 1
}
echo "test-check-rustdoc-fresh: ok"
