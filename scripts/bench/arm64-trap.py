#!/usr/bin/env python3
"""The parts of scripts/bench/arm64-trap.sh that are easier here.

  arm64-trap.py guest LOG --calls N --pages N [--native]
      reads scripts/soft-arm-bench.py's output for one guest and prints `metric<TAB>value` lines.
      With --native it also requires that emu counted at least the system calls and faults the guest
      made: a run that interpreted some of them instead is a failure, not a sample.
  arm64-trap.py runner RESULT.json
      adds the runner's processor and image to a result measured on a GitHub runner (paired.py reads it).
  arm64-trap.py test
"""
import json
import os
import re
import subprocess
import sys


def guest(text, calls, pages, native):
    """{metric: value} of one guest's output; ValueError says why it isn't a sample."""
    out = {}
    for name, key in (('syscall_us', 'system call'), ('fault_us_a_page', 'first touch')):
        m = re.search(rf'^RESULT {name} ([0-9.]+) us', text, re.M)
        if not m:
            raise ValueError(f'no {name} in the output')
        out[key] = float(m.group(1))
    m = re.search(r'native user code: \d+ entries, (\d+) system calls, (\d+) faults mapped, (\d+) the guest\'s,'
                  r'.*? (\d+) ended for failing', text)
    if not native:
        if m:
            raise ValueError('an interpreted run used stubs')
        return out
    if not m:
        raise ValueError('no native user code line: the guest ran interpreted')
    trapped, mapped, faults, ended = (int(v) for v in m.groups())
    if ended:
        raise ValueError(f'{ended} stubs ended for failing')
    if trapped < calls:
        raise ValueError(f'{trapped} system calls trapped, the guest made {calls}')
    if faults < pages:
        raise ValueError(f'{faults} guest faults trapped, the guest touched {pages} new pages')
    out['system calls trapped'] = trapped
    out['faults trapped'] = faults + mapped
    return out


def runner(path):
    lscpu = {}
    for line in subprocess.run(['lscpu'], capture_output=True, text=True, check=True).stdout.splitlines():
        key, _, value = line.partition(':')
        lscpu.setdefault(key.strip(), value.strip())
    with open(path) as f:
        result = json.load(f)
    env = os.environ
    result['runner'] = {
        'cpu_model': lscpu.get('Model name', ''),
        'runner_image': env.get('ImageVersion', ''),
        'github_run_url': (f"{env['GITHUB_SERVER_URL']}/{env['GITHUB_REPOSITORY']}/actions/runs/{env['GITHUB_RUN_ID']}"
                           if 'GITHUB_RUN_ID' in env else ''),
    }
    with open(path, 'w') as f:
        json.dump(result, f, indent=1)


def test():
    lines = ['RESULT syscall_us 30.300 us guest 0', 'RESULT fault_us_a_page 298.000 us guest 0',
             "emu: native user code: 9 entries, 100500 system calls, 1100 faults mapped, 16500 the guest's, 0 elsewhere, "
             "3 interrupts, 0 other stops; 2 stubs made, 1 alive, 0 ended for failing; 4 invalidations guest 0"]
    text = '\n'.join(lines)
    got = guest(text, 100000, 16384, True)
    assert got == {'system call': 30.3, 'first touch': 298.0, 'system calls trapped': 100500, 'faults trapped': 17600}, got
    assert guest('\n'.join(lines[:2]), 100000, 16384, False) == {'system call': 30.3, 'first touch': 298.0}
    for bad, args in ((text, (200000, 16384, True)), (text, (100000, 32768, True)), (text, (100000, 16384, False)),
                      ('\n'.join(lines[:2]), (1, 1, True)), (lines[0], (1, 1, False)),
                      (text.replace('0 ended', '1 ended'), (1, 1, True))):
        try:
            guest(bad, *args)
        except ValueError:
            continue
        raise AssertionError(f'accepted {args}: {bad}')
    print('ok')


def main(argv):
    if argv[:1] == ['test']:
        test()
    elif argv[:1] == ['runner'] and len(argv) == 2:
        runner(argv[1])
    elif argv[:1] == ['guest'] and len(argv) >= 6:
        with open(argv[1], errors='replace') as f:
            text = f.read()
        try:
            got = guest(text, int(argv[argv.index('--calls') + 1]), int(argv[argv.index('--pages') + 1]), '--native' in argv)
        except ValueError as e:
            print(f'arm64-trap: {e}', file=sys.stderr)
            return 1
        for metric, value in got.items():
            print(f'{metric}\t{value}')
    else:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    return 0


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
