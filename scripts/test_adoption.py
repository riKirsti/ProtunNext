"""Regression controls for progressive review and executed evidence."""
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import adoption_results as execution
import review_upstream as review
import upstream_coverage as coverage


class BehaviorTests(unittest.TestCase):
    def test_progress_needs_a_new_port_and_changed_source_and_test(self):
        row = {"path": "a.rs", "status": "ported", "evidence": ["src/a.rs"],
               "tests": ["tests/a.rs::case"]}
        data = {"from": "a", "to": "b", "files": [row]}
        update = {"base": "a", "commit": "b"}
        paths = {"src/a.rs", "tests/a.rs"}
        with (patch.object(coverage, "read_record", side_effect=lambda ref: data if ref == "next" else None),
              patch.object(coverage, "tracked", return_value=paths),
              patch.object(coverage, "git", return_value=b"#[test] fn case() {}") as git,
              patch.object(coverage, "changes", return_value=paths) as changes):
            self.assertTrue(coverage.advanced(update, "old", "next"))
            self.assertFalse(coverage.advanced(update, "next", "next"))
            git.return_value = b"fn case() {}"
            self.assertFalse(coverage.advanced(update, "old", "next"))
            for changed in ({"src/a.rs"}, {"tests/a.rs"}, coverage.METADATA):
                changes.return_value = changed
                self.assertFalse(coverage.advanced(update, "old", "next"))

    def test_regrouped_review_preserves_indices_and_full_diff_when_it_fits(self):
        rows = [{"status": "ported", "path": str(i), "evidence": [str(10-i)]} for i in range(11)]

        def reviewer(payload):
            body = json.loads(payload)
            self.assertEqual(body["candidate"], "whole")
            return json.dumps([[i, "omitted" if row["path"] == "1" else "ok"] for i, row in body["rows"]])

        with (patch.object(review, "candidate", return_value="whole"),
              patch.object(review, "tree_paths", return_value=set()),
              patch.object(coverage, "git", return_value=b"diff")):
            result = review.audit({"base": "u", "commit": "v"}, "base", "head", rows, reviewer)
            self.assertEqual(result, [[i, "omitted" if i == 1 else "ok"] for i in range(11)])

    def test_large_groups_keep_full_evidence_and_only_reduce_oversize_rows(self):
        rows = [{"path": "a.rs", "evidence": ["a.rs"]}, {"path": "b.rs", "evidence": ["b.rs"]}]
        with (patch.object(review, "candidate", return_value="x" * 230000),
              patch.object(review, "tree_paths", return_value={"a.rs", "b.rs"}),
              patch.object(review, "source", side_effect=lambda head, path: path),
              patch.object(coverage, "changes", return_value={"a.rs", "b.rs"}),
              patch.object(coverage, "git", return_value=b"review diff")):
            packet = review.packet({"base": "a", "commit": "b"}, "old", "new", rows)
            self.assertLess(len(review.request_bytes(packet)), review.model_policy.MAX_REVIEW_BYTES)
            data = json.loads(packet)
            self.assertEqual(data["candidate"], "review diff")
            self.assertEqual(data["evidence"], {"a.rs": "a.rs", "b.rs": "b.rs"})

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

    def test_colored_cargo_headers_keep_target_identity(self):
        lines = ["\x1b[1m\x1b[92m     Running\x1b[0m unittests src/lib.rs (target/lib)",
                 "test api::tests::one ... ok",
                 "\x1b[92m Running\x1b[0m tests\\probe.rs (target/probe.exe)",
                 "test two ... \x1b[32mok\x1b[0m", "test three ... ignored"]
        self.assertEqual(list(execution.rust_passes(lines)),
                         [["src/lib.rs", "api::tests::one"], ["tests/probe.rs", "two"]])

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
