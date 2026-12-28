"""Offline checks for batching, restart, throttling and scheduled health."""

import datetime as dt
import io
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
from urllib.error import HTTPError

import model_policy as policy
import review_upstream as review
import upstream_health as health


def rows(count):
    return [{"path": f"{i:05}.rs", "status": "ported", "evidence": [f"{i:05}.rs"]}
            for i in range(count)]


def packet(update, base, head, subset):
    return json.dumps([row["path"] for row in subset])


def verdict(payload):
    return json.dumps([[i, "omitted" if path == "00192.rs" else "ok"]
                       for i, path in enumerate(json.loads(payload))])


class Recovery(unittest.TestCase):
    def test_usage_summary_excludes_untrusted_text_and_unknown_charges(self):
        with TemporaryDirectory() as folder:
            path = Path(folder, "summary")
            with patch.dict(policy.os.environ, GITHUB_STEP_SUMMARY=str(path)):
                policy.record_usage(policy.WRITER, {"input": 8, "output": "private", "text": 9},
                                    None, source="session")
            summary = path.read_text()
            self.assertIn("unavailable", summary)
            self.assertIn('"input": 8', summary)
            self.assertNotIn("private", summary)
            self.assertNotIn("text", summary)

    def test_qualified_writer_selection(self):
        def row(model):
            return dict(id=model, owned_by="opencode", cost={"text": {
                "input": {"price": 1}, "output": {"price": 2}}})
        available = [row(policy.WRITER), row(policy.ALTERNATE)]
        self.assertEqual(policy.writer_for(0, available), policy.ALTERNATE)
        self.assertEqual(policy.writer_for(1, available), policy.WRITER)
        self.assertEqual(policy.writer_for(0, available[:1]), policy.WRITER)
        with self.assertRaises(ValueError):
            policy.writer_for(0, [row("unqualified")])

    def test_catalog_refresh_does_not_reuse_expired_prices(self):
        with (patch.object(policy, "_snapshot", None),
              patch.object(policy.time, "monotonic", side_effect=[0, 299, 300, 301]),
              patch.object(policy, "urlopen", side_effect=[
                  io.BytesIO(b'{"data":[1]}'), io.BytesIO(b'{"data":[2]}')]) as read):
            self.assertEqual(policy.catalog(), [1])
            self.assertEqual(policy.catalog(), [1])
            self.assertEqual(policy.catalog(), [2])
            self.assertEqual(read.call_count, 2)

    def test_single_oversized_row_cannot_be_approved(self):
        with patch.object(review, "packet", return_value="x" * policy.MAX_REVIEW_BYTES):
            result = review.audit({}, "base", "head", rows(1), self.fail)
        self.assertEqual(result, [[0, "split-evidence"]])

    def test_later_page_cannot_be_lost(self):
        items = rows(409)
        items[11]["status"] = "unresolved"
        with patch.object(review, "packet", packet), patch.object(review, "fits_full", return_value=True):
            result = review.audit({"base": "a", "commit": "b"}, "old", "new", items, verdict)
        self.assertEqual(result, [[i, "pending" if i == 11 else "omitted" if i == 192 else "ok"]
                                  for i in range(len(items))])

    def test_interruption_preserves_other_completed_batches(self):
        update = {"base": "a", "commit": "b"}
        items = rows(32)

        def interrupt(payload):
            if "00000.rs" in payload:
                raise TimeoutError
            return verdict(payload)

        with (TemporaryDirectory() as temp, patch.object(review.coverage, "git", return_value=b""),
              patch.object(review, "packet", packet), patch.object(review, "fits_full", return_value=True)):
            state = Path(temp) / "advice.json"
            with patch.object(review, "review", interrupt), self.assertRaises(TimeoutError):
                review.incremental(update, "old", "new", items, {}, state)
            prior = json.loads(state.read_text())
            self.assertEqual(len(prior["results"]), 16)
            calls = []

            def retry(payload):
                calls.extend(json.loads(payload))
                return verdict(payload)

            with patch.object(review, "review", retry):
                result, _ = review.incremental(update, "old", "new", items, prior, state)
            self.assertEqual(sorted(calls), [r["path"] for r in items[:8] + items[24:]])
            self.assertEqual(len(result), 32)

    def test_retry_only_explicit_short_throttles(self):
        throttle = HTTPError("fixture", 429, "limited", {"Retry-After": "2"}, None)
        with (patch.object(review.time, "sleep") as sleep,
              patch.object(review, "urlopen", side_effect=[throttle, io.BytesIO(b"{}")])):
            self.assertEqual(review.submit(None), {})
            sleep.assert_called_once_with(2)
        for error in (TimeoutError(), HTTPError("fixture", 503, "unavailable", {}, None),
                      HTTPError("fixture", 429, "limited", {"Retry-After": "600"}, None)):
            with patch.object(review, "urlopen", side_effect=error) as call, self.assertRaises(OSError):
                review.submit(None)
            call.assert_called_once()

    def test_control_effort_never_qualifies_production_or_final_review(self):
        for model, control in ((policy.REVIEWER, False), (policy.FINAL, True)):
            with self.assertRaises(ValueError):
                policy.preflight(model, request=review.request_bytes("test", model, effort="low"),
                                 control=control)

    def test_downstream_matches_version_revision_and_source(self):
        recipe = "PKG_VERSION:=1.0.0\nPKG_RELEASE:=2\nPKG_SOURCE_COMMIT:=abc\n"
        tree = [dict(name="protun-openwrt-1.0.0-r2.apk", type="file", size=3)]
        self.assertTrue(health.consumer_ready(recipe, "v1.0.0", "abc", tree))
        self.assertFalse(health.consumer_ready(recipe, "v1.0.0", "def", tree))
        self.assertFalse(health.consumer_ready(recipe, "v1.0.0", "abc", []))

    def test_disabled_stale_failed_missing_and_lagging(self):
        now = dt.datetime.now(dt.timezone.utc)
        old = (now - dt.timedelta(days=16)).isoformat()
        run = dict(event="schedule", created_at=now.isoformat(), status="completed", conclusion="success")
        release = dict(tag_name="v1.0.0", published_at=old, draft=False, prerelease=False)
        adapter = "PKG_VERSION:=1.0.0\n"
        args = [now, {"state": "active"}, [run], [], release, "v1.0.0", adapter]
        self.assertEqual(list(health.inspect(*args)), [])
        args[2].insert(0, dict(run, event="workflow_dispatch"))
        args[1]["state"] = "disabled"
        run.update(created_at=old, conclusion="failure")
        args[3].append(dict(number=1, head={"ref": "upstream/test"},
                            user={"login": "github-actions[bot]"}, created_at=old, updated_at=now.isoformat()))
        args[4] = None
        self.assertEqual(len(list(health.inspect(*args))), 5)
        args[4] = release
        args[-1] = ""
        self.assertTrue(any("OpenWrt" in msg for msg in health.inspect(*args)))
