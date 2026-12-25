#!/usr/bin/env bash
# Tests for renderer-default.sh, renderer-default.py and renderers.sh --deep's pure parts, with no
# device, renderer or build:
#   - the command line: --fork is required and checked, --load is refused, a protected port is;
#   - the dry run on stub libraries: the fork's archive is unpacked and laid over Google's lib64, both
#     builds are named, a missing image is said, the arms alternate and each turn starts at the gate;
#   - deep_split: the loaded measures go to a file of their own;
#   - the verdict: PASS, WORSE, overlapping and scattered rounds, a crash and a check that fails only
#     on the fork, one that fails on both, a picture that differs, a missing API, a skipped gate.
#
#   scripts/bench/test-renderer-default.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-renderer-default.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}

# --- The command line and the dry run ---

lib=libgfxstream_backend.dylib
export ANDROID_HOME="$work/sdk"
mkdir -p "$ANDROID_HOME/emulator/lib64/vulkan" "$ANDROID_HOME/simee/renderer/current/lib64/vulkan" "$work/rel/pkg/lib64" "$work/empty"
echo old >"$ANDROID_HOME/emulator/lib64/$lib"
echo Pkg.Revision=37.2.13 >"$ANDROID_HOME/emulator/source.properties"
echo google >"$ANDROID_HOME/simee/renderer/current/lib64/$lib"
echo Pkg.Revision=37.10.1 >"$ANDROID_HOME/simee/renderer/current/renderer.properties"
touch "$ANDROID_HOME/emulator/lib64/vulkan/MoltenVK_icd.json" "$ANDROID_HOME/simee/renderer/current/lib64/vulkan/MoltenVK_icd.json"
for v in 30 36; do
  mkdir -p "$ANDROID_HOME/system-images/android-$v/google_apis/arm64-v8a"
  touch "$ANDROID_HOME/system-images/android-$v/google_apis/arm64-v8a/system.img"
done
echo fork >"$work/rel/pkg/lib64/$lib"
echo '{"version": "simee-2099.01.01", "commit": "0123456789abcdef", "upstream_base": "fedcba9876543210"}' >"$work/rel/pkg/BUILD-INFO.json"
tar -czf "$work/fork.tar.gz" -C "$work/rel" pkg
run() { # args; sets out and rc
  out=$("$here/renderer-default.sh" --out "$work/out" "$@" 2>&1)
  rc=$?
}
has() { grep -q -- "$1" <<<"$out"; }
run --dry-run
check "no --fork is refused (status 2)" "$([ "$rc" = 2 ] && has 'PATH is required' && echo ok)"
run --fork "$work/empty" --dry-run
check "a directory with no renderer is refused" "$([ "$rc" = 2 ] && has 'neither an archive' && echo ok)"
run --fork "$work/fork.tar.gz" --load 4 --dry-run
check "--load is refused: --burn sets the loaded pass" "$([ "$rc" = 2 ] && has '--burn' && echo ok)"
run --fork "$work/fork.tar.gz" --port 5554 --dry-run
check "a protected port is refused" "$([ "$rc" = 2 ] && has 'protected device' && echo ok)"
run --fork "$ANDROID_HOME/simee/renderer/current" --dry-run
check "the same library in both arms is refused" "$([ "$rc" = 2 ] && has 'same library' && echo ok)"
run --fork "$work/fork.tar.gz" --rounds 2 --dry-run
check "the dry run passes" "$([ "$rc" = 0 ] && echo ok)"
check "both builds are named" "$(has 'Google prebuilt: r37.10.1' && has 'simee fork: simee-2099.01.01 commit 0123456789ab upstream fedcba987654' && echo ok)"
check "a fork build emu has no window-ops row for is said" "$(has 'NOTE: simee-2099.01.01 .*FORK_BUILDS' && echo ok)"
check "Google's is the newer copy, as emu picks" "$(has "--lib64 [^ ]*/simee/renderer/current/lib64" && echo ok)"
check "a missing image is said, with its command" "$(has 'API 33: emu -provision 33 -tag google_apis' && ! has 'API 36: emu -provision' && echo ok)"
turns=$(sed -n 's/^API 30 round \([0-9]\) \([a-z]*\): quiet.sh gate$/\1\2/p' <<<"$out" | tr '\n' ' ')
check "arms alternate, each turn behind the gate ($turns)" "$([ "$turns" = "1google 1fork 2fork 2google " ] && echo ok)"
check "nothing is left behind or written" "$([ ! -e "$work/out" ] && echo ok)"

