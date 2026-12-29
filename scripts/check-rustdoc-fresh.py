#!/usr/bin/env python3
"""A CI job that restores a cache entry deletes rustdoc's output before it runs `cargo doc` (#3309).

  python3 -I scripts/check-rustdoc-fresh.py [workflow.yml ...]     (default: .github/workflows/ci.yml)

rustdoc merges every crate it documents into the cross-crate files already in the doc directory
(search index, trait and type impls). With the 358 MB a restored `target/doc` held, each of the 55
workspace crates took 31 s for 3 s of CPU, 202-233 s in all against 23 s on an empty directory
(docs/build.md "rustdoc's restored output"). So in a job that uses `tinkworks/ci-setup`, the first
`cargo doc` follows a step that removes the doc directory (`rm -rf target/doc`) and the last one is
followed by another, before the entry is saved. Jobs are the workflow's two-space-indented keys; a
job with no `ci-setup` step restores nothing and is left alone. Text only, no YAML parser: a run
line or a comment that says `cargo doc` counts, which can only make the check stricter.
"""

import re
import sys

JOB = re.compile(r"^  ([A-Za-z0-9_-]+):\s*$")


def jobs(text):
    name, body = None, []
    in_jobs = False
    for line in text.splitlines():
        if line.startswith("jobs:"):
            in_jobs = True
            continue
        if not in_jobs:
            continue
        m = JOB.match(line)
        if m:
            if name:
                yield name, body
            name, body = m.group(1), []
        elif name is not None:
            body.append(line)
    if name:
        yield name, body


def problems(text):
    out = []
    for name, body in jobs(text):
        if not any("tinkworks/ci-setup@" in l for l in body):
            continue
        # A comment can mention the command; only a `run:` line (or its folded continuation) is one.
        docs = [i for i, l in enumerate(body) if "cargo doc" in l and not l.lstrip().startswith("#")]
        if not docs:
            continue
        rms = [i for i, l in enumerate(body) if re.search(r"rm -rf [^\n]*target/doc\b", l) and not l.lstrip().startswith("#")]
        if not any(i < docs[0] for i in rms):
            out.append(f"{name}: `cargo doc` (line {docs[0] + 1} of the job) runs with no `rm -rf target/doc` step before it")
        if not any(i > docs[-1] for i in rms):
            out.append(f"{name}: no `rm -rf target/doc` step after the last `cargo doc` (line {docs[-1] + 1} of the job), so the saved entry carries the doc directory")
    return out


def main(argv):
    paths = argv[1:] or [".github/workflows/ci.yml"]
    bad = []
    for p in paths:
        with open(p, encoding="utf-8") as f:
            bad += [f"{p}: {m}" for m in problems(f.read())]
    for m in bad:
        print(f"check-rustdoc-fresh: {m}", file=sys.stderr)
    if bad:
        print(
            "check-rustdoc-fresh: add a step `rm -rf target/doc` (plus `target/<triple>/doc` for a cross target) before "
            "the job's `cargo doc` and another before the cache save (docs/build.md \"rustdoc's restored output\")",
            file=sys.stderr,
        )
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
