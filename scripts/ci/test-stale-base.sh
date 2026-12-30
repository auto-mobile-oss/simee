#!/usr/bin/env bash
# Tests for stale_base.py on saved API answers, no network: which failed jobs a pull request run
# shares with main (at its merge base and at main's head), that the comment is written once and
# updated in place, and what a green main does to the labeled pull requests.
#
#   bash scripts/ci/test-stale-base.sh
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)

python3 -I - "$here/stale_base.py" <<'PY'
import importlib.util
import sys
import unittest

path = sys.argv.pop(1)
spec = importlib.util.spec_from_file_location("stale_base", path)
sb = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sb)
sb.log = lambda line: None
sb.LOCK_WAITS = (0, 0, 0)

R = "o/r"
P = f"repos/{R}"
MAIN = [f"m{i}".ljust(40, "0") for i in range(10)]  # newest first
HEAD = "h1".ljust(40, "0")
EXPORT = "e2e export_works"


class Saved:
    def __init__(self):
        self.a = {f"{P}/commits?sha=main&per_page=100": [{"sha": s} for s in MAIN]}
        self.main_runs = []
        self.n = 1000

    def jobs(self, run_id, failed):
        jobs = [{"id": self.job([]), "name": "ci-ok", "conclusion": "failure" if failed else "success"}]
        for name, tests, *step in failed:
            steps = [{"name": step[0], "conclusion": "failure"}] if step else []
            jobs.append({"id": self.job(tests), "name": name, "conclusion": "failure", "steps": steps})
        jobs.append({"id": self.job([]), "name": "checks", "conclusion": "success"})
        self.a[f"{P}/actions/runs/{run_id}/jobs?per_page=100"] = {"jobs": jobs}

    def job(self, tests):
        self.n += 1
        self.a[f"{P}/check-runs/{self.n}/annotations?per_page=100"] = [
            {"title": "failed test", "message": t} for t in tests
        ]
        return self.n

    def main_run(self, run_id, at, conclusion, failed=()):
        self.main_runs.append(
            {"id": run_id, "head_sha": MAIN[at], "conclusion": conclusion, "html_url": f"https://x/runs/{run_id}"}
        )
        self.jobs(run_id, failed)

    def pr_run(self, failed, base=4, number=7, comments=(), labels=(), main_red_issue=True):
        self.a[f"{P}/actions/runs/9"] = {
            "id": 9, "event": "pull_request", "conclusion": "failure", "head_sha": HEAD,
            "pull_requests": [{"number": number}],
        }
        self.jobs(9, failed)
        self.a[f"{P}/compare/main...{HEAD}"] = {"merge_base_commit": {"sha": MAIN[base]}}
        self.a[f"{P}/issues/{number}/comments?per_page=100"] = list(comments)
        self.a[f"{P}/issues/{number}/labels?per_page=100"] = [{"name": n} for n in labels]
        self.a[f"{P}/labels?per_page=100"] = []
        self.a[f"{P}/issues?labels=main-red&state=open&per_page=100"] = (
            [{"number": 55, "title": sb.MAIN_RED_TITLE}] if main_red_issue else []
        )

    def github(self):
        self.a[f"{P}/actions/workflows/ci.yml/runs?branch=main&event=push&status=completed&per_page=100"] = {
            "workflow_runs": self.main_runs
        }
        gh = sb.GitHub(R)
        gh.saved = self.a
        return gh


def main_red_at_base():
    """Main red at m4 (the export test) and green at m0, the head."""
    s = Saved()
    s.main_run(100, 0, "success")
    s.main_run(101, 4, "failure", [("linux", [EXPORT])])
    s.main_run(102, 8, "success")
    return s


def explain(s):
    gh = s.github()
    return sb.explain(gh, {"RUN_ID": "9"}), gh.writes


