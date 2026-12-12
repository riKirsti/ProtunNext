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
