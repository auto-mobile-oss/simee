#!/usr/bin/env bash
# Tests for renderer-default.sh, renderer-default.py and renderers.sh --deep's pure parts, with no
# device, renderer or build:
#   - the command line: --fork is required and checked, --load is refused, a protected port is;
#   - the dry run on stub libraries: the fork's archive is unpacked and laid over Google's lib64, both
#     builds are named, a missing image is said, the arms alternate and each turn starts at the gate;
#   - a run on a stub renderers.sh: Ctrl-C and `kill <pid>` reach it at once, its cleanup finishes with
#     its output in run.log, and its exit status is this script's;
#   - deep_split: the loaded measures go to a file of their own;
#   - the verdict: PASS, WORSE, overlapping and scattered rounds, a crash and a check that fails only
#     on the fork, rounds without a number, one that fails on both, a picture that differs, a missing API, a skipped gate.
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
check "API 35 is left out without its image, and that is said" "$(has 'API 35 left out: no image' && has '--api 30.* 33.* 36' && ! has 'API 35: ' && echo ok)"
turns=$(sed -n 's/^API 30 round \([0-9]\) \([a-z]*\): quiet.sh gate$/\1\2/p' <<<"$out" | tr '\n' ' ')
check "arms alternate, each turn behind the gate ($turns)" "$([ "$turns" = "1google 1fork 2fork 2google " ] && echo ok)"
check "nothing is left behind or written" "$([ ! -e "$work/out" ] && echo ok)"
mkdir -p "$ANDROID_HOME/system-images/android-35/google_apis/arm64-v8a"
touch "$ANDROID_HOME/system-images/android-35/google_apis/arm64-v8a/system.img"
run --fork "$work/fork.tar.gz" --rounds 1 --dry-run
check "API 35 is in the run when its image is there" "$(has 'API 35 round 1 fork: quiet.sh gate' && ! has 'left out' && echo ok)"
run --fork "$work/fork.tar.gz" --api 35 --rounds 1 --dry-run
check "--api is taken as given" "$(has 'API 35 round 1 fork' && ! has 'API 36 round' && echo ok)"

# --- Signals, on a stub renderers.sh ---

# A copy of the scripts whose renderers.sh works in a directory of its own and, stopped, says more
# than a pipe holds before it removes it: a dead reader would end it there.
mkdir -p "$work/repo/scripts" "$work/bin"
cp -R "$here" "$work/repo/scripts/bench"
cat >"$work/repo/scripts/bench/renderers.sh" <<'STUB'
#!/usr/bin/env bash
[ "$STUB_MODE" = refuse ] && { echo refused; exit 4; }
trap 'trap - EXIT INT TERM; seq 1 20000; echo cleaned; rm -rf "$STUB_DIR"; exit 130' EXIT
trap 'exit 130' INT TERM
mkdir "$STUB_DIR"
echo ready
sleep 60
STUB
# This host stands for a Mac with everything the run needs.
for t in ffmpeg javac footprint timeout caffeinate; do ln -s /usr/bin/true "$work/bin/$t"; done
# shellcheck disable=SC2016 # $1 is the stub's
printf '#!/bin/sh\ncase $1 in -s) echo Darwin ;; -m) echo arm64 ;; esac\n' >"$work/bin/uname"
chmod +x "$work/bin/uname" "$work/repo/scripts/bench/renderers.sh"
mkdir -p "$ANDROID_HOME/system-images/android-33/google_apis/arm64-v8a"
touch "$ANDROID_HOME/system-images/android-33/google_apis/arm64-v8a/system.img"
python3 -I -B - "$work" <<'PY' >"$work/signals.out" 2>&1
import glob, os, signal, subprocess, sys, time
work = sys.argv[1]

def start(name, mode):
    env = {**os.environ, 'PATH': f'{work}/bin:{os.environ["PATH"]}', 'STUB_MODE': mode, 'STUB_DIR': f'{work}/{name}-dir', 'TMPDIR': f'{work}/{name}-tmp'}
    os.mkdir(env['TMPDIR'])
    # A session of its own is a terminal's foreground group; this test may itself run with SIGINT ignored.
    return subprocess.Popen([f'{work}/repo/scripts/bench/renderer-default.sh', '--fork', f'{work}/fork.tar.gz', '--out', f'{work}/{name}'],
                            env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
                            start_new_session=True, preexec_fn=lambda: signal.signal(signal.SIGINT, signal.SIG_DFL))

def say(name, ok, detail=''):
    print(('ok   ' if ok else 'FAIL ') + name + ('' if ok else f' ({detail})'))

def log(name):
    return ''.join(open(p).read() for p in glob.glob(f'{work}/{name}/renderer-default-*/run.log'))

for name, send, want in (('Ctrl-C', lambda p: os.killpg(p.pid, signal.SIGINT), 130), ('kill', lambda p: os.kill(p.pid, signal.SIGTERM), 143)):
    p = start(name, 'run')
    until = time.monotonic() + 30
    while 'ready' not in log(name) and time.monotonic() < until and p.poll() is None:
        time.sleep(0.05)
    t0 = time.monotonic()
    send(p)
    try:
        out, _ = p.communicate(timeout=30)
    except subprocess.TimeoutExpired:
        os.killpg(p.pid, signal.SIGKILL)
        out, _ = p.communicate()
    took = time.monotonic() - t0
    say(f'{name}: exits {want} without waiting out the run', p.returncode == want and took < 25, f'{p.returncode} after {took:.0f} s: {out[-300:]}')
    say(f'{name}: the cleanup finished and is in run.log', log(name).endswith('cleaned\n') and not os.path.exists(f'{work}/{name}-dir'), log(name)[-80:])
    say(f'{name}: no work directory is left', os.listdir(f'{work}/{name}-tmp') == [], os.listdir(f'{work}/{name}-tmp'))
