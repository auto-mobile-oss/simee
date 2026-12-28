#!/usr/bin/env python3
"""Tell a red pull request when main was red the same way, and when main has recovered (#4217).

A pull request's CI tests the PR merged with main. When main is red, the PR goes red for a
failure it didn't cause, and "Re-run failed jobs" tests the same broken base again.

  stale_base.py explain   a finished, failed pull request CI run: compare its failed jobs (and
                          failed tests, where both runs name some) with main's CI at the PR's
                          merge base and at main's head. On a match: one sticky comment (updated
                          in place) and the `red-from-main` label. Without one, the label comes off.
  stale_base.py refresh   a green main CI run: for each open PR labeled `red-from-main` (oldest
                          first, at most MAX_PER_RUN), say "main is green again; update this
                          branch" once per green commit and take the label off. A push made with
                          the workflow's token starts no CI, so the branch is not updated here.

The unit compared is a job name without its matrix values, plus the steps that failed in it (a
clippy step failing in `linux` is not main's failing test step). `failed test` annotations
(scripts/ci/slow-tests.py) come first: a test that failed in both runs is a match whatever its job and step
are called (main runs most tests in `linux-coverage`, a pull request in `linux`), and a job whose tests are
named on both sides with none in common is not one, unless GitHub could have cut a shared one. Main's state at a commit is the verdict of main's
first finished run that included that commit (runs are coalesced).

Env: REPO, GH_TOKEN, WORKFLOW (default ci.yml); explain: RUN_ID (the PR run); refresh: RUN_ID (the
green main run; default the newest), DRY_RUN=1 (print, write nothing).
STALE_BASE_FIXTURES: a JSON file of saved API answers ({"<path>": answer}) read instead of GitHub;
writes are then recorded, never sent (scripts/ci/test-stale-base.sh).
"""

import json
import os
import subprocess
import sys
import time

LABEL = "red-from-main"
LABEL_COLOR = "b60205"
LABEL_DESCRIPTION = "Red because main was red at its base; refreshed when main recovers"
STICKY = "<!-- stale-base -->"
MAIN_RED_TITLE = "Main is red: CI"
MAX_PER_RUN = 10
PER_PAGE = 100
MAX_PAGES = 10  # a listing is read this many pages deep: 1000 commits, runs or comments
VERDICTS = ("success", "failure")
FAILED = ("failure", "timed_out")
MAX_NOTES = 10  # GitHub keeps this many errors of a step: that many tests may not be all of them
LOCK_WAITS = (0, 2, 10)  # seconds before each try at locking a conversation again
AGGREGATE = "ci-ok"  # the job that reports the others; never compared


def log(line):
    print(line, file=sys.stderr)


class GitHub:
    def __init__(self, repo, fixtures=None):
        self.repo = repo
        self.saved = None
        if fixtures:
            with open(fixtures, encoding="utf-8") as f:
                self.saved = json.load(f)
        self.writes = []

    def path(self, path):
        return path if path.startswith("repos/") else f"repos/{self.repo}/{path}"

    def get(self, path):
        path = self.path(path)
        if self.saved is not None:
            if path not in self.saved:
                raise KeyError(f"no saved answer for GET {path}")
            return self.saved[path]
        done = subprocess.run(["gh", "api", path], capture_output=True, text=True, timeout=60)
        if done.returncode != 0:
            raise RuntimeError(f"GET {path}: {done.stderr.strip()}")
        return json.loads(done.stdout)

    def get_all(self, path, key=None):
        """Every item of a listing, page by page (`key` names the list inside an object answer).
        With saved answers page 1 is `path` and page N is `path&page=N`; a missing page ends it."""
        items = []
        for page in range(1, MAX_PAGES + 1):
            where = path if page == 1 else f"{path}&page={page}"
            if self.saved is not None and page > 1 and self.path(where) not in self.saved:
                break
            answer = self.get(where)
            got = answer[key] if key else answer
            items += got
            if len(got) < PER_PAGE:
                break
        return items

    def write(self, method, path, fields):
        """True when GitHub took it. With saved answers it is recorded, never sent."""
        self.writes.append((method, path, fields))
        if self.saved is not None:
            return True
        command = ["gh", "api", "-X", method, self.path(path)]
        for key, value in fields.items():
            command += ["-f", f"{key}={value}"]
        done = subprocess.run(command, capture_output=True, text=True, timeout=60)
        if done.returncode != 0:
            log(f"{method} {path}: {done.stderr.strip()}")
        return done.returncode == 0


class Main:
    """Main's recent history and the verdicts of its finished runs of one workflow."""

    def __init__(self, gh, workflow):
        commits = gh.get_all(f"commits?sha=main&per_page={PER_PAGE}")
        self.index = {c["sha"]: i for i, c in enumerate(commits)}  # 0 is main's head
        runs = gh.get_all(
            f"actions/workflows/{workflow}/runs?branch=main&event=push&status=completed&per_page={PER_PAGE}",
            "workflow_runs",
        )
        # Only runs with a verdict (a cancelled one was superseded), on known commits, newest first.
        self.runs = [r for r in runs if r["conclusion"] in VERDICTS and r["head_sha"] in self.index]
        self.runs.sort(key=lambda r: self.index[r["head_sha"]])

    def at(self, sha):
        """Main's first finished run that included `sha`, or None."""
        i = self.index.get(sha)
        if i is None:
            return None
        covering = [r for r in self.runs if self.index[r["head_sha"]] <= i]
        return covering[-1] if covering else None

    def now(self):
        return self.runs[0] if self.runs else None


