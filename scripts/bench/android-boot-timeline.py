#!/usr/bin/env python3
"""Android launch and warm-boot breakdown: where a warm emu boot spends its time, host then guest.

    python3 -I scripts/bench/android-boot-timeline.py --avd AVD [--emu BIN] [--port N] [--rounds N]
        [--arm LABEL] [--quick] [--no-quiet-gate] [--out DIR]
    python3 -I scripts/bench/android-boot-timeline.py test      # the parsers' self-test

Boots an AVD you made (it creates and deletes nothing) --rounds times (default 3) with this
checkout's release emu (`-verbose -no-window -no-audio -no-boot-anim`), each to sys.boot_completed,
and stops it by its PID (SIGINT). Boot it once first, so every measured boot is a warm one. Each
measure is milliseconds from the spawn (the host's uptime clock read just before it):

  host   main entered            exec and dyld: emu's `main` on the same clock
         <stage>                 each `emu: launch +N ms: <stage>` line emu prints with -verbose
                                 (AVD config parsed, console listening, boot plan built, disks
                                 opened, renderer attached, vCPUs started, guest probed the GPU)
         adb device              `adb get-state` first says device (polled every 50 ms)
         boot completed          `getprop sys.boot_completed` first says 1
  guest  the guest's own clock from its kernel's start, added to `vCPUs started` (read after the
         boot, through `su 0`: a google_apis or AOSP image):
         kernel runs /init       dmesg's `Run /init as init process`
         <service>               ro.boottime.<service>: init, ueventd, servicemanager, vold,
                                 apexd, adbd, zygote, surfaceflinger (when init started it)
         boot_progress_*         the events log's boot_progress_start (zygote's main),
                                 system_run, pms_ready, ams_ready, enable_screen

The table gives each measure's median over rounds. --arm names the build (before, after) so two
runs compare. docs/android.md "Launch and warm-boot breakdown" quotes it.
"""
import argparse, importlib.util, os, re, shutil, signal, subprocess, sys, threading, time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
sys.dont_write_bytecode = True  # no __pycache__ beside the scripts
_spec = importlib.util.spec_from_file_location('summarize', os.path.join(HERE, 'summarize.py'))
summarize = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(summarize)

CLOCK = getattr(time, 'CLOCK_UPTIME_RAW', time.CLOCK_MONOTONIC)  # sim_hostclock::mono_ns's clock
LAUNCH = re.compile(r'^emu: launch \+(\d+) ms: (.*)$')
MAIN = re.compile(r'^main entered at host uptime (\d+) ns$')
PROGRESS = re.compile(r'\b(boot_progress_[a-z_]+): (\d+)')
# ro.boottime.<service>: when init started it, in ns of the guest's clock (read through su: shell
# can't read boottime properties on API 36).
GUEST_PROPS = [('ro.boottime.init', 'guest: first-stage init'), ('ro.boottime.ueventd', 'guest: ueventd'),
               ('ro.boottime.servicemanager', 'guest: servicemanager'), ('ro.boottime.vold', 'guest: vold'),
               ('ro.boottime.apexd', 'guest: apexd'), ('ro.boottime.adbd', 'guest: adbd'),
               ('ro.boottime.zygote', 'guest: zygote'), ('ro.boottime.surfaceflinger', 'guest: surfaceflinger')]
# The kernel's own line for handing over to init, `[    0.524431] Run /init as init process`.
RUN_INIT = re.compile(r'\[\s*(\d+\.\d+)\] Run /init as init process')
EVENTS = ['boot_progress_start', 'boot_progress_system_run', 'boot_progress_pms_ready', 'boot_progress_ams_ready',
          'boot_progress_enable_screen']


def log(msg):
    print(f'[{time.strftime("%H:%M:%S")}] {msg}', file=sys.stderr, flush=True)


def now_ns():
    return time.clock_gettime_ns(CLOCK)


def adb(adb_bin, serial, *args, timeout=30):
    try:
        return subprocess.run([adb_bin, '-s', serial, *args], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                              text=True, timeout=timeout).stdout
    except subprocess.TimeoutExpired:
        return ''


