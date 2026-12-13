"""Offline controls for model admission and independent review."""
import copy
from decimal import Decimal
import unittest
from unittest.mock import patch

import model_policy as policy
import review_upstream as review
import upstream_coverage as coverage


class ModelPolicy(unittest.TestCase):
    def setUp(self):
        self.rates = {"input": {"price": Decimal("0.15"), "cache": {"read": Decimal("0.016"),
                                                                     "write": Decimal("0.20")}},
                      "output": {"price": Decimal("0.47")}}
        self.row = {"id": policy.REVIEWER, "owned_by": "opencode", "cost": {"text": self.rates}}

    def test_prices_do_not_exclude_qualified_models(self):
        for model in (policy.REVIEWER, policy.FINAL, policy.WRITER, policy.ALTERNATE):
            self.rates["output"]["price"] = 100
            policy.validate(model, [dict(self.row, id=model)])
        with self.assertRaises(ValueError):
            policy.validate("unknown", [self.row])
        with self.assertRaises(ValueError):
            policy.validate(policy.REVIEWER, [dict(self.row, owned_by="other")])

    def test_unknown_or_missing_tariffs_never_start_a_session(self):
        for catalog in ([], [self.row, self.row]):
            with self.assertRaises(ValueError):
                policy.validate(policy.REVIEWER, catalog)
        self.rates["output"]["price"] = None
        with self.assertRaises(ValueError):
            policy.validate(policy.REVIEWER, [self.row])

    def test_review_is_exhaustive_and_typed(self):
        self.assertEqual(review.verdicts('[[1,"test-gap"],[0,"ok"]]', 2)[1][1], "test-gap")
        for data in ('[]', '[[0,"ok"]]', '[[0,"ok"],[0,"ok"]]', '[[0,"ok"],[1,"merge"]]',
                     '[[false,"ok"],[1,"ok"]]'):
            with self.assertRaises(ValueError):
                review.verdicts(data, 2)

    def test_evidence_resolves_real_tests_on_reviewed_revision(self):
        rows = [{"status": "ported", "tests": ["tests/check.rs::rotation"]}]
        with patch.object(coverage, "git", return_value=b"#[test]\nfn rotation() {}") as git:
            self.assertFalse(list(coverage.test_evidence(rows, "abc", {"tests/check.rs"})))
            git.assert_called_once_with("show", "abc:tests/check.rs")
            git.return_value = b"fn rotation() {}"
            self.assertTrue(list(coverage.test_evidence(rows, "abc", {"tests/check.rs"})))
            self.assertTrue(list(coverage.test_evidence(rows, "abc", set())))

    def test_context_limit_and_nonstandard_routing(self):
        with self.assertRaises(ValueError):
            policy.preflight(policy.REVIEWER, request=b"x" * (policy.MAX_REVIEW_BYTES + 1))
        with self.assertRaises(ValueError):
            policy.preflight(policy.REVIEWER, request=b'{"service_tier":"priority"}')
        with self.assertRaises(ValueError):
            policy.preflight(policy.REVIEWER)

    def test_pending_rows_never_reach_model_and_split_keeps_original_indices(self):
        rows = [{"status": status} for status in ("ported", "unresolved", "already-covered")]

        def packet(update, base, head, subset):
            return "x" * (150000 * len(subset))

        with patch.object(review, "packet", side_effect=packet):
            verdict = review.audit({}, "base", "head", rows, lambda payload: '[[0,"test-gap"]]')
            self.assertEqual(verdict, [[0, "test-gap"], [1, "pending"], [2, "test-gap"]])
