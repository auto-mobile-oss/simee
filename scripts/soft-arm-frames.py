#!/usr/bin/env python3
"""Where a frame's time goes, from `dumpsys gfxinfo <package> framestats` (#6365, docs/research/arm64-speed/frames.md).

  soft-arm-frames.py stages <gfxinfo.txt>            one `STAGE name median p90 max` line a stage, and the frame count
  soft-arm-frames.py threads <before> <after> [N [ps.txt]]  CPU seconds of the busiest threads between two dumps of `task/*/stat`

Stages are differences of the columns HWUI writes; a stage is work or waiting by what it is: the UI thread's own,
the wait for the RenderThread, the RenderThread's, or the wait for the buffer queue and the display.
"""
import re
import sys

# name, from column, to column: in the order a frame goes through them.
STAGES = [
    ("vsync-delay", "IntendedVsync", "Vsync"),
    ("input-animation", "HandleInputStart", "PerformTraversalsStart"),
    ("layout", "PerformTraversalsStart", "DrawStart"),
    ("record", "DrawStart", "SyncQueued"),
    ("wait-render-thread", "SyncQueued", "SyncStart"),
    ("sync", "SyncStart", "IssueDrawCommandsStart"),
    ("issue-draw", "IssueDrawCommandsStart", "SwapBuffers"),
    ("swap", "SwapBuffers", "FrameCompleted"),
    ("total", "IntendedVsync", "FrameCompleted"),
]
DURATIONS = ["DequeueBufferDuration", "QueueBufferDuration"]


def rows(text):
    """The frames of a framestats dump, as dicts of column to nanoseconds."""
    out, header, inside = [], None, False
    for line in text.splitlines():
        line = line.strip()
        if line == "---PROFILEDATA---":
            inside, header = not inside, None
            continue
        if not inside or not line:
            continue
        cells = line.rstrip(",").split(",")
        if header is None:
            header = cells
            continue
        if len(cells) < len(header):
            continue
        row = dict(zip(header, cells))
        if row.get("Flags") != "0":  # a frame with flags (a skipped one, a window change) has no honest times
            continue
        try:
            out.append({k: int(v) for k, v in row.items()})
        except ValueError:
            continue
    return out


def pct(values, p):
    values = sorted(values)
    return values[min(len(values) - 1, int(len(values) * p / 100))] if values else 0.0


def stages(text):
    frames = rows(text)
    lines = [f"STAGE frames {len(frames)}"]
    if len(frames) >= 2:
        span = (frames[-1]["IntendedVsync"] - frames[0]["IntendedVsync"]) / 1e9
        lines.append(f"STAGE fps-over-window {len(frames) / span if span > 0 else 0:.2f}")
        gaps = [(b["FrameCompleted"] - a["FrameCompleted"]) / 1e6 for a, b in zip(frames, frames[1:])]
        # While the finger moves, not between swipes: the rate a user sees.
        moving = [g for g in gaps if g < 250]
        if moving:
            lines.append(f"STAGE fps-scrolling {1000 * len(moving) / sum(moving):.1f}")
        lines.append(f"STAGE completed-interval-ms {pct(gaps, 50):.0f} {pct(gaps, 90):.0f} {max(gaps):.0f}")
    for name, a, b in STAGES:
        ms = [(f[b] - f[a]) / 1e6 for f in frames if f.get(a, 0) > 0 and f.get(b, 0) > 0]
        if ms:
            lines.append(f"STAGE {name} {pct(ms, 50):.1f} {pct(ms, 90):.1f} {max(ms):.1f}")
    for col in DURATIONS:
        ms = [f[col] / 1e6 for f in frames if f.get(col, -1) >= 0]
        if ms:
            lines.append(f"STAGE {col} {pct(ms, 50):.1f} {pct(ms, 90):.1f} {max(ms):.1f}")
    return lines


STAT = re.compile(r"^(\d+) \((.*)\) \S (.*)$")


def snapshot(path):
    """`/proc/<pid>/task/<tid>/stat` lines in a file as {(tid, comm): utime + stime in clock ticks}."""
    out = {}
    for line in open(path, errors="replace"):
        m = STAT.match(line.strip())
        if m:
            rest = m.group(3).split()
            if len(rest) > 11 and rest[10].isdigit() and rest[11].isdigit():
                out[(int(m.group(1)), m.group(2))] = int(rest[10]) + int(rest[11])
    return out


def owners(path):
    """`ps -A -T -o PID,TID,NAME` in a file as {tid: the process's name}."""
    procs, out = {}, {}
    rows = []
    for line in open(path, errors="replace"):
        parts = line.split(None, 2)
        if len(parts) == 3 and parts[0].isdigit() and parts[1].isdigit():
            rows.append((int(parts[0]), int(parts[1]), parts[2].strip()))
    for pid, tid, name in rows:
        if pid == tid:
            procs[pid] = name
    for pid, tid, _ in rows:
        out[tid] = procs.get(pid, str(pid))
    return out


def threads(before, after, top=12, owned=None, hz=100):
    a, b = snapshot(before), snapshot(after)
    who = owners(owned) if owned else {}
    delta = sorted(((b[k] - a.get(k, 0)) / hz, k) for k in b if b[k] - a.get(k, 0) > 0)[::-1]
    return [f"THREAD {secs:.2f} {who[tid] + ':' if tid in who else ''}{comm}" for secs, (tid, comm) in delta[:top]]


if __name__ == "__main__":
    if len(sys.argv) >= 3 and sys.argv[1] == "stages":
        print("\n".join(stages(open(sys.argv[2]).read())))
    elif len(sys.argv) >= 4 and sys.argv[1] == "threads":
        print("\n".join(threads(sys.argv[2], sys.argv[3], int(sys.argv[4]) if len(sys.argv) > 4 else 12, sys.argv[5] if len(sys.argv) > 5 else None)))
    else:
        sys.exit(__doc__)
