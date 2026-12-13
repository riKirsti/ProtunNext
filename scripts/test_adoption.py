"""Regression controls for progressive review and executed evidence."""
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import adoption_results as execution
import review_upstream as review
import upstream_coverage as coverage


class BehaviorTests(unittest.TestCase):
    def test_obligations_use_new_lines_and_source_names(self):
        diff = b"@@ -0,0 +2,2 @@\n+#[test_log::test]\n+fn checks() {}\n"
        with patch.object(coverage, "git", side_effect=[diff, b"\n#[test_log::test]\nfn checks() {}\n"]):
            result = coverage.added_tests("old", "new", ("a.rs",))
        self.assertEqual(result, {"a.rs": {"L2": "checks"}})

    def test_blanket_exclusion_or_unlinked_test_does_not_pass(self):
        required = {"a.rs": {"L2": "one", "L6": "two"}}
        row = {"path": "a.rs", "status": "not-applicable", "tests": ["tests/a.rs::one"]}
        def errors():
            return list(coverage.behavior_issues([row], required))
        self.assertTrue(errors())
        row["behaviors"] = {key: {"reason": "Different engine", "exclusion": "engine"}
                            for key in required["a.rs"]}
        self.assertTrue(errors())
        row["behaviors"]["L2"] = {"reason": "First behavior is covered", "test": "tests/a.rs::one"}
        self.assertTrue(errors())
        row["status"] = "ported"
        self.assertFalse(errors())
        row["tests"] = []
        self.assertTrue(errors())

    def test_reuse_only_unchanged_evidence(self):
        update = {"base": "a", "commit": "b"}
        row = {"path": "a.rs", "status": "ported", "tests": ["tests/x.rs::check"]}
        with (patch.object(coverage, "git", return_value=b"100644 blob abc\ttests/x.rs\0") as git,
              patch.object(review, "audit", side_effect=[[[0, "test-gap"]], [], [[0, "ok"]]]) as audit):
            _, data = review.incremental(update, "base", "head", [row], {})
            prior = {"results": data}
            result, _ = review.incremental(update, "base", "head", [row], prior)
            self.assertEqual(result, [[0, "test-gap"]])
            self.assertEqual(audit.call_args.args[3], [])
            git.return_value = b"100644 blob def\ttests/x.rs\0"
            result, _ = review.incremental(update, "base", "next", [row], prior)
            self.assertEqual(result, [[0, "ok"]])
            self.assertEqual(audit.call_args.args[3], [row])

    def test_ignored_and_wrong_targets_do_not_count(self):
        passed = list(execution.rust_passes([" Running unittests src/lib.rs (target/lib)",
                                             "test api::tests::one ... ok", "test api::tests::two ... ignored",
                                             " Running tests/b.rs (target/b)", "test three ... ok"]))
        rows = [{"tests": ["src/api.rs::one", "src/api.rs::two", "tests/a.rs::three", "tests/b.rs::three"]}]
        self.assertEqual(execution.missing(rows, passed), ["src/api.rs::two", "tests/a.rs::three"])
        with TemporaryDirectory() as folder:
            xml = Path(folder) / "report.xml"
            xml.write_text('<testsuite><testcase classname="x.A" name="one"/><testcase classname="x.A" '
                           'name="two"><skipped/></testcase></testsuite>')
            self.assertEqual(list(execution.android_passes([xml])), [["A.kt", "one"]])
