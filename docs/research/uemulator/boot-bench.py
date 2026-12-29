#!/usr/bin/env python3
"""Boot one x86_64 system image under the patched QEMU simee used until v0.6.0 (TCG) and under uemulator, in turn.

    docs/research/uemulator/boot-bench.py <sysdir> <workdir> --qemu BIN --uemulator BIN [--boots N]

What scripts/tcg-bench.py measures (issue #4828): no KVM, no GPU, a root shell on ttyS0, the image's
disks at the PCI addresses its fstab names (00:03.0 to 00:07.0), 4 vCPUs, 2 GB. Both guests get the
same kernel, initrd and command line, and each arm has user data of its own. An arm's first boot
formats that and isn't counted; its kernel log is loud, to say where a boot stops. The counted boots
alternate. A boot that fails says what the console said last, and an arm whose first boot fails is
dropped.
"""
import argparse, importlib.util, json, os, re, statistics, subprocess, sys, threading, time

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', '..', '..')
spec = importlib.util.spec_from_file_location('tcg_bench', os.path.join(ROOT, 'scripts', 'tcg-bench.py'))
tcg = importlib.util.module_from_spec(spec)
spec.loader.exec_module(tcg)


class Guest:
    """An emulator with the guest's ttyS0 on its stdin and stdout."""

    def __init__(self, args, log):
        self.p = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=open(log + '.err', 'wb'), bufsize=0)
        self.buf, self.all, self.lock, self.log = b'', b'', threading.Condition(), open(log, 'wb')
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        while d := os.read(self.p.stdout.fileno(), 65536):
            self.log.write(d)
            self.log.flush()
            with self.lock:
                self.buf += d
                self.all = (self.all + d)[-65536:]
                self.lock.notify()

    def expect(self, pattern, timeout):
        end = time.monotonic() + timeout
        with self.lock:
            while True:
                if m := re.search(pattern, self.buf):
                    self.buf = self.buf[m.end():]
                    return m
                left = end - time.monotonic()
                if left <= 0 or self.p.poll() is not None:
                    return None
                self.lock.wait(min(left, 0.5))

    def send(self, line):
        try:
            self.p.stdin.write(line.encode() + b'\n')
        except (BrokenPipeError, ValueError):
            pass

    def last(self):
        text = re.sub(rb'\x1b\[[0-9;?]*[a-zA-Z]|\r', b'', self.all).decode(errors='replace')
        return text.strip().splitlines()[-25:]


def steady_tsc():
    flags = next((l for l in open('/proc/cpuinfo') if l.startswith('flags')), '').split()
    return 'constant_tsc' in flags and 'nonstop_tsc' in flags


def command(a, arm, work, loud):
    """The arm's command line, on the clock v0.6.0 gave a guest in QEMU (crates/emu-vmm/src/soft.rs there)."""
    sysfile, mine = (lambda n: os.path.join(a.sysdir, n)), (lambda n: os.path.join(work, n))
    args = tcg.qemu_args(argparse.Namespace(append='', threads='multi', tb_size=None, qemu=a.qemu, cpu=None, cores=a.cores, memory=a.memory),
                         a.sysdir, work, 'x86_64', 'unused', arm)
    cmdline = args[args.index('-append') + 1]
    if steady_tsc():
        cmdline = ' '.join([w for w in cmdline.split() if w != 'clocksource=pit'] + ['tsc=reliable', 'clocksource=tsc'])
    if loud:
        cmdline = cmdline.replace('loglevel=1', 'loglevel=7')
    if arm == 'qemu':
        args[args.index('-append') + 1] = cmdline
        args[args.index('-chardev') + 1] = 'stdio,id=sh,signal=off'
        if steady_tsc():
            args[args.index('-cpu') + 1] += ',+invtsc'
        return args
    # Two virtio consoles nobody reads take 00:01.0 and 00:02.0, so the disks land on 03 to 07.
    disks = [sysfile('system.img') + ',ro', mine('cache.img'), mine('userdata.img'), mine('encryptionkey.img'), sysfile('vendor.img') + ',ro']
    return [a.uemulator, 'advanced', 'boot', '--firmware', 'none', '--kernel', sysfile('kernel-ranchu'), '--initramfs', mine('initrd'),
            '--memory', str(a.memory), '--cpus', str(a.cores), '--smt=false', '--no-reboot',
            '--console', 'serial', '--console', 'virtio', '--console', 'virtio', '--cmdline', cmdline] + [x for d in disks for x in ('--disk', d)]


