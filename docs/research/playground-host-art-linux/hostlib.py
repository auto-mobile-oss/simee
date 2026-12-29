"""Shared helpers: a `simee serve` of our own with SIMEE_CALL_SPANS, host_app calls, CPU steal, process sampling.

Run scripts with `python3 -I` from a directory that holds no other Python files.
"""
import json
import os
import shutil
import signal
import socket
import subprocess
import tempfile
import threading
import time

TICKS = os.sysconf('SC_CLK_TCK')


def cpu_stat():
    """(total, steal, busy) jiffies of the whole VM, from /proc/stat."""
    f = [int(x) for x in open('/proc/stat').readline().split()[1:]]
    total = sum(f[:8])
    idle = f[3] + f[4]
    return total, f[7], total - idle - f[7]


def child_cpu(pid):
    """Seconds of CPU of everything `pid` waited for (cutime + cstime), and of itself."""
    f = open(f'/proc/{pid}/stat').read().rsplit(')', 1)[1].split()
    ut, st, cut, cst = (int(f[i]) for i in (11, 12, 13, 14))
    return (cut + cst) / TICKS, (ut + st) / TICKS


def descendants(root):
    """pid -> (comm, ppid) of every process under `root`."""
    tree = {}
    for p in os.listdir('/proc'):
        if not p.isdigit():
            continue
        try:
            raw = open(f'/proc/{p}/stat').read()
            comm = raw[raw.index('(') + 1:raw.rindex(')')]
            tree[int(p)] = (comm, int(raw[raw.rindex(')') + 2:].split()[1]))
        except (OSError, ValueError):
            pass
    out, todo = {}, [root]
    while todo:
        cur = todo.pop()
        for pid, (comm, ppid) in tree.items():
            if ppid == cur and pid not in out:
                out[pid] = comm
                todo.append(pid)
    return out


def comm_is_app(pid):
    try:
        return os.readlink(f'/proc/{pid}/exe').endswith('/dalvikvm64')
    except OSError:
        return False


class Sampler(threading.Thread):
    """Samples the processes under `root` every `every` s: peak VmHWM and VmRSS of the biggest one, thread count."""

    def __init__(self, root, every=0.02):
        super().__init__(daemon=True)
        self.root, self.every, self.stop_flag = root, every, False
        self.hwm_kb = 0
        self.rss_series = []  # (t, kb) of the app process
        self.threads = 0
        self.last_rss_kib = 0
        self.t0 = time.perf_counter()

    def run(self):
        while not self.stop_flag:
            for pid, comm in descendants(self.root).items():
                try:
                    st = open(f'/proc/{pid}/status').read()
                except OSError:
                    continue
                v = {}
                for line in st.splitlines():
                    if line.startswith(('VmHWM:', 'VmRSS:', 'Threads:')):
                        k, x = line.split(':')
                        v[k] = int(x.split()[0])
                if comm_is_app(pid):
                    self.last_rss_kib = v.get('VmRSS', 0)
                if v.get('VmHWM', 0) > self.hwm_kb:
                    self.hwm_kb = v['VmHWM']
                    self.threads = max(self.threads, v.get('Threads', 0))
                    self.rss_series.append((round(time.perf_counter() - self.t0, 3), v.get('VmRSS', 0)))
            time.sleep(self.every)

    def finish(self):
        self.stop_flag = True
        self.join()


class Server:
    """A `simee serve` of this run's own, and a connection to it."""

    def __init__(self, simee, work, env, extra=()):
        os.makedirs(work, exist_ok=True)
        self.spans = os.path.join(work, 'spans.jsonl')
        self.socket_dir = tempfile.mkdtemp(prefix='hb-', dir='/tmp')
        path = os.path.join(self.socket_dir, 's')
        self.log = open(os.path.join(work, 'serve.log'), 'w')
        env = dict(env, SIMEE_CALL_SPANS=self.spans, SIMEE_STATE_DIR=os.path.join(work, 'state'))
        self.process = subprocess.Popen([simee, 'serve', '--socket', path, *extra], env=env, stdout=self.log, stderr=self.log)
        self.at = os.path.getsize(self.spans) if os.path.exists(self.spans) else 0
        for _ in range(400):
            self.peer = socket.socket(socket.AF_UNIX)
            try:
                self.peer.connect(path)
                break
            except OSError:
                self.peer.close()
                if self.process.poll() is not None:
                    raise SystemExit(f'simee serve ended: see {self.log.name}')
                time.sleep(0.05)
        else:
            raise SystemExit('simee serve did not answer')
        self.answers = self.peer.makefile('r')

    def call(self, method, params, measure=True):
        """(answer, spans, m): m has wall_s, cpu_s (children), steal and busy jiffies, peak app RSS KiB."""
        pid = self.process.pid
        c0, _ = child_cpu(pid)
        t0s, st0, b0 = cpu_stat()
        sampler = Sampler(pid) if measure else None
        if sampler:
            sampler.start()
        w0 = time.perf_counter()
        self.peer.sendall((json.dumps({'id': 1, 'method': method, 'params': params}) + '\n').encode())
        while True:
            answer = json.loads(self.answers.readline())
            if 'result' in answer or 'error' in answer:
                break
        wall = time.perf_counter() - w0
        if sampler:
            sampler.finish()
        c1, own1 = child_cpu(pid)
        t1s, st1, b1 = cpu_stat()
        line = None
        with open(self.spans) as f:
            f.seek(self.at)
            raw = f.readline()
            self.at = f.tell()
        if raw:
            line = json.loads(raw)
        m = {'wall_s': wall, 'children_cpu_s': round(c1 - c0, 3), 'steal_jiffies': st1 - st0, 'total_jiffies': t1s - t0s,
             'busy_jiffies': b1 - b0, 'peak_rss_kib': sampler.hwm_kb if sampler else None,
             'threads': sampler.threads if sampler else None,
             'rss_growth': sampler.rss_series if sampler else None, 'rss_last_kib': sampler.last_rss_kib if sampler else None}
        if 'error' in answer:
            return {'ok': False, 'error': answer['error']}, line['spans'] if line else [], m
        return answer['result'], line['spans'] if line else [], m

    def stop(self):
        self.peer.close()
        self.process.send_signal(signal.SIGINT)
        try:
            self.process.wait(20)
        except subprocess.TimeoutExpired:
            self.process.kill()
        self.log.close()
        shutil.rmtree(self.socket_dir, ignore_errors=True)


def machine():
    out = {'cores': os.cpu_count()}
    for line in open('/proc/cpuinfo'):
        if line.startswith('model name'):
            out['cpu'] = line.split(':', 1)[1].strip()
            break
    out['mem_total_mib'] = int(open('/proc/meminfo').readline().split()[1]) // 1024
    out['kernel'] = os.uname().release
    out['lsm'] = open('/sys/kernel/security/lsm').read().strip()
    st = os.statvfs('/')
    out['disk_free_gib'] = round(st.f_bavail * st.f_frsize / 2**30, 1)
    return out


def env_for(sdk):
    return dict(os.environ, ANDROID_HOME=sdk, ANDROID_SDK_ROOT=sdk)


def median(xs):
    xs = sorted(xs)
    n = len(xs)
    return xs[n // 2] if n % 2 else (xs[n // 2 - 1] + xs[n // 2]) / 2
