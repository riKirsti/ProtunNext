import hashlib
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

import evaluation_metrics as metrics
import history_eval as history


class HistoryTests(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def test_archive_integrity(self):
        data = self.root / "data"
        data.write_bytes(b"known")
        index = self.root / "SHA256SUMS"
        index.write_bytes((hashlib.sha256(data.read_bytes()).hexdigest() + "  data\n").encode())
        digest = hashlib.sha256(index.read_bytes()).hexdigest()
        history.verify(self.root, digest)
        with self.assertRaises(ValueError):
            history.verify(self.root, "wrong")
        extra = self.root / "extra"
        extra.touch()
        with self.assertRaises(ValueError):
            history.verify(self.root, digest)
        extra.unlink()
        data.write_bytes(b"other")
        with self.assertRaises(ValueError):
            history.verify(self.root, digest)

    def test_inventory_is_exact(self):
        row = {"path": "a", "status": "ported"}
        record = {"from": history.PREVIOUS, "to": history.UPSTREAM, "files": [row, row]}
        for expected in [{"a"}, {"a", "b"}]:
            with self.assertRaises(ValueError):
                history.dispositions(record, expected)

    def test_platform_results_cannot_mask_each_other(self):
        run = {"id": history.EVIDENCE, "head_sha": history.CANDIDATE, "conclusion": "success"}
        meta = self.root / "run.json"
        meta.write_text(json.dumps(run))
        record = {"files": [{"tests": ["android/src/test/Check.kt::ok", "tests/a.rs::ok"]}]}
        for name in history.PLATFORMS:
            folder = self.root / ("passed-" + name)
            folder.mkdir()
            target = "Check.kt" if name == "android" else "tests/a.rs"
            (folder / (name + ".json")).write_text(json.dumps([[target, "ok"]]))
        self.assertEqual(set(history.evidence(self.root, record)), history.PLATFORMS)
        meta.write_text(json.dumps(dict(run, head_sha="other")))
        with self.assertRaises(ValueError):
            history.evidence(self.root, record)
        meta.write_text(json.dumps(run))
        for rows in [[], [["tests/a.rs", "different"]], [["tests/a.rs"]]]:
            (self.root / "passed-macos-26/macos-26.json").write_text(json.dumps(rows))
            with self.assertRaises(ValueError):
                history.evidence(self.root, record)

    def test_retry_preserves_original_job_interval(self):
        start, middle, end = [f"2026-01-01T00:00:0{i}Z" for i in (0, 3, 8)]
        job = dict(attempt=1, head_sha="a", name="test", conclusion="success",
                   created_at=start, started_at=middle, completed_at=end, assigned=True, steps=4)
        run = dict(head_sha="a", run_attempt=2, conclusion="success", status="completed",
                   created_at=start, updated_at=end, jobs=[
                       job, dict(job, attempt=2, created_at=end),
                       dict(job, name="other", assigned=False, steps=0, conclusion="cancelled")])
        report = metrics.timing(run)
        self.assertEqual(report["execution_seconds"], 5)
        self.assertEqual(report["queue_seconds"], 3)
        self.assertEqual(report["unassigned_seconds"], 8)
        self.assertEqual(report["inherited_jobs"], 1)
        with self.assertRaises(ValueError):
            metrics.timing(dict(run, head_sha="b"))
        with self.assertRaises(ValueError):
            metrics.timing(dict(run, created_at=end, updated_at=start))

    def test_unknown_cost_is_not_zero(self):
        kind = "Session export USD estimate"
        job = dict(stage="propose", job=1, estimates=[[kind, "0.1"], [kind, "0.2"]])
        report = metrics.estimates([job, dict(stage="review", job=2, estimates=[])])
        self.assertEqual(report["observed_usd_by_source"], {kind: "0.3"})
        self.assertEqual(report["jobs_without_estimate"], 1)
        self.assertIsNone(report["billed_usd"])
        for rows in [[job, job], [dict(job, estimates=[[kind, "NaN"]])]]:
            with self.assertRaises(ValueError):
                metrics.estimates(rows)
