#!/usr/bin/env bash
# Whether the tests of crates/emu-x86soft with several vCPUs still find the mistakes they are known to find (#4838): each patch in
# tests/mistakes is one, and begins with a line `Found by: FILE TEST` for each test that has to fail. It is applied, those tests run, and
# it is taken back. FILE is one of crates/emu-x86soft/tests, `x86cache` for a unit test of crates/emu-x86cache (`x86soft` and `x86run`
# likewise), or `x86run/run` for one of its tests/run.rs. x86-64 Linux only.
#
#   scripts/x86-coherence-mistakes.sh [NAME ...]          all of them without a name
#   SHARD=1/3 scripts/x86-coherence-mistakes.sh           the second third
#   scripts/x86-coherence-mistakes.sh --check [NAME ...]  only which patches don't apply, on any host, with uncommitted changes too
#
# Exit 1: a test passed with its mistake in, or a patch doesn't apply any more (the code moved: make the same mistake there anew).
set -euo pipefail
cd "$(dirname "$0")/.."
dir=crates/emu-x86soft/tests/mistakes
check=
if [[ ${1:-} == --check ]]; then
  check=1
  shift
fi
[[ -n $check ]] || git diff --quiet || {
  echo "commit your changes first: the patches are applied to the files here" >&2
  exit 2
}
names=("$@")
if [[ $# == 0 ]]; then
  for patch in "$dir"/*.patch; do names+=("$(basename "$patch" .patch)"); done
fi
if [[ -n $check ]]; then
  moved=0
  for name in "${names[@]}"; do
    said=$(git apply --check "$dir/$name.patch" 2>&1) || {
      moved=$((moved + 1))
      echo "$name: $(head -n 1 <<<"$said")"
    }
  done
  echo "$moved of ${#names[@]} patches don't apply"
  [[ $moved == 0 ]] || {
    echo "The code under them has moved: make the same mistakes there anew in $dir (docs/development.md)."
    exit 1
  }
  exit 0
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
  tests=()
  while IFS= read -r line; do tests+=("$line"); done < <(sed -n -e '/^$/q' -e 's/^Found by: //p' "$patch")
  [[ ${#tests[@]} -gt 0 ]] || {
    echo "$patch has to begin with 'Found by: FILE TEST'" >&2
    exit 2
  }
  if ! git apply "$patch"; then
    failed=1
    table+=$'\n'"| $name | ${tests[*]} | **the patch doesn't apply** |"
    continue
  fi
  applied=$patch
  for found in "${tests[@]}"; do
    read -r file test <<<"$found"
    case $file in
      x86*/*) where=(-p "simee-emu-${file%/*}" --test "${file#*/}") ;;
      x86*) where=(-p "simee-emu-$file" --lib) ;;
      *) where=(-p simee-emu-x86soft --test "$file") ;;
    esac
    if ! cargo test --locked --release "${where[@]}" --no-run; then
      failed=1
      table+=$'\n'"| $name | $found | **it doesn't compile** |"
    elif timeout 10m cargo test --locked --release "${where[@]}" -- --exact --nocapture --test-threads=1 "$test" >"${RUNNER_TEMP:-/tmp}/mistake-$name-${file//\//-}.log" 2>&1; then
      failed=1
      table+=$'\n'"| $name | $found | **no** |"
    else
      table+=$'\n'"| $name | $found | yes |"
    fi
  done
  git apply -R "$patch"
  applied=
done
echo "$table" | tee -a "${GITHUB_STEP_SUMMARY:-/dev/null}"
exit "$failed"
