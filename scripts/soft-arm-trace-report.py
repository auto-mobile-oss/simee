#!/usr/bin/env python3
"""What one cold start of an app waited on, from a guest Perfetto trace written by soft-arm-starts.sh (#6235).

    python3 -I scripts/soft-arm-trace-report.py [--package com.android.settings] TRACE.pftrace[.gz]...

needs: `pip install perfetto` (it downloads the `trace_processor` binary; TRACE_PROCESSOR_BIN names one). Prints, for each
trace, in the window from the app's process starting to the end of its first frame (`launching: <package>` of system_server
where the trace has it): the main thread's and the RenderThread's time by scheduler state (running, runnable, sleeping,
uninterruptible with the kernel function it blocked in), the main thread's largest slices, the other threads of the process,
what else used the CPUs, and binder calls. Plain text, one section a trace; compare only traces of one job.
"""
import argparse
import gzip
import os
import re
import shutil
import sys
import tempfile

from perfetto.trace_processor import TraceProcessor, TraceProcessorConfig

MS = 1e6


def q(tp, sql):
    return list(tp.query(sql))


def ms(ns):
    return f"{ns / MS:9.1f}"


def window(tp, package):
    """(upid, pid, start, end, how): the newest process of the package, and the launch's span."""
    procs = q(tp, f"select upid, pid, start_ts from process where name = '{package}' and start_ts is not null order by start_ts desc limit 1")
    if not procs:
        return None
    upid, pid, start = procs[0].upid, procs[0].pid, procs[0].start_ts
    launch = q(
        tp,
        f"select ts, dur from slice where name = 'launching: {package}' and ts + dur >= {start} order by ts limit 1",
    )
    if launch and launch[0].dur > 0:
        return upid, pid, min(start, launch[0].ts), launch[0].ts + launch[0].dur, "launching slice"
    # No launch slice: to the end of the first frame the app's RenderThread drew.
    frame = q(
        tp,
        f"select s.ts + s.dur as e from slice s join thread_track tt on s.track_id = tt.id join thread t using (utid)"
        f" where t.upid = {upid} and t.name = 'RenderThread' and s.name like 'DrawFrame%' order by s.ts limit 1",
    )
    if frame:
        return upid, pid, start, frame[0].e, "first DrawFrame"
    end = q(tp, "select max(ts + dur) as e from slice")[0].e
    return upid, pid, start, end, "end of trace"


def thread_states(tp, upid, tid_filter, t0, t1, title):
    print(f"\n{title}: time in the window by scheduler state, ms")
    rows = q(
        tp,
        f"""select t.tid, t.name, ts.state, ts.blocked_function as fn, ts.io_wait as io,
                 sum(min(ts.ts + ts.dur, {t1}) - max(ts.ts, {t0})) as d, count(*) as n
            from thread_state ts join thread t using (utid)
            where t.upid = {upid} and {tid_filter} and ts.ts < {t1} and ts.ts + ts.dur > {t0}
            group by t.tid, ts.state, ts.blocked_function, ts.io_wait order by t.tid, d desc""",
    )
    names = {"R": "runnable", "R+": "runnable (preempted)", "S": "sleeping", "D": "uninterruptible", "Running": "running", "DK": "uninterruptible (kill)", "I": "idle"}
    last = None
    for r in rows:
        if r.d < 0.5 * MS:
            continue
        if last != r.tid:
            print(f"  thread {r.tid} {r.name}")
            last = r.tid
        extra = f"  in {r.fn}" if r.fn else ""
        extra += "  (io wait)" if r.io else ""
        print(f"    {ms(r.d)}  {names.get(r.state, r.state):22} x{r.n}{extra}")


def main_slices(tp, upid, pid, t0, t1):
    print("\nmain thread's slices (total ms, count; same name summed, digits dropped), largest first")
    rows = q(
        tp,
        f"""select s.name, s.depth, s.dur from slice s join thread_track tt on s.track_id = tt.id
            join thread t using (utid) where t.upid = {upid} and t.tid = {pid}
            and s.ts >= {t0} and s.ts < {t1} and s.dur > 0""",
    )
    agg = {}
    for r in rows:
        name = re.sub(r"[0-9]+", "#", r.name or "")[:70]
        a = agg.setdefault(name, [0, 0, r.depth])
        a[0] += r.dur
        a[1] += 1
        a[2] = min(a[2], r.depth)
    for name, (d, n, depth) in sorted(agg.items(), key=lambda kv: -kv[1][0])[:32]:
        print(f"  {ms(d)}  x{n:<5} depth {depth}  {name}")


