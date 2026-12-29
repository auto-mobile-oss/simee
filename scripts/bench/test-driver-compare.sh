#!/usr/bin/env bash
# Tests scripts/bench/driver-compare.py (the arms' names, the comparison) and driver-compare.sh's refusals on made-up
# results; needs no device.
#
#   scripts/bench/test-driver-compare.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-driver-compare.XXXXXX")
trap 'rm -rf "$work"' EXIT
python3 -I - "$here" "$work" <<'PY'
import importlib.util, json, os, random, subprocess, sys

here, work = sys.argv[1:]
py = os.path.join(here, 'driver-compare.py')
spec = importlib.util.spec_from_file_location('driver_compare', py)
dc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(dc)

# Arms: each kind, the same one twice, and what is refused.
assert dc.arms(['pinned+lavapipe', 'pinned+lavapipe']) == [('A:pinned+lavapipe', 'pinned', 'lavapipe', '-', '-'), ('B:pinned+lavapipe', 'pinned', 'lavapipe', '-', '-')]
assert dc.arm(2, 'simee-2026.12.29+lavapipe-26.2.8-12') == ('C:simee-2026.12.29+lavapipe-26.2.8-12', 'simee-2026.12.29', 'lavapipe', 'lavapipe-26.2.8-12', '-')
assert dc.arm(0, 'google+swiftshader')[1:] == ('google', 'swiftshader', '-', '-')
assert dc.arm(1, 'pinned+lavapipe+dmabuf') == ('B:pinned+lavapipe+dmabuf', 'pinned', 'lavapipe', '-', 'dmabuf')
assert dc.arm(0, 'pinned+lavapipe-26.2.8-12+software')[1:] == ('pinned', 'lavapipe', 'lavapipe-26.2.8-12', 'software')


def refused(f, given):
    try:
        f(given)
    except ValueError:
        return
    raise AssertionError(f'{given} was accepted')


for bad in ('pinned', 'pinned+', 'pinned+radv', 'simee-2026+lavapipe', 'google+lavapipe-26.2.8-12', 'pinned+lavapipe-1;ls', '../x+lavapipe',
            'pinned+lavapipe+', 'pinned+lavapipe+kvm', 'pinned+lavapipe+x11+dmabuf', 'pinned++x11'):
    refused(lambda s: dc.arm(0, s), bad)
refused(dc.arms, ['pinned+lavapipe'])
refused(dc.arms, ['pinned+lavapipe'] * 7)

A, B = 'A:pinned+swiftshader', 'B:pinned+lavapipe'


def result(name, cpu, values, crashes=(), noboot=()):
    """values: per round (A's, B's); crashes and noboot: (round, arm)."""
    samples = []
    for n, pair in enumerate(values, 1):
        for a, v in zip((A, B), pair):
            down = (n, a) in noboot
            samples.append({'round': n, 'arm': a, 'metric': 'cold boot, s', 'value': 'failed' if down else 20 + n})
            samples.append({'round': n, 'arm': a, 'metric': 'problems', 'value': int(down)})
            if not down:
                samples.append({'round': n, 'arm': a, 'metric': 'emu CPU per frame, ms', 'value': v})
                samples.append({'round': n, 'arm': a, 'metric': 'guest crashes logged', 'value': int((n, a) in crashes)})
    path = os.path.join(work, name)
    with open(path, 'w') as f:
        json.dump({'host_start': {'cpu': cpu}, 'samples': samples}, f)
    return path


def report(*paths):
    out = subprocess.run([sys.executable, '-I', py, 'report', *paths], capture_output=True, text=True)
    assert out.returncode == 0, out.stderr
    return out.stdout


def row(text, heading, measure='emu CPU per frame, ms'):
    part = text.split(f'### {heading}')[1].split('###')[0]
    return next(line for line in part.splitlines() if line.startswith(f'| {measure} '))


# One runner, B at half of A in every round: the direction, the interval over rounds alone, and the count.
one = report(result('one.json', 'AMD', [(10, 5), (12, 6), (14, 7)]))
assert '| 12 | 6 | -50% (-50 to -50) | 3 |' in row(one, 'AMD (1 runner)'), one
assert 'One runner:' in one and 'All runners' not in one, one
assert '1 of 2 comparisons have' in one, one  # the boots are equal

# Two CPU models are kept apart, and pooled as well.
two = report(result('a.json', 'AMD', [(10, 5), (12, 6), (14, 7)]), result('b.json', 'Intel', [(10, 20), (12, 24), (14, 28)]))
assert '-50%' in row(two, 'AMD (1 runner)') and '+100%' in row(two, 'Intel (1 runner)'), two
assert 'no clear change' in row(two, 'All runners (2 runners)') and row(two, 'All runners (2 runners)').endswith('| 6 |'), two

# A round with a crash is marked and also left out; a boot that failed drops its pair and is counted.
bad = report(result('bad.json', 'AMD', [(10, 5), (10, 5), (10, 5), (10, 500), (10, 5)], crashes={(4, B)}, noboot={(5, A)}))
assert row(bad, 'AMD (1 runner)').count('-50% (-50 to -50)') == 1 and row(bad, 'AMD (1 runner)').endswith('| 4 |'), bad
assert 'rounds without a crash' in bad and f'Marked: round 4 of {B} in `bad.json`.' in bad, bad
assert f'| {A} | 5 | 1 | 0 | 0 | 1 |' in bad and f'| {B} | 5 | 0 | 1 | 1 | 0 |' in bad, bad
assert 'too few pairs (2)' in report(result('few.json', 'AMD', [(1, 2), (1, 2)]))

# Equal arms with noise: about one in twenty intervals leaves out zero, not many more.
random.seed(4034)
clear = 0
for _ in range(400):
    pairs = [(r, n, *(100 * random.gauss(1, 0.05) for _ in 'AB')) for r in range(6) for n in range(4)]
    clear += dc.cell(pairs)[1]
assert clear <= 32, clear
print('driver-compare.py: all passed')
PY
status=$?
refuses() { # words of the reason, then the arguments
  local why=$1 out
  shift
  if out=$("$here/driver-compare.sh" "$@" 2>&1) || ! grep -q -- "$why" <<<"$out"; then
    echo "FAIL driver-compare.sh $*: expected a refusal with '$why', got: $out"
    status=1
  fi
}
refuses '2 to 6 arms'
refuses '2 to 6 arms' --arms pinned+lavapipe
refuses 'expected the driver' --arms 'pinned+lavapipe pinned+radv'
refuses 'expected the mode' --arms 'pinned+lavapipe pinned+lavapipe+radv'
refuses 'needs a value' --arms
refuses 'take numbers' --api abc --arms 'pinned+lavapipe pinned+lavapipe'
refuses 'image tag' --tag ../x --arms 'pinned+lavapipe pinned+lavapipe'
grep -q 'RENDERER+DRIVER' < <("$here/driver-compare.sh" --help) || {
  echo "FAIL --help"
  status=1
}
exit "$status"