def host_marks(lines, spawn_ns):
    """(stage, ms after the spawn) for emu's launch lines: `main entered` from its uptime-clock
    reading, every other stage from its offset to `main`."""
    main_ms, marks = None, []
    for line in lines:
        m = LAUNCH.match(line)
        if not m:
            continue
        at, what = int(m.group(1)), m.group(2)
        mm = MAIN.match(what)
        if mm:
            main_ms = (int(mm.group(1)) - spawn_ns) / 1e6
            marks.append(('host: main entered', round(main_ms, 1)))
        elif main_ms is not None and not any(k == f'host: {what}' for k, _ in marks):
            # The first time only: a guest reboot runs the machine's stages again.
            marks.append((f'host: {what}', round(main_ms + at, 1)))
    return marks


def guest_marks(props, events, dmesg, vcpus_ms):
    """(stage, ms after the spawn) for the guest's own timeline, which starts at `vCPUs started`."""
    out = []
    m = RUN_INIT.search(dmesg)
    if m:
        out.append(('guest: kernel runs /init', round(vcpus_ms + float(m.group(1)) * 1e3, 1)))
    for key, name in GUEST_PROPS:
        m = re.search(r'\[' + re.escape(key) + r'\]: \[(\d+)\]', props)
        if m:
            out.append((name, round(vcpus_ms + int(m.group(1)) / 1e6, 1)))
    seen = {}
    for m in PROGRESS.finditer(events):
        seen.setdefault(m.group(1), int(m.group(2)))
    for e in EVENTS:
        if e in seen:
            out.append((f'guest: {e}', round(vcpus_ms + seen[e], 1)))
    return out


def boot_once(a, adb_bin, serial, log_path):
    cmd = [a.emu, '-avd', a.avd, '-port', str(a.port), '-no-window', '-no-audio', '-no-boot-anim', '-verbose']
    lines, out = [], open(log_path, 'w')
    spawn = now_ns()
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, bufsize=1)
    log(f'emu pid {p.pid}')

    def read():
        for line in p.stdout:
            out.write(line)
            lines.append(line.rstrip('\n'))

    reader = threading.Thread(target=read, daemon=True)
    reader.start()
    marks, t_adb, deadline = [], None, time.monotonic() + a.timeout
    try:
        while time.monotonic() < deadline and p.poll() is None:
            if t_adb is None:
                if adb(adb_bin, serial, 'get-state', timeout=5).strip() == 'device':
                    t_adb = (now_ns() - spawn) / 1e6
            elif adb(adb_bin, serial, 'shell', 'getprop', 'sys.boot_completed', timeout=5).strip() == '1':
                t_boot = (now_ns() - spawn) / 1e6
                # After the boot: nothing here is on the measured path.
                props = adb(adb_bin, serial, 'shell', 'su', '0', 'getprop') or adb(adb_bin, serial, 'shell', 'getprop')
                dmesg = adb(adb_bin, serial, 'shell', 'su', '0', 'dmesg')
                events = adb(adb_bin, serial, 'logcat', '-b', 'events', '-d', '-s', 'boot_progress_*')
                if not PROGRESS.search(events):
                    events = adb(adb_bin, serial, 'logcat', '-b', 'events', '-d')
                out.write('--- getprop\n' + props + '--- boot_progress events\n' + events + '--- dmesg\n' + dmesg)
                marks = host_marks(list(lines), spawn)
                vcpus = next((ms for k, ms in marks if k.startswith('host: vCPUs started')), None)
                marks.append(('host: adb device', round(t_adb, 1)))
                if vcpus is not None:
                    marks += guest_marks(props, events, dmesg, vcpus)
                marks.append(('boot completed', round(t_boot, 1)))
                break
            time.sleep(0.05)
    finally:
        if p.poll() is None:
            p.send_signal(signal.SIGINT)
            try:
                p.wait(60)
            except subprocess.TimeoutExpired:
                log(f'emu pid {p.pid} did not stop in 60 s; SIGKILL')
                p.kill()
                p.wait()
        reader.join(5)
        out.close()
    return sorted(marks, key=lambda kv: kv[1])


