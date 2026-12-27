#!/usr/bin/env bash
# Builds and runs loader.c's tests on an Apple silicon Mac: the cases and the register contract, then COUNT mutated
# files from SEED under AddressSanitizer and UndefinedBehaviorSanitizer. Run it through the machine's build queue.
#
#   loader_test.sh [LIBRARY...]            arm64 Android libraries to mutate, besides the hand-made one
#   PERF=1 loader_test.sh [LIBRARY...]     local timings too
#   LOADER=/abs/loader.c loader_test.sh    another version of the loader
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
flags=(-w -DLOADER="\"${LOADER:-$here/loader.c}\"" "$here/loader_test.c")
cc -g -O1 -o "$work/test" "${flags[@]}"
# Unaligned tables are legal on arm64, and the loader calls through pointers whose types it makes up.
cc -g -O1 -fsanitize=address,undefined -fno-sanitize=function -fno-sanitize-recover=undefined -o "$work/checked" "${flags[@]}"
failed=0
"$work/test" cases || failed=1
"$work/test" abi || failed=1
"$work/checked" fuzz "${SEED:-1}" "${COUNT:-60000}" "$@" || failed=1
"$work/test" fuzz "$((${SEED:-1} + 1))" "${COUNT:-60000}" "$@" || failed=1
[[ -z ${PERF:-} ]] || "$work/test" perf "$@"
exit "$failed"
