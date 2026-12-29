#!/usr/bin/env bash
# Whether the tests of crates/emu-x86soft with several vCPUs still find the mistakes they are known to find (#4838): each patch in
# tests/mistakes is one, and begins with a line `Found by: FILE TEST` for each test that has to fail. It is applied, those tests run, and
# it is taken back. Before the first one all of those tests run without a mistake: one that fails anyway would find everything.
# FILE is one of crates/emu-x86soft/tests; or `x86run`, `x86cache` or `x86soft` for a unit test of that crate; or `x86run/run` for one in
# its tests/run.rs. x86-64 Linux only.
#
#   scripts/x86-coherence-mistakes.sh [NAME ...]          all of them without a name
#   SHARD=1/3 scripts/x86-coherence-mistakes.sh           the second third
#   scripts/x86-coherence-mistakes.sh --check [NAME ...]  only which patches don't apply, on any host, with uncommitted changes too
#
# Exit 1: a test passed with its mistake in, or failed without one, or a patch doesn't compile or doesn't apply any more (the code
# moved: make the same mistake there anew).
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
mine=()
for i in "${!names[@]}"; do
  ((i % ${shard#*/} != ${shard%/*})) || mine+=("${names[i]}")
done
applied=
trap '[[ -z $applied ]] || git apply -R "$applied"' EXIT
export SIMEE_X86_FULL=1
# A guest that hangs says so sooner. On a slow host give it more seconds: one that is only slow would count as a mistake that was found.
export SIMEE_X86_PATIENCE=${SIMEE_X86_PATIENCE:-30}
# A mistake may leave something unused.
export RUSTFLAGS="${RUSTFLAGS:-} --cap-lints warn"

# The `FILE TEST` of each test that has to find the mistake $1.
tests_of() {
  sed -n -e '/^$/q' -e 's/^Found by: //p' "$dir/$1.patch"
}

# Runs the test $1, `FILE TEST`, with its output in the file $2. 0: it passed, 1: it failed or took too long, 2: it doesn't compile.
run_test() {
  local file test where
  read -r file test <<<"$1"
  case $file in
    x86*/*) where=(-p "simee-emu-${file%/*}" --test "${file#*/}") ;;
    x86*) where=(-p "simee-emu-$file" --lib) ;;
    *) where=(-p simee-emu-x86soft --test "$file") ;;
  esac
  cargo test --locked --release "${where[@]}" --no-run || return 2
  timeout 10m cargo test --locked --release "${where[@]}" -- --exact --nocapture --test-threads=1 "$test" >"$2" 2>&1 || return 1
}

for name in "${mine[@]}"; do
  [[ -n $(tests_of "$name") ]] || {
    echo "$dir/$name.patch has to begin with 'Found by: FILE TEST'" >&2
    exit 2
  }
done
logs=${RUNNER_TEMP:-/tmp}
began=$SECONDS
plain=()
while IFS= read -r line; do plain+=("$line"); done < <(for name in "${mine[@]}"; do tests_of "$name"; done | sort -u)
broken=0
for found in "${plain[@]}"; do
  # An artifact's files can't have a colon in their names (#5357).
  log=$logs/mistake-none-${found//[ \/:]/-}.log
  # Also when no test has that name.
  if ! run_test "$found" "$log" || ! grep -q '^test result: ok\. 1 passed' "$log"; then
    broken=1
    echo "$found doesn't pass without a mistake, so it can't find one:" | tee -a "${GITHUB_STEP_SUMMARY:-/dev/null}"
    [[ ! -f $log ]] || tail -n 40 "$log"
  fi
done
[[ $broken == 0 ]] || exit 1
echo "${#plain[@]} tests pass without a mistake, in $((SECONDS - began)) s" | tee -a "${GITHUB_STEP_SUMMARY:-/dev/null}"

table=$'\n| Mistake | Test | Found |\n| --- | --- | --- |'
failed=0
for name in "${mine[@]}"; do
  patch=$dir/$name.patch
  tests=()
  while IFS= read -r line; do tests+=("$line"); done < <(tests_of "$name")
  if ! git apply "$patch"; then
    failed=1
    table+=$'\n'"| $name | ${tests[*]} | **the patch doesn't apply** |"
    continue
  fi
  applied=$patch
  for found in "${tests[@]}"; do
    rc=0
    file=${found%% *}
    run_test "$found" "$logs/mistake-$name-${file//\//-}.log" || rc=$?
    case $rc in
      1) said=yes ;;
      0) said="**no**" ;;
      *) said="**it doesn't compile**" ;;
    esac
    [[ $rc == 1 ]] || failed=1
    table+=$'\n'"| $name | $found | $said |"
  done
  git apply -R "$patch"
  applied=
done
echo "$table" | tee -a "${GITHUB_STEP_SUMMARY:-/dev/null}"
exit "$failed"