class Explain(unittest.TestCase):
    def test_same_job_and_test_as_main_at_the_merge_base(self):
        s = main_red_at_base()
        s.pr_run([("linux", [EXPORT])])
        out, writes = explain(s)
        self.assertIn("red-from-main #7", out)
        kinds = [(m, p) for m, p, _ in writes]
        self.assertEqual(
            kinds,
            [("DELETE", "issues/7/lock"), ("POST", "issues/7/comments"), ("PUT", "issues/7/lock"),
             ("POST", "labels"), ("POST", "issues/7/labels")],
        )
        body = writes[1][2]["body"]
        self.assertIn(sb.STICKY, body)
        self.assertIn("https://x/runs/101", body)
        self.assertIn("#55", body)

    def test_same_job_when_neither_names_tests(self):
        s = Saved()
        s.main_run(101, 4, "failure", [("linux", [])])
        s.pr_run([("linux", [])])
        self.assertIn("red-from-main", explain(s)[0])

    def test_matrix_values_do_not_matter(self):
        s = Saved()
        s.main_run(101, 4, "failure", [("linux (a)", [])])
        s.pr_run([("linux (b)", [])])
        self.assertIn("red-from-main", explain(s)[0])

    def test_red_main_now_counts_when_the_base_was_green(self):
        s = Saved()
        s.main_run(100, 0, "failure", [("linux", [])])
        s.main_run(102, 5, "success")
        s.pr_run([("linux", [])], base=7)
        out, writes = explain(s)
        self.assertIn("at main's head", out)
        self.assertEqual(writes[1][1], "issues/7/comments")

    def test_same_test_in_another_job_and_step_is_mains(self):
        s = Saved()
        s.main_run(101, 4, "failure", [("linux-coverage", [EXPORT], "Test under coverage")])
        s.pr_run([("linux", [EXPORT], "Every workspace test (pull request)")])
        self.assertIn("red-from-main", explain(s)[0])

    def test_named_tests_with_none_shared_are_unrelated(self):
        s = Saved()
        s.main_run(101, 4, "failure", [("linux", [EXPORT], "Test")])
        s.pr_run([("linux", ["simee-core other::test"], "Test")])
        self.assertNotIn("red-from-main #7", explain(s)[0])

    def test_a_cut_list_of_tests_leaves_it_to_the_step(self):
        s = Saved()
        s.main_run(101, 4, "failure", [("linux", ["simee-z late"], "Test")])
        s.pr_run([("linux", [f"simee-a t{n}" for n in range(10)], "Test")])
        self.assertIn("red-from-main #7", explain(s)[0])

    def test_a_cut_list_that_would_name_mains_test_is_unrelated(self):
        s = Saved()
        s.main_run(101, 4, "failure", [("linux", ["simee-a early"], "Test")])
        s.pr_run([("linux", [f"simee-b t{n}" for n in range(10)], "Test")])
        self.assertNotIn("red-from-main #7", explain(s)[0])

    def test_different_job_is_unrelated(self):
        s = main_red_at_base()
        s.pr_run([("lint-test", [])])
        out, writes = explain(s)
        self.assertIn("unrelated", out)
        self.assertEqual(writes, [])

    def test_same_job_with_different_tests_is_unrelated(self):
        s = main_red_at_base()
        s.pr_run([("linux", ["other test"])])
        out, writes = explain(s)
        self.assertIn("unrelated", out)
        self.assertEqual(writes, [])

    def test_same_job_failing_in_another_step_is_unrelated(self):
        s = Saved()
        s.main_run(101, 4, "failure", [("linux", [EXPORT], "cargo nextest run")])
        s.pr_run([("linux", [], "cargo clippy")])
        out, writes = explain(s)
        self.assertIn("unrelated", out)
        self.assertEqual(writes, [])

    def test_same_job_and_step_matches(self):
        s = Saved()
        s.main_run(101, 4, "failure", [("linux", [EXPORT], "cargo nextest run")])
        s.pr_run([("linux", [], "cargo nextest run")])
        self.assertIn("red-from-main", explain(s)[0])

    def test_backticks_in_a_test_name_stay_in_the_code_span(self):
        s = main_red_at_base()
        s.pr_run([("linux", [EXPORT])])
        s.main_runs.clear()
        s.main_run(101, 4, "failure", [("linux", ["a`b @someone"])])
        s.pr_run([("linux", ["a`b @someone"])])
        body = explain(s)[1][1][2]["body"]
        self.assertIn("`a'b @someone`", body)
        self.assertEqual(sb.code("x`\ny"), "`x' y`")

    def test_no_main_run_is_unrelated(self):
        s = Saved()
        s.pr_run([("linux", [])])
        out, writes = explain(s)
        self.assertIn("unrelated", out)
        self.assertEqual(writes, [])

    def test_green_main_is_unrelated(self):
        s = Saved()
        s.main_run(100, 0, "success")
        s.pr_run([("linux", [])])
        self.assertIn("unrelated", explain(s)[0])

    def test_unrelated_red_loses_a_stale_label(self):
        s = main_red_at_base()
        s.pr_run([("lint-test", [])], labels=[sb.LABEL])
        out, writes = explain(s)
        self.assertIn("label removed", out)
        self.assertEqual([(m, p) for m, p, _ in writes], [("DELETE", f"issues/7/labels/{sb.LABEL}")])

    def test_comment_is_updated_in_place_never_duplicated(self):
        s = main_red_at_base()
        s.pr_run([("linux", [EXPORT])])
        first = explain(s)[1][1][2]["body"]
        s.pr_run([("linux", [EXPORT])], comments=[{"id": 31, "body": "old\n" + sb.STICKY}])
        out, writes = explain(s)
        self.assertIn("comment updated", out)
        self.assertEqual(writes[1][:2], ("PATCH", "issues/comments/31"))
        s.pr_run([("linux", [EXPORT])], comments=[{"id": 31, "body": first}])
        out, writes = explain(s)
        self.assertIn("comment unchanged", out)
        self.assertEqual([m for m, p, _ in writes if p.endswith(("comments", "lock"))], [])

    def test_locked_again_when_the_comment_fails(self):
        for failure in (False, RuntimeError("no answer")):
            tried = []

            class GitHub:
                def write(self, method, path, fields):
                    tried.append((method, path))
                    if method == "POST" and isinstance(failure, Exception):
                        raise failure
                    return method != "POST" and tried.count(("PUT", "issues/7/lock")) != 1

            try:
                self.assertFalse(sb.write_comment(GitHub(), 7, "POST", "issues/7/comments", "x"))
            except RuntimeError:
                self.assertIsInstance(failure, Exception)
            self.assertEqual(tried[2:], [("PUT", "issues/7/lock")] * 2, "tried again after a failed lock")

    def test_no_main_red_issue_is_fine(self):
        s = main_red_at_base()
        s.pr_run([("linux", [EXPORT])], main_red_issue=False)
        self.assertNotIn("#55", explain(s)[1][1][2]["body"])

    def test_dry_run_writes_nothing(self):
        s = main_red_at_base()
        s.pr_run([("linux", [EXPORT])])
        gh = s.github()
        sb.explain(gh, {"RUN_ID": "9", "DRY_RUN": "1"})
        self.assertEqual(gh.writes, [])

    def test_other_runs_are_skipped(self):
        s = main_red_at_base()
        s.pr_run([("linux", [])])
        s.a[f"{P}/actions/runs/9"]["event"] = "push"
        self.assertIn("skip", explain(s)[0])