def base_name(job):
    """A matrix job's name without its matrix values: `linux (17)` is `linux`."""
    return job.split(" (", 1)[0]


class Failure:
    def __init__(self, steps=(), tests=()):
        self.steps = set(steps)
        self.tests = set(tests)

    def __eq__(self, other):
        return (self.steps, self.tests) == (other.steps, other.tests)


def failures(gh, run_id):
    """{job: Failure(steps, tests)} of a run's failed jobs: the names of its failed steps and of its
    failed tests (each empty when the run named none)."""
    jobs = gh.get_all(f"actions/runs/{run_id}/jobs?per_page={PER_PAGE}", "jobs")
    out = {}
    for job in jobs:
        name = base_name(job["name"])
        if name == AGGREGATE or job.get("conclusion") not in FAILED:
            continue
        failure = out.setdefault(name, Failure())
        failure.steps |= {s["name"] for s in job.get("steps") or [] if s.get("conclusion") in FAILED}
        for note in gh.get_all(f"check-runs/{job['id']}/annotations?per_page={PER_PAGE}"):
            if note.get("title") == "failed test":
                failure.tests.add(note["message"].strip())
    return out


def may_hide_shared(a, b):
    """Whether two lists of failed tests with none in common could still share one that GitHub cut.
    slow-tests.py sorts a list before GitHub cuts it, so only a test after the last one kept can be
    missing: one in the other list, or, with both cut, one in neither."""
    cut_a, cut_b = len(a) >= MAX_NOTES, len(b) >= MAX_NOTES
    return (cut_a and cut_b) or (cut_a and max(b) > max(a)) or (cut_b and max(a) > max(b))


def shared(mine, theirs):
    """The failures of `mine` that `theirs` has too: {job: tests in both}. A test that failed in both
    runs is a match in any job and step. Otherwise the job must be the same one. Where both sides
    name tests it is not a match, unless a shared one could have been cut (may_hide_shared). Else a
    failed step both name decides, and where either side names no steps the job name alone."""
    out = {}
    their_tests = set().union(*(f.tests for f in theirs.values()))
    for job, a in mine.items():
        both = a.tests & their_tests
        if both:
            out[job] = both
            continue
        b = theirs.get(job)
        if b is None:
            continue
        if a.tests and b.tests and not may_hide_shared(a.tests, b.tests):
            continue
        if a.steps and b.steps and not a.steps & b.steps:
            continue
        out[job] = set()
    return out


def code(text):
    """`text` safe inside a markdown code span: a backtick would end it, a newline split it."""
    return "`" + " ".join(str(text).replace("`", "'").split()) + "`"


def describe(job, tests):
    named = ", ".join(code(t) for t in sorted(tests))
    return code(job) + (f" ({named})" if named else "")


def matches(gh, mine, run):
    """What `mine` shares with a main run, or {} when the run is missing or green."""
    if not run or run["conclusion"] != "failure":
        return {}
    return shared(mine, failures(gh, run["id"]))


def main_red_issue(gh):
    try:
        issues = gh.get("issues?labels=main-red&state=open&per_page=100")
    except (KeyError, RuntimeError) as e:
        log(f"main-red issues: {e}")
        return None
    return next((i for i in issues if i["title"] == MAIN_RED_TITLE and "pull_request" not in i), None)


def sticky_body(found, issue):
    lines = [STICKY, "This PR's CI is red, and main was red the same way, so the failure may not be this PR's:", ""]
    for source, run, jobs in found:
        what = ", ".join(describe(j, t) for j, t in sorted(jobs.items()))
        lines.append(f"- {what}: red on main {source} ([run]({run['html_url']}))")
    if issue:
        lines += ["", f"Main's owner: #{issue['number']}."]
    lines += [
        "",
        f"A re-run tests the same base. When main is green again this branch gets a note to update; the `{LABEL}` "
        "label comes off then.",
    ]
    return "\n".join(lines)


def write_comment(gh, number, method, path, body):
    """Comment on a pull request. They are locked (lock-conversations.yml), and GitHub refuses a workflow's
    comment on a locked conversation, so it is unlocked for the moment that takes and locked again, whether
    or not the comment was taken."""
    lock = f"issues/{number}/lock"
    gh.write("DELETE", lock, {})
    try:
        return gh.write(method, path, {"body": body})
    finally:
        for wait in LOCK_WAITS:
            time.sleep(wait)
            try:
                if gh.write("PUT", lock, {}):
                    break
            except subprocess.TimeoutExpired as e:
                log(f"PUT {lock}: {e}")
        else:
            log(f"#{number} stays unlocked until the daily run of lock-conversations.yml")


