import json
import tempfile
import unittest
from pathlib import Path

from verify_all import detail


class VerificationSummary(unittest.TestCase):
    def test_ecj_reports_all_cases_instead_of_the_agreement_subset(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            (out / "ecj").mkdir()
            summary = {"cases": 4, "statuses": {"ok": 3, "code": 1},
                       "statuses_where_javac_agrees": {"ok": 2}}
            (out / "ecj/summary.json").write_text(json.dumps(summary))
            log = json.dumps(summary) + "\nlost against baseline: 1\n"
            self.assertEqual(detail("ecj", log, out), "cases: 4; ok: 3; code: 1; lost: 1")

    def test_jtreg_reports_per_test_counts_and_keeps_losses(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            (out / "jtreg21").mkdir()
            log = "Test results: passed: 1\nlost against baseline: 2\n"
            self.assertEqual(detail("jtreg21", log, out), "summary unavailable; lost: 2")
            report = {"outcomes": {"Passed": 3, "Error": 1}}
            (out / "jtreg21/summary.json").write_text(json.dumps(report))
            self.assertEqual(detail("jtreg21", log, out), "Passed: 3; Error: 1; lost: 2")