def other_threads(tp, upid, t0, t1):
    print("\nthreads of the process by CPU time in the window, ms (running, then runnable and waiting for a CPU)")
    rows = q(
        tp,
        f"""select t.tid, t.name,
                 sum(case when ts.state = 'Running' then min(ts.ts + ts.dur, {t1}) - max(ts.ts, {t0}) else 0 end) as run,
                 sum(case when ts.state in ('R', 'R+') then min(ts.ts + ts.dur, {t1}) - max(ts.ts, {t0}) else 0 end) as wait
            from thread_state ts join thread t using (utid)
            where t.upid = {upid} and ts.ts < {t1} and ts.ts + ts.dur > {t0}
            group by t.tid order by run desc limit 14""",
    )
    for r in rows:
        print(f"  {ms(r.run)} {ms(r.wait)}  {r.tid:6} {r.name}")


def system_cpu(tp, t0, t1):
    span = t1 - t0
    ncpu = q(tp, "select count(distinct cpu) as n from sched")[0].n or 4
    print(f"\nCPU time of the whole guest in the window ({span / MS:.0f} ms, {ncpu} CPUs seen), by process, ms")
    rows = q(
        tp,
        f"""select coalesce(p.name, t.name, '?') as pname, p.pid as pid, sum(min(s.ts + s.dur, {t1}) - max(s.ts, {t0})) as d
            from sched s join thread t using (utid) left join process p using (upid)
            where s.ts < {t1} and s.ts + s.dur > {t0} and t.tid != 0
            group by p.pid, pname order by d desc limit 14""",
    )
    busy = sum(r.d for r in q(
        tp,
        f"""select sum(min(s.ts + s.dur, {t1}) - max(s.ts, {t0})) as d from sched s join thread t using (utid)
            where t.tid != 0 and s.ts < {t1} and s.ts + s.dur > {t0}""",
    ) if r.d)
    print(f"  busy {busy / MS:.0f} of {span * ncpu / MS:.0f} ms ({100 * busy / (span * ncpu):.0f} %)")
    for r in rows:
        print(f"  {ms(r.d)}  {r.pid!s:>6} {r.pname}")
    waiting = q(
        tp,
        f"""select coalesce(p.name, t.name) as pname, sum(min(ts.ts + ts.dur, {t1}) - max(ts.ts, {t0})) as d
            from thread_state ts join thread t using (utid) left join process p using (upid)
            where ts.state in ('R', 'R+') and ts.ts < {t1} and ts.ts + ts.dur > {t0} and t.tid != 0
            group by pname order by d desc limit 6""",
    )
    print("  time runnable but not running, threads summed, ms")
    for r in waiting:
        print(f"    {ms(r.d)}  {r.pname}")


def binder(tp, pid, t0, t1):
    print("\nbinder calls of the main thread in the window")
    try:
        rows = q(
            tp,
            f"""select server_process, aidl_name, count(*) as n, sum(client_dur) as d, max(client_dur) as m
                from android_binder_txns where client_pid = {pid} and client_tid = {pid} and client_ts >= {t0} and client_ts < {t1}
                group by server_process, aidl_name order by d desc limit 10""",
        )
    except Exception as e:  # the table needs the binder events and a new enough trace processor
        print(f"  none ({str(e).splitlines()[0][:80]})")
        return
    for r in rows:
        print(f"  {ms(r.d)}  x{r.n:<4} max {ms(r.m)}  {r.server_process} {r.aidl_name or ''}")
    if not rows:
        print("  none")


def report(path, package):
    print(f"\n===== {os.path.basename(path)} =====")
    work = tempfile.mkdtemp(prefix="trace-")
    try:
        raw = path
        if path.endswith(".gz"):
            raw = os.path.join(work, "t.pftrace")
            with gzip.open(path, "rb") as src, open(raw, "wb") as dst:
                shutil.copyfileobj(src, dst)
        cfg = TraceProcessorConfig(bin_path=os.environ.get("TRACE_PROCESSOR_BIN"))
        with TraceProcessor(trace=raw, config=cfg) as tp:
            w = window(tp, package)
            if not w:
                print(f"no process {package} in this trace")
                return
            upid, pid, t0, t1, how = w
            print(f"{package} pid {pid}; window {(t1 - t0) / MS:.0f} ms, process start to {how}")
            thread_states(tp, upid, f"t.tid = {pid}", t0, t1, "main thread")
            thread_states(tp, upid, "t.name = 'RenderThread'", t0, t1, "RenderThread")
            main_slices(tp, upid, pid, t0, t1)
            other_threads(tp, upid, t0, t1)
            system_cpu(tp, t0, t1)
            binder(tp, pid, t0, t1)
    finally:
        shutil.rmtree(work, ignore_errors=True)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--package", default="com.android.settings")
    ap.add_argument("traces", nargs="+")
    args = ap.parse_args()
    for t in args.traces:
        report(t, args.package)
    return 0


if __name__ == "__main__":
    sys.exit(main())
