#!/usr/bin/env python3
"""Tells a new failure of AutoMobile's harness from an expected one (scripts/ci/x86-harness.sh, #4823).

    x86-harness-verdict.py <form factor> <the harness's log dir> <expected failures>
        [--board B] [--boot SECONDS] [--result TSV] [--markdown FILE]

Reads the harness's coverage.tsv and each failed step's log, and prints a row per step: `pass`;
`expected`, a failure the list has for this form factor whose log matches the row's pattern; `NEW`, any
other step that didn't pass; `FIXED`, a step the list says always fails that passed. A row for a step the
harness didn't run is `STALE`. Exits 1 on NEW, FIXED or STALE, so the list can't hide a failure or rot.

The list has tab-separated fields: form factors (comma separated, or `*`), the step as the harness names
it, `always` or `sometimes`, a regular expression the step's log must match, why it fails, and optionally
a regular expression that what the guest had in front must match (the tool's `.front` file). In a `simee:`
step, which makes several calls, every call that failed or missed its `expect` must match by itself, so a
row for one call doesn't excuse another."""
import argparse
import re
import sys
from pathlib import Path


def expected(path: Path, form_factor: str):
    """The list's rows for the form factor: {step: (always, pattern, why)}."""
    rows = {}
    for n, line in enumerate(path.read_text().splitlines(), 1):
        if not line.strip() or line.startswith("#"):
            continue
        fields = line.split("\t")
        if len(fields) not in (5, 6) or not all(f.strip() for f in fields) or fields[2] not in ("always", "sometimes"):
            sys.exit(f"{path}:{n}: want form factors, step, always|sometimes, pattern, why[, front], separated by tabs")
        where, step, how, pattern, why, *front = fields
        if where != "*" and form_factor not in where.split(","):
            continue
        if step in rows:
            sys.exit(f"{path}:{n}: a second row for {step} on {form_factor}")
        rows[step] = (how == "always", re.compile(pattern, re.M), why, re.compile(front[0], re.M) if front else None)
    return rows


def step_log(logs: Path, step: str, kind: str = "log") -> str:
    """What the failed step printed, or for `front` what the guest showed then: the harness's file for it."""
    name = re.sub(r"[^A-Za-z0-9]", "_", step.removeprefix("simee:"))
    path = logs / (f"method-{name}.out" if step.startswith("simee:") else f"fail-{name}.{kind}")
    return path.read_text(errors="replace") if path.is_file() else ""


def failed_calls(step: str, log: str) -> list[str]:
    """The parts of the log a row must match: a tool's whole log, or each call of a method step that failed
    or missed an `expect`. None when no call did: the step failed for another reason (an escape to adb)."""
    if not step.startswith("simee:"):
        return [log]
    calls = re.split(r"^(?=\$ simee )", log, flags=re.M)
    return [call for call in calls if re.search(r"^(call failed: exit \d+|expect .*: no match)$", call, re.M)]


def matched(pattern: re.Pattern, log: str) -> str:
    """The line the pattern matched; from the match to the end of its JSON string in a long one."""
    m = pattern.search(log)
    line = log[log.rfind("\n", 0, m.start()) + 1 :].splitlines()[0].strip()
    return line if len(line) <= 200 else log[m.start() : m.start() + 200].splitlines()[0].split('"')[0]


def excuse(row, step: str, log: str, front: str) -> tuple[bool, str]:
    """Whether the list's row covers this failure, and what the step said."""
    _, pattern, why, in_front = row
    calls = failed_calls(step, log)
    other = [call for call in calls if not pattern.search(call)]
    if other or not calls:
        return False, reason("".join(other) or log)
    if in_front and not in_front.search(front):
        shown = "; ".join(dict.fromkeys(re.findall(r"mCurrentFocus=Window.*", front))) or "nothing"
        return False, f"{matched(pattern, calls[0])}, and the guest doesn't have /{in_front.pattern}/ in front: {shown}"
    return True, f"{why}: {matched(pattern, calls[0])}"


def reason(log: str) -> str:
    """The log's line that says most: an error or a missed read-back, else its last."""
    lines = [line.strip() for line in log.splitlines() if line.strip()]
    if lines and (message := re.match(r'\{"message":"([^"]+)"', lines[-1])):
        return message[1]
    said = [line for line in lines if re.match(r"(Error: |expect .*: no match)", line)]
    return (said or lines[-1:] or ["no log"])[0][:200]


def main() -> int:
    p = argparse.ArgumentParser()
    p.add_argument("form_factor")
    p.add_argument("logs", type=Path)
    p.add_argument("expected", type=Path)
    p.add_argument("--board", default="-")
    p.add_argument("--boot", default="-")
    p.add_argument("--result", type=Path)
    p.add_argument("--markdown", type=Path)
    a = p.parse_args()

    known = expected(a.expected, a.form_factor)
    steps = [line.split("\t") for line in (a.logs / "coverage.tsv").read_text().splitlines()[1:]]
    if not steps:
        sys.exit("coverage.tsv has no steps")
    failed = {step for step, result, *_ in steps if result != "pass"}
    table = []
    for step, result, ms, *_ in steps:
        row = known.get(step)
        log = step_log(a.logs, step)
        if result == "pass":
            # A step that runs twice may fail once.
            fixed = row and row[0] and step not in failed
            table.append((step, ms, "FIXED" if fixed else "pass", f"delete its row: {row[2]}" if fixed else ""))
        elif result == "fail" and row:
            ok, said = excuse(row, step, log, step_log(a.logs, step, "front"))
            table.append((step, ms, "expected" if ok else "NEW", said))
        else:
            table.append((step, ms, "NEW", reason(log) if result == "fail" else result))
    ran = {step for step, *_ in steps}
    table += [(step, "-", "STALE", "the harness has no such step") for step in known if step not in ran]

    count = {word: sum(row[2] == word for row in table) for word in ("pass", "expected", "NEW", "FIXED", "STALE")}
    bad = count["NEW"] + count["FIXED"] + count["STALE"]
    print(f"== {a.form_factor} on the {a.board} board")
    for step, ms, word, note in table:
        print(f"{a.form_factor:9} {word:9} {ms:>6} ms  {step}{'  # ' + note if note else ''}")
    for step, _, word, note in table:
        if word in ("NEW", "FIXED", "STALE"):
            print(f"::error::{a.form_factor}: {word}: {step}: {note}")
    said = f"{len(steps)} steps: {count['pass']} pass, {count['expected']} expected failures, {count['NEW']} new failures"
    said += "".join(f", {count[w]} {w}" for w in ("FIXED", "STALE") if count[w])
    print(f"== {a.form_factor}: {said}")
    if a.result:
        row = (a.form_factor, a.board, a.boot, len(steps), count["pass"], count["expected"], count["NEW"])
        verdict = "fail" if bad else "pass"
        a.result.write_text("\t".join(map(str, (*row, verdict))) + "\n")
    if a.markdown:
        with a.markdown.open("a") as f:
            f.write(f"### {a.form_factor}, {a.board} board: {said}\n\n| Step | Result | ms | Why |\n| --- | --- | --- | --- |\n")
            for step, ms, word, note in table:
                cells = [c.replace("|", "\\|").replace("<", "&lt;") for c in (f"`{step}`", word, ms, note)]
                f.write(f"| {' | '.join(cells)} |\n")
            f.write("\n")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
