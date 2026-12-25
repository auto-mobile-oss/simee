#!/usr/bin/env bash
# Whether crates/emu-x86soft/tests/coherence.rs still finds the mistakes it is known to find (#4838): each patch in tests/mistakes is one,
# with the test that has to fail on its first line. It is applied, that test runs, and it is taken back. x86-64 Linux only.
#
#   scripts/x86-coherence-mistakes.sh [NAME ...]          all of them without a name
#   SHARD=1/3 scripts/x86-coherence-mistakes.sh           the second third
#
# Exit 1: a test passed with its mistake in, or a patch doesn't apply any more (the code moved: make the same mistake there anew).
set -euo pipefail
cd "$(dirname "$0")/.."
dir=crates/emu-x86soft/tests/mistakes
git diff --quiet || {
  echo "commit your changes first: the patches are applied to the files here" >&2; exit 2
}
names=("$@")
if [[ $# == 0 ]]; then
  for patch in "$dir"/*.patch; do names+=("$(basename "$patch" .patch)"); done
fi
shard=${SHARD:-0/1}
applied=
trap '[[ -z $applied ]] || git apply -R "$applied"' EXIT
export SIMEE_X86_FULL=1
# A guest that hangs says so sooner.
export SIMEE_X86_PATIENCE=30
# A mistake may leave something unused.
export RUSTFLAGS="${RUSTFLAGS:-} --cap-lints warn"
table=$'| Mistake | Test | Found |\n| --- | --- | --- |'
failed=0
for i in "${!names[@]}"; do
  ((i % ${shard#*/} == ${shard%/*})) || continue
  name=${names[i]}
  patch=$dir/$name.patch
  test=$(sed -n '1s/^Found by: //p' "$patch")
  [[ -n $test ]] || {
    echo "$patch: its first line has to be 'Found by: TEST'" >&2; exit 2
  }
  if ! git apply "$patch"; then
    failed=1
    table+=$'\n'"| $name | $test | **the patch doesn't apply** |"
    continue
  fi
  applied=$patch
  if ! cargo test --locked --release -p simee-emu-x86soft --test coherence --no-run; then
    failed=1
    table+=$'\n'"| $name | $test | **it doesn't compile** |"
  elif timeout 10m cargo test --locked --release -p simee-emu-x86soft --test coherence -- --exact --nocapture --test-threads=1 "$test" >"${RUNNER_TEMP:-/tmp}/mistake-$name.log" 2>&1; then
    failed=1
    table+=$'\n'"| $name | $test | **no** |"
  else
    table+=$'\n'"| $name | $test | yes |"
  fi
  git apply -R "$patch"
  applied=
done
echo "$table" | tee -a "${GITHUB_STEP_SUMMARY:-/dev/null}"
exit "$failed"
