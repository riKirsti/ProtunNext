import datetime as dt
import importlib.util
import json
from pathlib import Path
import unittest
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location("upstream", Path(__file__).with_name("check-upstream.py"))
upstream = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(upstream)

NOW = dt.datetime(2026, 12, 2, 12, tzinfo=dt.timezone.utc)
BOT = {"login": "github-actions[bot]"}
ADOPTED = json.loads(Path("tests/fixtures/compatibility.json").read_text(encoding="utf-8"))["upstream"]["tag"]
MAJOR, MINOR, PATCH = upstream.version(ADOPTED)
NEXT = f"v{MAJOR}.{MINOR}.{PATCH + 1}"


class FakeGitHub:
    def __init__(self, tag=NEXT):
        self.tag = tag
        self.issues = []
        self.calls = []

    def __call__(self, path, token, data=None, method=None):
        self.calls.append((path, data, method))
        if "/releases?" in path:
            return [{"tag_name": self.tag, "draft": False, "prerelease": False}]
        if "/git/ref/tags/" in path:
            return {"object": {"type": "tag", "sha": "a" * 40}}
        if "/git/tags/" in path:
            return {"object": {"type": "commit", "sha": "b" * 40}}
        if "?state=all" in path:
            return list(self.issues)
        if method == "PATCH":
            issue = self.issues[int(path.split("/")[-1]) - 1]
            issue.update(data)
            return issue
        issue = {"number": len(self.issues) + 1, "state": "open",
                 "user": BOT, **data}
        self.issues.append(issue)
        return issue


class UpstreamMonitor(unittest.TestCase):
    def test_multiple_pages_queue_oldest_first_and_skip_unstable(self):
        api = FakeGitHub()
        later = f"v{MAJOR}.{MINOR}.{PATCH + 2}"
        stable = {"tag_name": later, "draft": False, "prerelease": False}

        def pages(path, token, *args):
            if "/releases?" in path and path.endswith("page=1"):
                return [stable, dict(stable, tag_name="preview", prerelease=True)] + [
                    dict(stable, tag_name="draft", draft=True)] * 98
            if path.endswith("/tags/" + later):
                return {"object": {"type": "commit", "sha": "d" * 40}}
            return api(path, token, *args)

        update = upstream.check("test/repo", "fixture", NOW, call=pages)
        self.assertEqual(update["tag"], NEXT)
        self.assertEqual(len(api.issues), 3)
        api.issues[0]["state"] = "closed"
        self.assertEqual(upstream.check("test/repo", "fixture", NOW, call=pages)["tag"], later)
        self.assertEqual(len(api.issues), 3)

    def test_resume_is_read_only_and_bound_to_exact_draft(self):
        api = FakeGitHub()
        update = upstream.check("test/repo", "fixture", NOW, call=api)
        head = "f" * 40

        def read(path, token):
            if "/git/ref/heads/" in path:
                return {"object": {"sha": head}}
            self.assertIn("?state=all", path)
            return api(path, token)

        with patch.dict(upstream.os.environ, {"RESUME_HEAD": head}):
            self.assertEqual(upstream.check("test/repo", "fixture", NOW, call=read),
                             {**update, "resume": head})
            self.assertIsNone(upstream.check("test/repo", "fixture", NOW, dry_run=True, call=read))
            head = "c" * 40
            self.assertIsNone(upstream.check("test/repo", "fixture", NOW, call=read))

    def test_sunday_checks_after_recent_manual_check(self):
        api = FakeGitHub(ADOPTED)
        saturday = dt.datetime(2026, 11, 28, 12, tzinfo=dt.timezone.utc)
        upstream.check("test/repo", "fixture", saturday, call=api)
        self.assertEqual(api.issues[0]["state"], "closed")
        api.calls.clear()
        upstream.check("test/repo", "fixture", saturday + dt.timedelta(days=1), call=api)
        self.assertTrue(any("/releases?" in path for path, _, _ in api.calls))
        self.assertEqual(len(api.issues), 1)

    def test_dry_run_then_annotated_release_and_idempotent_issue_creation(self):
        api = FakeGitHub()
        upstream.check("test/repo", "fixture", NOW, dry_run=True, call=api)
        self.assertTrue(all(data is None for _, data, _ in api.calls))
        for _ in range(2):
            upstream.check("test/repo", "fixture", NOW, call=api)
        self.assertEqual(len(api.issues), 2)
        self.assertIn("b" * 40, api.issues[0]["body"])
        self.assertEqual(sum(path == "/repos/test/repo/issues" and data.get("title", "").startswith("Review ProtonVPN")
                             for path, data, _ in api.calls), 1)

    def test_invalid_release_does_not_advance_schedule(self):
        api = FakeGitHub(NEXT + "-rc.1")
        with self.assertRaises(ValueError):
            upstream.check("test/repo", "fixture", NOW, call=api)
        self.assertEqual(api.issues, [])

    def test_partial_update_remains_available_on_the_next_check(self):
        api = FakeGitHub()
        update = upstream.check("test/repo", "fixture", NOW, call=api)
        self.assertEqual(update["tag"], NEXT)
        self.assertEqual(update["commit"], "b" * 40)
        api.calls.clear()
        retry_day = NOW + dt.timedelta(days=7)
        self.assertEqual(upstream.check("test/repo", "fixture", retry_day, call=api), update)
        self.assertTrue(any("/releases?" in path for path, _, _ in api.calls))
        api.issues[0]["state"] = "closed"
        self.assertIsNone(upstream.check("test/repo", "fixture", retry_day, call=api))

    def test_pending_only_is_read_only_even_on_sunday(self):
        api = FakeGitHub()
        update = upstream.check("test/repo", "fixture", NOW, call=api)
        api.calls.clear()
        with patch.dict(upstream.os.environ, {"PENDING_ONLY": "true"}):
            self.assertEqual(upstream.check("test/repo", "fixture", NOW, call=api), update)
        self.assertEqual(len(api.calls), 1)
        self.assertIsNone(api.calls[0][1])

    def test_newer_release_does_not_displace_open_adoption(self):
        api = FakeGitHub()
        pending = upstream.check("test/repo", "fixture", NOW, call=api)
        issue = api.issues[0]
        newer = issue["body"].replace("b" * 40, "c" * 40).replace(NEXT, f"v{MAJOR}.{MINOR}.{PATCH + 2}")
        issues = [dict(issue, body=newer, number=3), issue]
        self.assertEqual(upstream.pending_update(issues, {"tag": ADOPTED, "commit": pending["base"]}), pending)