# --- deep_split ---

# shellcheck disable=SC1091 # the script under test
(
  RENDERERS_SOURCE_ONLY=1 . "$here/renderers.sh"
  printf '1\tA\tboot, s\t3\t1\n1\tA\tunder load: launch, ms\t9\t1\n' >"$work/s.tsv"
  deep_split "$work/s.tsv" "$work/split"
)
check "deep_split separates the loaded measures" "$([ "$(cut -f4 "$work/split-quiet.tsv")" = 3 ] && [ "$(cut -f4 "$work/split-loaded.tsv")" = 9 ] && echo ok)"

# --- The verdict ---

python3 -I -B - "$here/renderer-default.py" <<'PY' >"$work/verdict.out" 2>&1
import importlib.util, sys
spec = importlib.util.spec_from_file_location('verdict', sys.argv[1])
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)
BOOT, CHECK = 'warm boot: launch until sys.boot_completed, s', 'video (1 = yes)'
LOOK, FLAT = "home screen: pixels differing from the reference arm's, %", 'home screen: share of the dominant color'

def result(api, measures, loaded=False, why=()):
    rows = [{'round': i + 1, 'arm': a, 'metric': k, 'value': v}
            for k, (g, f) in measures.items() for a, vs in ((m.GOOGLE, g), (m.FORK, f)) for i, v in enumerate(vs)]
    return {'benchmark': f'renderers-api{api}' + ('-loaded' if loaded else ''), 'samples': rows,
            'record': {'rounds': 3, 'not_publishable': list(why), 'load': {'burn_threads': 8} if loaded else None}}

def run(measures=None, apis=m.APIS, why=()):
    base = {BOOT: ([5.0, 5.1, 5.2], [5.1, 5.2, 5.3])}
    rs = [result(a, {**base, **(measures or {})}, l, () if l else why) for a in apis for l in (False, True)]
    return m.verdict(rs)[0]

def expect(name, got, want):
    print(('ok   ' if got == want else 'FAIL ') + f'verdict: {name}' + ('' if got == want else f' ({got})'))

expect('within the allowance on every API passes', run(), 'PASS')
expect('worse with no overlap fails', run({BOOT: ([5.0, 5.1, 5.2], [6.0, 6.1, 6.2])}), 'FAIL')
expect('worse but overlapping is open', run({BOOT: ([5.0, 5.1, 9.0], [6.0, 6.1, 6.2])}), 'INCONCLUSIVE')
expect('scattered rounds with a slower median are open', run({BOOT: ([4.0, 5.0, 7.0], [4.0, 5.1, 7.0])}), 'INCONCLUSIVE')
expect('scattered rounds with a faster median pass', run({BOOT: ([4.0, 5.0, 7.0], [4.0, 4.9, 7.0])}), 'PASS')
expect('a crash on the fork only fails', run({BOOT: ([5.0, 5.1, 5.2], [5.0, 'crashed', 5.2])}), 'FAIL')
expect('a reading that was not made is not a crash', run({BOOT: ([5.0, 5.1, 5.2], [5.0, 'failed', 5.2])}), 'INCONCLUSIVE')
expect('a check that fails on the fork only fails', run({CHECK: ([1, 1, 1], [1, 0, 1])}), 'FAIL')
expect('a check that fails on both does not count', run({CHECK: ([0, 0, 0], [0, 0, 0])}), 'PASS')
expect('a check that never ran is open', run({CHECK: ([1, 1, 1], ['failed'] * 3)}), 'INCONCLUSIVE')
expect('a picture that differs more than Google does from itself is open', run({LOOK: ([0.4, 0.5], [0.4, 9.0, 0.5])}), 'INCONCLUSIVE')
expect('a blank screen fails', run({FLAT: ([0.4, 0.4, 0.4], [0.4, 1.0, 0.4])}), 'FAIL')
expect('a missing API is open', run(apis=('30', '36')), 'INCONCLUSIVE')
expect('a skipped quiet gate is open', run(why=['the quiet gate did not run (disabled)']), 'INCONCLUSIVE')
expect('noise alone does not decide', run(why=['noisy: x']), 'PASS')
PY
cat "$work/verdict.out"
check "every verdict case ran and passed" "$([ "$(grep -c '^ok ' "$work/verdict.out")" = 15 ] && ! grep -qv '^ok ' "$work/verdict.out" && echo ok)"

echo
if [ "$fails" = 0 ]; then echo "all passed"; else echo "$fails failed"; fi
exit "$([ "$fails" = 0 ] && echo 0 || echo 1)"
