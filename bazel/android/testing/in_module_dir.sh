#!/usr/bin/env bash
# Runs a module's test binary ($1, a runfiles path) from the module's directory ($2), where
# Gradle runs a module's tests: they read files beside it by relative path and through user.dir.
# JAVA_RUNFILES points the binary's launcher at this test's runfiles, so its classpath is absolute.
# The launcher makes TEST_TMPDIR java.io.tmpdir; Bazel's is too deep for a Unix socket's 104-byte
# path, which tests make in a temporary directory, so it is a short one under /tmp instead.
#
# With --android RUNNER (an android_local_test), the launcher takes its deploy jar by its own path
# (--singlejar) and runs the class RUNNER in place of Bazel's JUnit 4 runner (--main_advice), and
# Robolectric's test_config.properties, whose paths are relative to the runfiles root, is rewritten
# with absolute ones ahead of the jar on the classpath.
set -euo pipefail
: "${TEST_SRCDIR:?run by bazel test}"
bin="$TEST_SRCDIR/$1"
dir="$TEST_SRCDIR/$2"
shift 2
export JAVA_RUNFILES="$TEST_SRCDIR"
TEST_TMPDIR=$(mktemp -d /tmp/simee-test.XXXXXX)
export TEST_TMPDIR
trap 'rm -rf "$TEST_TMPDIR"' EXIT
launcher=()
if [[ ${1:-} == --android ]]; then
  runner=$2
  shift 2
  cp_dir="$TEST_TMPDIR/classpath"
  mkdir -p "$cp_dir/com/android/tools"
  root="$TEST_SRCDIR/_main"
  unzip -p "${bin}_deploy.jar" com/android/tools/test_config.properties |
    while IFS='=' read -r key value; do
      if [[ -n $value && -e "$root/$value" ]]; then value="$root/$value"; fi
      printf '%s=%s\n' "$key" "$value"
    done >"$cp_dir/com/android/tools/test_config.properties"
  launcher=(--singlejar "--main_advice=$runner" "--main_advice_classpath=$cp_dir")
fi
cd "$dir"
"$bin" ${launcher[@]+"${launcher[@]}"} "$@"
