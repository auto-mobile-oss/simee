#!/usr/bin/env bash
# needs: grep
# Whether a change starts `ci.yml`'s Windows test jobs (`windows` and `windows-openh264`), #4219.
# Pushes to main, the nightly run and manual runs always run them. A pull request (and a merge
# queue group) runs them only when it needs Windows to tell: the `ci:windows` label
# (WINDOWS_LABEL=true), or a change to a Windows-only file: `host_windows.rs`, `sim-winpipe`,
# `emu-whpx`, a `win.rs`, or any path with `windows` in it (the Windows workflows, scripts and modules); or Rust code that
# adds a line about files or paths (`paths` below). That is where Windows differs in ways a lint can't see:
# separators, absolute paths, renames onto open files, holes. Of the 17 changes since 2026-12-17 whose own test then
# failed on Windows, 16 added such a line; so did 36% of all changes (owner decision, 2026-12-28).
# One file starts them whatever changed in it: sim-rtc's `publisher.rs`, whose `crypto_provider` has a line `windows-cross-lint`
# can't build (its DTLS backend needs C), so only `windows`' clippy lints it for Windows.
# Other shared code is only linted for Windows, by the Linux `windows-cross-lint` job, and main tests it after the merge. A change of only docs, website, desktop and
# Markdown never matches a path (`desktop-windows` checks the desktop).
#
#   [EVENT_NAME=<event>] [WINDOWS_LABEL=true] scripts/ci/windows-scope.sh <changed-files> <rust-diff>
#
# <changed-files> is one path per line (git diff --name-only), <rust-diff> the change's diff of crates/ and apps/
# Rust files (scripts/ci/job-scope.sh writes both). Prints `windows=true` or `windows=false`. A missing or empty list
# prints true, and so does a missing diff: whatever can't be read runs the jobs. An empty diff is a change with no Rust.
set -euo pipefail

[[ $# -eq 2 ]] || {
  echo "usage: windows-scope.sh <changed-files> <rust-diff>" >&2
  exit 2
}
case "${EVENT_NAME:-}" in
  pull_request | merge_group) ;;
  *)
    echo "windows=true"
    exit 0
    ;;
esac
if [[ ! -s "$1" || ! -r "$2" || ${WINDOWS_LABEL:-} == true ]]; then
  echo "windows=true"
  exit 0
fi
# What is left once docs, website, desktop, player and Markdown are set aside.
rest=$(grep -vE '^(docs|website|desktop|player)/|\.md$' "$1" || true)
# File calls, then code that builds, compares or prints paths.
paths='std::fs::|(^|[^[:alnum:]_])fs::(write|rename|copy|read|create|remove|set_perm|open)|File::(open|create|options)|OpenOptions|\.canonicalize\('
paths+='|is_absolute\(|(^|[^[:alnum:]_])(PathBuf([^[:alnum:]_]|$)|Path::new\()|strip_prefix\(|temp_dir\(|\.display\(\)'
added=$(grep -E '^\+' "$2" | grep -vE '^\+\+\+ ' | cut -c2- || true)
if grep -qiE '^(crates/sim-winpipe|crates/emu-whpx)/|^crates/sim-rtc/src/publisher\.rs$|/win\.rs$|windows' <<<"$rest" || grep -qE "$paths" <<<"$added"; then
  echo "windows=true"
else
  echo "windows=false"
fi