class Pagination(unittest.TestCase):
    def test_history_runs_and_comments_are_read_past_the_first_page(self):
        s = Saved()
        old = [f"o{i}".ljust(40, "0") for i in range(sb.PER_PAGE)]
        # main's head page is full, the merge base is on page 2
        page1 = [f"n{i}".ljust(40, "0") for i in range(sb.PER_PAGE)]
        s.a[f"{P}/commits?sha=main&per_page=100"] = [{"sha": c} for c in page1]
        s.a[f"{P}/commits?sha=main&per_page=100&page=2"] = [{"sha": c} for c in old[:3]]
        run = {"id": 200, "head_sha": old[1], "conclusion": "failure", "html_url": "https://x/runs/200"}
        s.jobs(200, [("linux", [])])
        s.a[f"{P}/actions/workflows/ci.yml/runs?branch=main&event=push&status=completed&per_page=100"] = {
            "workflow_runs": [dict(run, id=i, head_sha=page1[i], conclusion="cancelled") for i in range(sb.PER_PAGE)]
        }
        s.a[f"{P}/actions/workflows/ci.yml/runs?branch=main&event=push&status=completed&per_page=100&page=2"] = {
            "workflow_runs": [run]
        }
        s.pr_run([("linux", [])], base=0)
        s.a[f"{P}/compare/main...{HEAD}"] = {"merge_base_commit": {"sha": old[2]}}
        s.a[f"{P}/issues/7/comments?per_page=100"] = [{"id": i, "body": "x"} for i in range(sb.PER_PAGE)]
        s.a[f"{P}/issues/7/comments?per_page=100&page=2"] = [{"id": 500, "body": sb.STICKY}]
        gh = sb.GitHub(R)
        gh.saved = s.a
        out = sb.explain(gh, {"RUN_ID": "9"})
        self.assertIn("at this PR's merge base", out)
        self.assertIn("comment updated", out)
        self.assertEqual(gh.writes[1][:2], ("PATCH", "issues/comments/500"))


