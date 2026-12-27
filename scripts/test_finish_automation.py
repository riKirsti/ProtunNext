"""Exercise unattended release gates without mutating a GitHub repository."""

import importlib.util
import io
import subprocess
import json
from contextlib import chdir
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("finish", Path(__file__).with_name("finish-automation.py"))
finish = importlib.util.module_from_spec(spec)
spec.loader.exec_module(finish)


class Autocomplete(unittest.TestCase):
    def test_refresh_excludes_main_changes_from_progress(self):
        with TemporaryDirectory() as folder, chdir(folder):
            def git(*args):
                return subprocess.check_output(
                    ["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.com",
                     "-c", "commit.gpgsign=false", *args], text=True).strip()

            git("init", "-q")

            def commit(name):
                Path(name).write_bytes(b"fixture")
                git("add", name)
                git("commit", "-qm", name)
                return git("rev-parse", "HEAD")

            root = commit("root")
            old = commit("draft")
            git("checkout", "-q", "--detach", root)
            base = commit("main")
            git("checkout", "-q", "--detach", old)
            git("merge", "-q", "--no-edit", base)
            head = git("rev-parse", "HEAD")
            start = finish.round_baseline(base, old, head)
            self.assertEqual(finish.upstream_coverage.changes(start, head), set())
            updated = commit("new")
            self.assertEqual(finish.upstream_coverage.changes(start, updated), {"new"})
            with self.assertRaises(ValueError):
                finish.round_baseline(base, old, updated)

    def test_only_current_main_push_can_retry(self):
        head = "a" * 40
        run = dict(id=42, head_sha=head, event="push", head_branch="main",
                   status="completed", run_attempt=1)
        with (patch.dict(finish.os.environ, GITHUB_EVENT_PATH="event"),
              patch("builtins.open", return_value=io.StringIO(json.dumps({"workflow_run": run}))),
              patch.object(finish, "main_sha", return_value=head),
              patch.object(finish, "unassigned_checks", return_value=True),
              patch.object(finish, "api", return_value=run) as api):
            finish.pr_verification()
            api.assert_called_with("actions/runs/42/rerun-failed-jobs", {}, "POST")

    def test_unassigned_retries_use_current_attempt_and_stop_after_three(self):
        run = dict(path=".github/workflows/ci.yml", conclusion="failure", run_attempt=3)
        page = dict(total_count=1, jobs=[dict(conclusion="cancelled", runner_id=0, steps=[])])
        with patch.object(finish, "api", return_value=page) as api:
            self.assertTrue(finish.unassigned_checks(9, run))
            api.assert_called_once_with("actions/runs/9/attempts/3/jobs?per_page=100")
            self.assertFalse(finish.unassigned_checks(9, dict(run, run_attempt=4)))
            self.assertFalse(finish.unassigned_checks(9, dict(run, conclusion="cancelled")))

    def test_dependency_queue_requires_existing_bot_admission(self):
        repo = dict(full_name="example/library")
        pr = dict(state="open", draft=False, user=dict(id=49699333), base=dict(ref="main", repo=repo),
                  head=dict(ref="dependabot/github_actions/actions-123", repo=repo),
                  auto_merge=dict(enabled_by=dict(id=41898282), merge_method="squash"))
        self.assertTrue(finish.queued_dependency(pr, repo["full_name"]))
        for change in (dict(auto_merge=None), dict(user=dict(id=1)), dict(draft=True),
                       dict(head=dict(pr["head"], repo=None)), dict(head=dict(pr["head"], ref="main"))):
            self.assertFalse(finish.queued_dependency(dict(pr, **change), repo["full_name"]))

    def test_resume_only_new_progress_on_first_attempt_with_bounded_depth(self):
        base, head = "a" * 40, "b" * 40
        env = {"GITHUB_SHA": base, "PUBLISHED_HEAD": head, "GITHUB_RUN_ATTEMPT": "1",
               "RESUME_ROUND": "0", "PRIOR_HEAD": ""}
        with (TemporaryDirectory() as folder, patch.dict(finish.os.environ, env),
              patch.object(finish, "git", return_value=base),
              patch.object(finish.upstream_coverage, "advanced", return_value=False) as advanced):
            out = Path(folder, "output")
            finish.os.environ["GITHUB_OUTPUT"] = str(out)
            finish.resume({}, base, head)
            self.assertFalse(out.exists())
            advanced.return_value = True
            self.assertEqual(finish.resume({}, base, head), "IN_PROGRESS")
            for key, value in (("GITHUB_SHA", head), ("PUBLISHED_HEAD", base),
                               ("GITHUB_RUN_ATTEMPT", "2"), ("RESUME_ROUND", "2")):
                with patch.dict(finish.os.environ, {key: value}):
                    finish.resume({}, base, head, ready=True)
            self.assertEqual(out.read_text().splitlines(), [f"resume={head}"])
            finish.resume({}, base, head, ready=True)
            self.assertEqual(len(out.read_text().splitlines()), 2)

    def test_reusable_rounds_have_no_recursive_dispatch(self):
        workflow = Path(__file__).resolve().parents[1] / ".github/workflows"
        entry = (workflow / "upstream.yml").read_text(encoding="utf-8")
        self.assertEqual(entry.count("uses: ./.github/workflows/upstream-round.yml"), 3)
        self.assertEqual(entry.count("outputs.resume != ''"), 2)
        self.assertNotIn('dispatch("upstream.yml"', Path(finish.__file__).read_text(encoding="utf-8"))
        with patch.object(finish, "release_main"), patch.object(finish, "dispatch") as dispatch:
            self.assertEqual(finish.finish_upstream(None), "NO_UPDATE")
            dispatch.assert_not_called()

    def test_transport_and_redaction(self):
        with (patch.dict(finish.os.environ, GITHUB_REPOSITORY="owner/repo", GH_TOKEN="test"),
              patch.object(finish, "urlopen") as send, patch.object(finish.time, "sleep")):
            send.side_effect = [TimeoutError(), io.BytesIO(b"{}"), io.BytesIO(b'{"workflow_run_id":9}')]
            self.assertEqual(finish.api("test"), {})
            self.assertEqual(finish.dispatch("release.yml", "main", {"publish": True}), 9)
            self.assertEqual(json.loads(send.call_args.args[0].data), {"ref": "main", "inputs": {"publish": "true"}})
            send.side_effect = finish.HTTPError("", 422, "", {}, io.BytesIO(b"unexpected inputs: confidential"))
            with self.assertRaisesRegex(RuntimeError, "422.*inputs") as failure:
                finish.dispatch("release.yml", "main")
            self.assertNotIn("confidential", str(failure.exception))
            self.assertEqual(send.call_count, 4)

    def test_wrong_release_tag_and_draft_block_publication(self):
        item = dict(tag_name="v1", draft=True, prerelease=False)
        with patch.object(finish, "api", return_value={"object": {"type": "commit", "sha": "a"*40}}):
            for draft in (True, False):
                with self.assertRaises(RuntimeError):
                    finish.verify_release(dict(item, draft=draft), {"tag": "v1"}, "b"*40, exact=True)

    def test_only_same_repository_bot_branches_are_eligible(self):
        repo = {"full_name": "owner/repo"}
        record = {"state": "open", "user": {"login": "github-actions[bot]"},
                  "base": {"ref": "main", "repo": repo},
                  "head": {"ref": "upstream/v99.1.2-" + "a" * 40, "sha": "b" * 40, "repo": repo}}
        with patch.dict(finish.os.environ, {"GITHUB_REPOSITORY": "owner/repo"}):
            self.assertTrue(finish.owned(record, finish.UPSTREAM_BRANCH))
            self.assertFalse(finish.owned({**record, "user": {"login": "someone"}},
                                          finish.UPSTREAM_BRANCH))
            record["head"]["repo"] = {"full_name": "someone/repo"}
            self.assertFalse(finish.owned(record, finish.UPSTREAM_BRANCH))

    def test_dispatched_check_rejects_wrong_identity_and_failed_result(self):
        sha = "a" * 40
        run = {"head_sha": sha, "head_branch": "main", "event": "workflow_dispatch",
               "status": "completed", "conclusion": "success"}
        for api_run, error in [({**run, "head_sha": "b" * 40}, "expected branch and commit"),
                               ({**run, "conclusion": "failure"}, "concluded failure")]:
            with (patch.object(finish, "api", return_value=api_run),
                  self.assertRaisesRegex(RuntimeError, error)):
                finish.wait_for_runs([1], "main", sha)
        with patch.object(finish, "api", return_value=run):
            finish.wait_for_runs([1], "main", sha)

    def test_retry_unassigned_checks_and_wait_for_new_attempt(self):
        run = dict(head_sha="a" * 40, head_branch="main", event="workflow_dispatch",
                   path=".github/workflows/ci.yml", status="completed", conclusion="failure", run_attempt=1)
        job = dict(conclusion="cancelled", runner_id=0, steps=[])
        page = dict(total_count=1, jobs=[job])
        for result in ("success", "failure"):
            final = dict(run, run_attempt=2, conclusion=result)
            with (patch.object(finish, "api", side_effect=[run, page, None, run, final, dict(total_count=1, jobs=[dict(job, runner_id=1)])]) as api,
                  patch.object(finish.time, "sleep")):
                if result == "success":
                    finish.wait_for_runs([123], "main", run["head_sha"])
                else:
                    with self.assertRaises(finish.WorkflowFailed):
                        finish.wait_for_runs([123], "main", run["head_sha"])
                self.assertEqual(api.call_args_list[2].args, ("actions/runs/123/rerun-failed-jobs", {}, "POST"))
                self.assertEqual(api.call_count, 5 if result == "success" else 6)
        with patch.object(finish, "api", return_value=page) as api:
            self.assertFalse(finish.unassigned_checks(123, dict(run, path=".github/workflows/release.yml")))
            api.assert_not_called()
            page["jobs"].append(dict(job, runner_id=1, conclusion="failure"))
            page["total_count"] = 2
            self.assertFalse(finish.unassigned_checks(123, run))

    def test_exact_event_can_retry_an_unassigned_job_while_other_checks_run(self):
        repo = dict(id=1, owner={"login": "owner"})
        head = "a" * 40
        base = "b" * 40
        pr = dict(number=2, head=dict(sha=head, repo=repo), user=dict(login="user"), base=dict(repo=repo))
        event = dict(id=42, event="pull_request", head_sha=head, head_branch="fix", head_repository=repo)
        unsuccessful = dict(event, status="completed", conclusion="failure", pull_requests=[])
        with (TemporaryDirectory() as folder, patch.dict(finish.os.environ, GITHUB_EVENT_PATH=folder + "/event"),
              patch.object(finish, "open_pulls", return_value=[pr]),
              patch.object(finish, "main_sha", return_value=base),
              patch.object(finish, "verification_status") as status,
              patch.object(finish, "unassigned_checks", return_value=True),
              patch.object(finish, "api", side_effect=[dict(merge_base_commit=dict(sha=base)),
                  dict(workflow_runs=[]), dict(workflow_runs=[unsuccessful]), None]) as api):
            Path(folder, "event").write_text(json.dumps(dict(workflow_run=event)))
            finish.pr_verification()
            self.assertEqual(api.call_args.args, ("actions/runs/42/rerun-failed-jobs", {}, "POST"))
            self.assertEqual(status.call_args.args[:2], (head, "pending"))

    def test_existing_release_is_left_intact(self):
        with (patch.object(finish, "fetch", return_value="a" * 40),
              patch.object(finish, "release_identity", return_value={"tag": "v99.1.2"}),
              patch.object(finish, "api", return_value={"tag_name": "v99.1.2"}),
              patch.object(finish, "verify_release"),
              patch.object(finish, "check") as check, patch.object(finish, "dispatch") as dispatch):
            finish.release_main()
            check.assert_not_called()
            dispatch.assert_not_called()

    def test_failed_proposal_checks_leave_draft_and_main_untouched(self):
        head, base = "a" * 40, "b" * 40
        pr = {"number": 1, "head": {"ref": "upstream/v99.1.2-" + head, "sha": head}}
        with (patch.object(finish, "require_merge_rule"),
              patch.object(finish, "git", return_value=base),
              patch.object(finish, "fetch", return_value=head),
              patch.object(finish, "main_sha", return_value=base),
              patch.object(finish, "check", side_effect=finish.WorkflowFailed("rejected")),
              patch.object(finish, "verification_status") as status,
              patch.object(finish, "api") as api, patch.object(finish.subprocess, "run") as run):
            with self.assertRaises(finish.WorkflowFailed):
                finish.merge(pr, base, finish.UPSTREAM_BRANCH)
            api.assert_not_called()
            run.assert_not_called()
            self.assertEqual([call.args[:2] for call in status.call_args_list],
                             [(head, "pending"), (head, "failure")])

    def test_unprotected_or_loosely_protected_main_blocks_auto_merge(self):
        rule = {"type": "required_status_checks", "parameters": {
            "strict_required_status_checks_policy": True,
            "required_status_checks": [{"context": finish.MERGE_STATUS, "integration_id": finish.ACTIONS_APP}],
        }}
        with patch.object(finish, "api", return_value=[rule, {"type": "pull_request"}]):
            finish.require_merge_rule()
            rule["parameters"]["strict_required_status_checks_policy"] = False
            with self.assertRaisesRegex(RuntimeError, "strict GitHub Actions"):
                finish.require_merge_rule()

    def test_unreleased_main_is_checked_before_publishing(self):
        sha = "a" * 40
        expected = {"tag_name": "v99.1.2", "draft": False, "prerelease": False}
        with (patch.object(finish, "fetch", return_value=sha),
              patch.object(finish, "release_identity", return_value={"tag": "v99.1.2"}),
              patch.object(finish, "api", side_effect=[None, expected]),
              patch.object(finish, "verify_release"),
              patch.object(finish, "verify_release_coverage") as coverage,
              patch.object(finish, "check") as check, patch.object(finish, "main_sha", return_value=sha),
              patch.object(finish, "dispatch", return_value=12) as dispatch,
              patch.object(finish, "wait_for_runs") as wait):
            finish.release_main()
            coverage.assert_called_once_with(sha, {"tag": "v99.1.2"})
            check.assert_called_once_with("main", sha)
            dispatch.assert_called_once_with("release.yml", "main", {"publish": True})
            wait.assert_called_once_with([12], "main", sha)

    def test_incomplete_coverage_blocks_merge_even_when_versions_match(self):
        sha, base, old, new = "a" * 40, "b" * 40, "c" * 40, "d" * 40
        pr = {"number": 1, "head": {"ref": "upstream/v99.1.2-" + new, "sha": sha}}
        previous = {"tag": "v99.1.1", "commit": old}
        candidate = {"tag": "v99.1.2", "commit": new}
        with (patch.dict(finish.os.environ, {"GITHUB_REPOSITORY": "owner/repo"}),
              patch.object(finish, "release_main"),
              patch.object(finish, "open_pulls", return_value=[pr]),
              patch.object(finish, "owned", return_value=True),
              patch.object(finish, "fetch", side_effect=[base, sha]),
              patch.object(finish, "release_identity", side_effect=[candidate, previous, previous]),
              patch.object(finish, "git", return_value=base),
              patch.object(finish.upstream_coverage, "upstream_files", return_value={"src/change.rs"}),
              patch.object(finish.upstream_coverage, "problems", return_value=["missing"]),
              patch.object(finish, "merge") as merge):
            finish.finish_upstream({"base": old, **candidate})
            merge.assert_not_called()

    def test_independent_review_must_match_exact_candidate(self):
        sha, base, old, new = "a" * 40, "b" * 40, "c" * 40, "d" * 40
        pr = {"number": 1, "head": {"ref": "upstream/v99.1.2-" + new, "sha": sha}}
        previous = {"tag": "v99.1.1", "commit": old}
        candidate = {"tag": "v99.1.2", "commit": new}
        with (patch.dict(finish.os.environ, {"GITHUB_REPOSITORY": "owner/repo"}),
              patch.object(finish, "release_main"),
              patch.object(finish, "open_pulls", return_value=[pr]),
              patch.object(finish, "owned", return_value=True),
              patch.object(finish, "fetch", side_effect=[base, sha]),
              patch.object(finish, "release_identity", side_effect=[candidate, previous, previous]),
              patch.object(finish, "git", return_value=base),
              patch.object(finish.upstream_coverage, "upstream_files", return_value={"src/change.rs"}),
              patch.object(finish.upstream_coverage, "problems", return_value=[]),
              patch.object(finish, "merge") as merge):
            finish.os.environ["REVIEWED_HEAD"] = base
            finish.finish_upstream({"base": old, **candidate})
            merge.assert_not_called()
            finish.os.environ["REVIEWED_HEAD"] = sha
            finish.fetch.side_effect = [base, sha]
            finish.release_identity.side_effect = [candidate, previous, previous]
            finish.finish_upstream({"base": old, **candidate})
            merge.assert_called_once_with(pr, base, finish.UPSTREAM_BRANCH)

    def test_release_retry_finds_first_parent_adoption_after_later_mapping_edits(self):
        old, new = "a" * 40, "b" * 40
        record = {"from": old, "to": new}
        with TemporaryDirectory() as folder, chdir(folder):
            git = finish.git
            git("init", "-b", "main")
            git("config", "user.name", "Test Fixture")
            git("config", "user.email", "fixture@example.com")
            finish.INDEX.parent.mkdir(parents=True)
            finish.INDEX.write_text(old, encoding="utf-8")
            git("add", ".")
            git("commit", "-m", "Baseline")
            baseline = git("rev-parse", "HEAD")
            git("switch", "-c", "adoption")
            finish.INDEX.write_text(new, encoding="utf-8")
            git("commit", "-am", "Adopt")
            git("switch", "main")
            git("merge", "--no-ff", "adoption")
            merged = git("rev-parse", "HEAD")
            finish.INDEX.write_text(new + "\nupdated mapping", encoding="utf-8")
            git("commit", "-am", "Adjust mappings")
            with (patch.object(finish, "release_identity", return_value={"commit": old}),
                  patch.object(finish.upstream_coverage, "read_record", return_value=record),
                  patch.object(finish.upstream_coverage, "upstream_files", return_value={"src/change.rs"}),
                  patch.object(finish.upstream_coverage, "problems", return_value=[]) as check):
                finish.verify_release_coverage(git("rev-parse", "HEAD"), {"commit": new})
                check.assert_called_once_with(old, new, {"src/change.rs"}, baseline, merged)


if __name__ == "__main__":
    unittest.main()
