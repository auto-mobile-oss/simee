#!/bin/bash
# Runs a crate's unit test binary (the first argument) with a TMPDIR of its own. Bazel leaves TMPDIR
# alone, and a build machine shares /tmp between actions whose PID namespaces give their tests the
# same small process ids, so two tests naming a scratch directory `<tag>-<pid>-<n>` would share it.
# Not TEST_TMPDIR: under a build machine's work directory it is too long for the Unix socket paths
# some tests bind (107 bytes). docs/bazel.md.
set -euo pipefail
TMPDIR=$(mktemp -d /tmp/t.XXXXXXXX)
export TMPDIR
trap 'rm -rf "$TMPDIR"' EXIT
bin="$1"
shift
"$bin" "$@"