def self_test():
    """`android-boot-timeline.py test`: the line parsers on fixed input."""
    spawn = 1_000_000_000
    lines = ['emu: launch +0 ms: main entered at host uptime 1004500000 ns', 'emu: thread QoS profile: default',
             'emu: launch +3 ms: AVD config parsed', 'emu: launch +330 ms: vCPUs started (first guest entry)',
             'emu: launch +9000 ms: vCPUs started (first guest entry)']
    marks = host_marks(lines, spawn)
    assert marks == [('host: main entered', 4.5), ('host: AVD config parsed', 7.5),
                     ('host: vCPUs started (first guest entry)', 334.5)], marks  # a reboot's stages again: not counted
    props = '[ro.boottime.init]: [34838166]\n[ro.boottime.zygote]: [800000000]\n[ro.boottime.init.selinux]: [1]\n'
    events = '12-10 boot_progress_start: 950\n12-10 boot_progress_enable_screen: 2200\n12-10 boot_progress_start: 99999\n'
    dmesg = '[    0.000000] Booting Linux\n[    0.031250] Run /init as init process\n'
    assert guest_marks(props, events, dmesg, 334.5) == [
        ('guest: kernel runs /init', 365.8), ('guest: first-stage init', 369.3), ('guest: zygote', 1134.5),
        ('guest: boot_progress_start', 1284.5), ('guest: boot_progress_enable_screen', 2534.5)], guest_marks(props, events, dmesg, 334.5)
    assert guest_marks('', '', '', 0) == []
    print('android-boot-timeline.py: self-test passed')
    return 0


def main():
    if sys.argv[1:] == ['test']:
        return self_test()
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter, usage=argparse.SUPPRESS)
    p.add_argument('--avd', required=True, help='an AVD of your own, booted once already')
    p.add_argument('--emu', help='the emu binary (default: build and sign this checkout\'s release emu)')
    p.add_argument('--port', type=int, default=5730)
    p.add_argument('--rounds', type=int, default=3)
    p.add_argument('--arm', default='emu', help='the label of this build in the table (before, after)')
    p.add_argument('--timeout', type=int, default=300, help='seconds a boot may take')
    p.add_argument('--quick', action='store_true')
    p.add_argument('--no-quiet-gate', action='store_true', help='skip the quiet-host gate (a smoke run; its numbers are not published)')
    p.add_argument('--out', default=os.path.join(REPO, 'bench', 'results'))
    a = p.parse_args()
    sdk = os.environ.get('ANDROID_HOME') or os.path.expanduser('~/Library/Android/sdk')
    adb_bin = shutil.which('adb') or os.path.join(sdk, 'platform-tools', 'adb')
    if not os.path.exists(adb_bin):
        print('android-boot-timeline.py: skipped: no adb', file=sys.stderr)
        return 3
    serial = f'emulator-{a.port}'
    rounds = 1 if a.quick else a.rounds
    summarize.quiet_gate(a.no_quiet_gate, targets=(a.avd, serial))
    host_start = summarize.host()
    if not a.emu:
        log('building target/release/emu')
        subprocess.run(['cargo', 'build', '-q', '--release', '-p', 'simee-emu'], cwd=REPO, check=True)
        a.emu = os.path.join(REPO, 'target', 'release', 'emu')
        if sys.platform == 'darwin':
            subprocess.run(['codesign', '-s', '-', '-f', '--entitlements', os.path.join(REPO, 'scripts', 'hypervisor.entitlements'), a.emu],
                           check=True, stderr=subprocess.DEVNULL)
    os.makedirs(a.out, exist_ok=True)
    stamp = time.strftime('%Y%m%d-%H%M%S')
    samples = []
    for r in range(1, rounds + 1):
        marks = boot_once(a, adb_bin, serial, os.path.join(a.out, f'android-boot-timeline-{stamp}-{a.arm}-{r}.log'))
        if not marks:
            log(f'round {r}: no boot_completed')
            samples.append({'round': r, 'arm': a.arm, 'metric': 'error', 'value': 'failed', 'load1': None})
        for metric, value in marks:
            log(f'round {r} {metric}={value}')
            samples.append({'round': r, 'arm': a.arm, 'metric': f'{metric}, ms', 'value': value, 'load1': round(os.getloadavg()[0], 2)})
        time.sleep(5)  # the previous guest's host threads finish exiting
    out = os.path.join(a.out, f'android-boot-timeline-{stamp}-{a.arm}.json')
    print(summarize.finish('android-boot-timeline', samples, host_start, summarize.host(), out, ' '.join(sys.argv[1:]), [a.arm],
                           f'{a.avd}, warm boots; ms from the spawn; guest stages on the guest clock from vCPUs started.'))
    return 0


if __name__ == '__main__':
    sys.exit(main())
