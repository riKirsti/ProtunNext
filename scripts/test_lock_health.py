from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

import lock_health as health


class LockHealth(unittest.TestCase):
    def test_registry_yank_and_missing_cache(self):
        lock = {"package": [{"source": health.CRATES, "name": "demo", "version": "1.0.0"},
                            {"name": "path-only"}]}
        with TemporaryDirectory() as folder:
            index = Path(folder)
            path = index / "index.crates.io-example/.cache/de/mo/demo"
            path.parent.mkdir(parents=True)
            with self.assertRaises(ValueError):
                health.yanked(lock, index)
            data = b'header\0{"name":"demo","vers":"1.0.0","yanked":true}\0'
            path.write_bytes(data)
            self.assertEqual(health.yanked(lock, index), ["demo@1.0.0"])
            path.write_bytes(data.replace(b"true", b"false"))
            self.assertEqual(health.yanked(lock, index), [])

    def test_advisories_keep_all_owners_and_versions(self):
        rows = [dict(advisory=dict(id="RUSTSEC-2025-0001"), package=dict(name="demo", version=v))
                for v in ("1.0.0", "2.0.0")]
        report = dict(vulnerabilities=dict(count=2, list=rows))
        issues = health.findings({"core": report, "adapter": report})
        self.assertEqual(len(issues), 1)
        self.assertEqual(len(issues["RUSTSEC-2025-0001"]), 4)
        report["vulnerabilities"]["count"] = 3
        with self.assertRaises(ValueError):
            health.findings({"core": report})

    def test_refresh_requires_reduced_exposure_without_new_advisories(self):
        older = ("a", "demo", "1.0.0")
        newer = ("a", "demo", "2.0.0")
        self.assertTrue(health.improvement({older, newer}, {older}))
        self.assertFalse(health.improvement({older}, {newer}))
        with self.assertRaises(ValueError):
            health.improvement({older, newer}, {("b", "demo", "2.0.1")})