p = start('refused', 'refuse')
out, _ = p.communicate(timeout=60)
say("a run that ends by itself gives its own status", p.returncode == 4 and log('refused') == 'refused\n', f'{p.returncode}: {out[-300:]}')
PY
cat "$work/signals.out"
check "every signal case ran and passed" "$([ "$(grep -c '^ok ' "$work/signals.out")" = 7 ] && ! grep -qv '^ok ' "$work/signals.out" && echo ok)"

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
            for k, (g, f) in measures.items() for a, vs in ((m.GOOGLE, g), (m.FORK, f)) for i, v in enumerate(vs) if v is not None]
    rounds = max(len(vs) for arms in measures.values() for vs in arms)
    return {'benchmark': f'renderers-api{api}' + ('-loaded' if loaded else ''), 'samples': rows,
            'record': {'rounds': rounds, 'not_publishable': list(why), 'load': {'burn_threads': 8} if loaded else None}}

def lines(measures=None, apis=m.APIS, why=(), base=None):
    base = base or {BOOT: ([5.0, 5.1, 5.2], [5.1, 5.2, 5.3])}
    rs = [result(a, {**base, **(measures or {})}, l, () if l else why) for a in apis for l in (False, True)]
    return m.verdict(rs)

def run(*args, **kw):
    return lines(*args, **kw)[0]

five = {BOOT: ([5.0, 5.1, 5.2, 5.1, 5.0], [5.1, 5.2, 5.3, 5.2, 5.1])}
def run5(measures, **kw):
    return run(measures, base=five, **kw)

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
# Five rounds, the script's default: three numbers are left when two readings fail.
LAUNCH, HOST, INIT = 'cold app launch of Settings, ms', 'Settings on GL, host frame: share of the dominant color', 'renderer init, Metal cache cold, s'
ok5, bad = [300, 301, 302, 303, 304], 'failed'
expect('5 rounds: all numbers pass', run5({LAUNCH: (ok5, ok5), HOST: ([0.4] * 5, [0.4] * 5)}), 'PASS')
expect('5 rounds: four failed host captures on the fork are open', run5({HOST: ([0.4] * 5, [0.4] + [bad] * 4)}), 'INCONCLUSIVE')
expect('5 rounds: one failed host capture on the fork is open', run5({HOST: ([0.4] * 5, [0.4] * 4 + [bad])}), 'INCONCLUSIVE')
expect('5 rounds: two failed cold launches on the fork fail', run5({LAUNCH: (ok5, [300, bad, 301, bad, 302])}), 'FAIL')
expect('5 rounds: as many failed launches on Google\'s do not count', run5({LAUNCH: ([bad, 300, 301, 302, 303], [300, bad, 301, 302, 303])}), 'PASS')
expect('5 rounds: a renderer init that failed on the fork fails', run5({INIT: ([1, 1, 1, 1, 1], [1, 1, bad, 1, 1])}), 'FAIL')
expect('5 rounds: a swipe reading missing on the fork is open', run5({'swipes: janky frames, %': ([1] * 5, [1, 1, None, 1, 1])}), 'INCONCLUSIVE')
expect('5 rounds: a reading missing on the fork is open for a measure with no rule', run5({'swipes: frames rendered': ([9] * 5, [9, 9, bad, 9, 9])}), 'INCONCLUSIVE')
expect('5 rounds: a check that fails once and did not run once fails', run5({CHECK: ([1] * 5, [1, 0, bad, 1, 1])}), 'FAIL')
expect('5 rounds: a check that did not run once is open', run5({CHECK: ([1] * 5, [1, 1, bad, 1, 1])}), 'INCONCLUSIVE')
expect('5 rounds: Google\'s first round has no earlier picture', run5({LOOK: ([None, 0.4, 0.4, 0.4, 0.4], [0.4] * 5)}), 'PASS')
expect('5 rounds: so one missing on the fork is open', run5({LOOK: ([None, 0.4, 0.4, 0.4, 0.4], [None] + [0.4] * 4)}), 'INCONCLUSIVE')
text = '\n'.join(lines({HOST: ([0.4] * 5, [0.4] + [bad] * 4)}, base=five)[1])
expect('the counts are printed', 'no number in 4 of 5 rounds on the fork, 0 on Google\'s' in text, True)
expect('PASS names the levels nobody ran', 'on API 30, 33, 36, ' in lines()[1][-1] and 'Not tested: API 31, 32, 34, 35 (where' in lines()[1][-1], True)
expect('PASS leaves out a level that ran', 'Not tested: API 31, 32, 34.' in lines(apis=('30', '33', '35', '36'))[1][-1], True)
half = [result(a, five, l) for a in ('30', '33', '35', '36') for l in (False, True) if (a, l) != ('35', True)]
expect('API 35 without its loaded pass is open', m.verdict(half)[0], 'INCONCLUSIVE')
expect('noise alone does not decide', run(why=['noisy: x']), 'PASS')
PY
cat "$work/verdict.out"
check "every verdict case ran and passed" "$([ "$(grep -c '^ok ' "$work/verdict.out")" = 31 ] && ! grep -qv '^ok ' "$work/verdict.out" && echo ok)"

echo
if [ "$fails" = 0 ]; then echo "all passed"; else echo "$fails failed"; fi
exit "$([ "$fails" = 0 ] && echo 0 || echo 1)"