def upsert_comment(gh, number, body, marker):
    """Update the PR's comment carrying `marker`, or add one. Returns what was done."""
    comments = gh.get_all(f"issues/{number}/comments?per_page={PER_PAGE}")
    mine = next((c for c in comments if marker in c.get("body", "")), None)
    if mine is None:
        return "commented" if write_comment(gh, number, "POST", f"issues/{number}/comments", body) else "comment failed"
    if mine["body"] == body:
        return "comment unchanged"
    done = write_comment(gh, number, "PATCH", f"issues/comments/{mine['id']}", body)
    return "comment updated" if done else "comment failed"


def ensure_label(gh):
    """Create the label when missing; GitHub answers 422 when it exists, which is the goal met."""
    labels = gh.get("labels?per_page=100")
    if not any(label["name"] == LABEL for label in labels):
        gh.write("POST", "labels", {"name": LABEL, "color": LABEL_COLOR, "description": LABEL_DESCRIPTION})


def labels_of(gh, number):
    return {label["name"] for label in gh.get(f"issues/{number}/labels?per_page=100")}


def unlabel(gh, number):
    return gh.write("DELETE", f"issues/{number}/labels/{LABEL}", {})


def pr_number(gh, run):
    for pr in run.get("pull_requests") or []:
        return pr["number"]
    # A fork's run lists none: ask for the pull requests the head commit belongs to.
    for pr in gh.get(f"commits/{run['head_sha']}/pulls"):
        if pr.get("state") == "open":
            return pr["number"]
    return None


def explain(gh, env):
    """One line saying what was decided."""
    run = gh.get(f"actions/runs/{env['RUN_ID']}")
    if run.get("event") != "pull_request" or run.get("conclusion") != "failure":
        return "skip: not a failed pull request run"
    number = pr_number(gh, run)
    if number is None:
        return "skip: no open pull request for this run"
    mine = failures(gh, run["id"])
    if not mine:
        return f"skip #{number}: no failed job to compare"
    main = Main(gh, env.get("WORKFLOW", "ci.yml"))
    merge_base = gh.get(f"compare/main...{run['head_sha']}")["merge_base_commit"]["sha"]
    found = []
    for source, main_run in (("at this PR's merge base", main.at(merge_base)), ("at main's head", main.now())):
        jobs = matches(gh, mine, main_run)
        if jobs and not any(r["id"] == main_run["id"] for _, r, _ in found):
            found.append((source, main_run, jobs))
    dry = env.get("DRY_RUN") == "1"
    if not found:
        if not dry and LABEL in labels_of(gh, number):
            unlabel(gh, number)
            return f"unrelated #{number}: label removed"
        return f"unrelated #{number}: red for another reason"
    why = "; ".join(f"{source}: " + ", ".join(describe(j, t) for j, t in sorted(jobs.items())) for source, _, jobs in found)
    if dry:
        return f"red-from-main #{number}: {why}"
    body = sticky_body(found, main_red_issue(gh))
    done = upsert_comment(gh, number, body, STICKY)
    ensure_label(gh)
    gh.write("POST", f"issues/{number}/labels", {"labels[]": LABEL})
    return f"red-from-main #{number}: {done}; {why}"


def contains(gh, sha, head):
    """True when the branch at `head` already has main's commit `sha`."""
    return gh.get(f"compare/{sha}...{head}")["merge_base_commit"]["sha"] == sha


def refresh(gh, env):
    """The decisions, one line each."""
    main = Main(gh, env.get("WORKFLOW", "ci.yml"))
    run_id = env.get("RUN_ID")
    this = next((r for r in main.runs if str(r["id"]) == str(run_id)), None) if run_id else main.now()
    if not this or this["conclusion"] != "success":
        return ["main is not green at that run: nothing to refresh"]
    green = this["head_sha"]
    marker = f"<!-- stale-base-refresh:{green} -->"
    prs = gh.get(f"issues?labels={LABEL}&state=open&sort=created&direction=asc&per_page=100")
    prs = [p for p in prs if "pull_request" in p]
    decisions = [f"capped at {MAX_PER_RUN} of {len(prs)}: the rest wait for the next green run"] if len(prs) > MAX_PER_RUN else []
    dry = env.get("DRY_RUN") == "1"
    for pr in prs[:MAX_PER_RUN]:
        n = pr["number"]
        head = gh.get(f"pulls/{n}")["head"]["sha"]
        if contains(gh, green, head):
            note = "already has the green commit"
        else:
            body = f"{marker}\nMain is green again (`{green[:9]}`); update this branch to test the fixed base."
            note = "dry run" if dry else upsert_comment(gh, n, body, marker)
        if not dry:
            unlabel(gh, n)
        decisions.append(f"#{n}: {note}")
    return decisions


def main(argv):
    if len(argv) != 1 or argv[0] not in ("explain", "refresh"):
        print(__doc__, file=sys.stderr)
        return 2
    env = dict(os.environ)
    gh = GitHub(env["REPO"], env.get("STALE_BASE_FIXTURES"))
    if argv[0] == "explain":
        print(explain(gh, env))
    else:
        for line in refresh(gh, env):
            print(line)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