def boot(a, arm, label, loud=False):
    work = os.path.join(a.workdir, arm)
    t0 = time.monotonic()
    g = Guest(command(a, arm, work, loud), os.path.join(work, label + '.log'))
    out, left = {'arm': arm, 'label': label}, lambda: a.budget - (time.monotonic() - t0)
    try:
        while left() > 0 and g.p.poll() is None and not g.expect(rb'console:/ [$#]', 2):
            g.send('')
        if left() <= 0 or g.p.poll() is not None:
            return out | {'failed': 'no shell' if g.p.poll() is None else f'exited {g.p.returncode} before a shell', 'last': g.last()}
        out['shell_s'] = round(time.monotonic() - t0, 1)
        z = None
        while left() > 0 and g.p.poll() is None and z is None:
            g.send('logcat -b events -d | grep -m1 boot_progress_start | sed "s/.*: /ZYG=/"')
            z = g.expect(rb'\nZYG=(\d+)\r?\n', 2)
        if not z:
            return out | {'failed': 'no zygote', 'last': g.last()}
        # The guest's own clock says when; the host's says the guest's clock is honest.
        out['zygote_uptime_s'], out['zygote_seen_s'] = round(int(z.group(1)) / 1000, 1), round(time.monotonic() - t0, 1)
        g.send('su 0 stop; echo STOPPED')
        g.expect(rb'\nSTOPPED', 60)
        time.sleep(5)
        g.send(tcg.BENCH)
        start = time.monotonic()
        m = g.expect(rb'[\s\S]*\nBDONE', 600)
        out['bench_host_s'] = round(time.monotonic() - start, 1)
        times = [int(x) * 60 + float(y) for x, y in re.findall(tcg.REAL, m.group(0))] if m else []
        if len(times) < 6:
            return out | {'failed': 'the CPU tests did not finish', 'last': g.last()}
        out['loop100k_s'], out['md5x4_s'] = statistics.median(times[0::2]), statistics.median(times[1::2])
        out['peak_rss_mb'] = tcg.peak_rss_mb(g.p.pid)
        g.send('su 0 dmesg | grep -cE "BUG|WARNING|Oops|segfault"; su 0 ls /data/tombstones | wc -l; echo CDONE')
        m = g.expect(rb'\n(\d+)\r?\n(\d+)\r?\nCDONE', 30)
        out['kernel_warnings'], out['tombstones'] = (int(m.group(1)), int(m.group(2))) if m else (None, None)
        return out
    finally:
        g.p.terminate()
        try:
            g.p.wait(20)
        except subprocess.TimeoutExpired:
            g.p.kill()
            g.p.wait()


def main():
    p = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    p.add_argument('sysdir')
    p.add_argument('workdir')
    p.add_argument('--qemu', required=True)
    p.add_argument('--uemulator', required=True)
    p.add_argument('--boots', type=int, default=3)
    p.add_argument('--cores', type=int, default=4)
    p.add_argument('--memory', type=int, default=2048)
    p.add_argument('--budget', type=float, default=600, help='seconds per boot, to zygote')
    a = p.parse_args()
    rows, arms = [], []

    def run(arm, label, loud=False):
        r = boot(a, arm, label, loud)
        print(json.dumps({k: v for k, v in r.items() if k != 'last'}), flush=True)
        print(''.join(f'    | {l}\n' for l in r.get('last', [])), end='', flush=True)
        return r

    for arm in ('qemu', 'uemulator'):
        tcg.prepare(a.sysdir, os.path.join(a.workdir, arm), 'x86_64', True)
        if 'failed' not in run(arm, 'first', loud=True):
            arms.append(arm)
    for n in range(a.boots if len(arms) == 2 else 0):
        for arm in arms if n % 2 == 0 else arms[::-1]:
            rows.append(run(arm, f'boot{n + 1}'))
    json.dump(rows, open(os.path.join(a.workdir, 'rows.json'), 'w'), indent=1)
    if len(arms) < 2:
        sys.exit(f'only {", ".join(arms) or "neither"} booted')
    keys = ('shell_s', 'zygote_uptime_s', 'zygote_seen_s', 'loop100k_s', 'md5x4_s', 'peak_rss_mb')
    print('\n| Median of the boots that finished | QEMU | uemulator |\n|---|---|---|')
    med = lambda arm, k: statistics.median([r[k] for r in rows if r['arm'] == arm and 'failed' not in r] or [float('nan')])
    for k in keys:
        print(f'| {k} | {med("qemu", k):g} | {med("uemulator", k):g} |')
    print('| failed boots | ' + ' | '.join(str(sum(r['arm'] == x and 'failed' in r for r in rows)) for x in ('qemu', 'uemulator')) + ' |')


if __name__ == '__main__':
    main()