class Refresh(unittest.TestCase):
    def setup(self, prs, contained=()):
        s = Saved()
        s.main_run(100, 0, "success")
        s.main_run(101, 4, "failure", [("linux", [])])
        s.a[f"{P}/issues?labels={sb.LABEL}&state=open&sort=created&direction=asc&per_page=100"] = [
            {"number": n, "pull_request": {}} for n in prs
        ]
        for n in prs:
            head = f"p{n}".ljust(40, "0")
            s.a[f"{P}/pulls/{n}"] = {"head": {"sha": head}}
            s.a[f"{P}/compare/{MAIN[0]}...{head}"] = {
                "merge_base_commit": {"sha": MAIN[0] if n in contained else MAIN[5]}
            }
            s.a[f"{P}/issues/{n}/comments?per_page=100"] = []
        return s

    def run_refresh(self, s, **env):
        gh = s.github()
        return sb.refresh(gh, dict(env)), gh.writes

    def test_labeled_prs_are_told_in_order_and_unlabeled(self):
        out, writes = self.run_refresh(self.setup([3, 5]))
        self.assertEqual(out, ["#3: commented", "#5: commented"])
        self.assertEqual(
            [(m, p) for m, p, _ in writes],
            [w for n in (3, 5) for w in (
                ("DELETE", f"issues/{n}/lock"), ("POST", f"issues/{n}/comments"), ("PUT", f"issues/{n}/lock"),
                ("DELETE", f"issues/{n}/labels/{sb.LABEL}"))],
        )
        self.assertIn("main is green again".lower(), writes[1][2]["body"].lower())

    def test_pr_that_already_has_the_green_commit_is_not_told(self):
        out, writes = self.run_refresh(self.setup([3], contained=[3]))
        self.assertEqual(out, ["#3: already has the green commit"])
        self.assertEqual([m for m, _, _ in writes], ["DELETE"])

    def test_capped_per_run(self):
        prs = list(range(1, sb.MAX_PER_RUN + 4))
        out, writes = self.run_refresh(self.setup(prs))
        self.assertIn("capped", out[0])
        self.assertEqual(len([w for w in writes if w[0] == "POST"]), sb.MAX_PER_RUN)

    def test_told_once_per_green_commit(self):
        s = self.setup([3])
        marker = f"<!-- stale-base-refresh:{MAIN[0]} -->"
        s.a[f"{P}/issues/3/comments?per_page=100"] = [
            {"id": 1, "body": f"{marker}\nMain is green again (`{MAIN[0][:9]}`); update this branch to test the fixed base."}
        ]
        out, writes = self.run_refresh(s)
        self.assertEqual(out, ["#3: comment unchanged"])
        self.assertEqual([m for m, _, _ in writes], ["DELETE"])

    def test_red_main_refreshes_nothing(self):
        s = self.setup([3])
        s.main_runs[0]["conclusion"] = "failure"
        out, writes = self.run_refresh(s, RUN_ID="100")
        self.assertIn("not green", out[0])
        self.assertEqual(writes, [])

    def test_dry_run_writes_nothing(self):
        out, writes = self.run_refresh(self.setup([3]), DRY_RUN="1")
        self.assertEqual(writes, [])


class Matching(unittest.TestCase):
    def test_shared(self):
        F = sb.Failure
        self.assertEqual(sb.shared({"a": F((), {"t"})}, {"a": F((), {"t", "u"})}), {"a": {"t"}})
        self.assertEqual(sb.shared({"a": F((), {"t"})}, {"a": F((), {"u"})}), {})
        self.assertEqual(sb.shared({"a": F()}, {"a": F((), {"u"})}), {"a": set()})
        self.assertEqual(sb.shared({"a": F()}, {"b": F()}), {})
        self.assertEqual(sb.shared({"a": F({"clippy"})}, {"a": F({"test"})}), {})
        self.assertEqual(sb.shared({"a": F({"test"})}, {"a": F({"test"})}), {"a": set()})


unittest.main(verbosity=1)
PY
