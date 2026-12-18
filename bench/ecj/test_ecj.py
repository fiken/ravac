import re
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import ecj


class Comparison(unittest.TestCase):
    def test_baseline_counts_missing_cases_inside_filter(self):
        before = {"A.pass", "A.fail", "A.missing", "B.other"}
        results = {"A.pass": {"status": "ok"}, "A.fail": {"status": "code"}}
        self.assertEqual(ecj.lost_tests(before, results, re.compile(r"^A\.").search),
                         [("A.fail", "code"), ("A.missing", "not run")])
        self.assertEqual(len(ecj.lost_tests(before, {}, re.compile("").search)), len(before))

    def test_null_record_retries_use_fixed_javac_with_java_21_target(self):
        case = dict(kind="runConformTest", expected="42", files=["X.java", ""],
                    suite="F_21", hints=[], options=[])
        original = ecj.key(case)
        for name in ("testRecPatExhaust010", "testRecPatExhaust015"):
            case["id"] = "RecordPatternTest." + name
            jdk, flags, _, _ = ecj.plan(case)
            self.assertEqual((jdk, flags[:2]), (25, ["--release", "21"]))
            self.assertNotEqual(ecj.key(case), original)
        case["id"] = "RecordPatternTest.testRecPatExhaust011"
        self.assertEqual(ecj.plan(case)[0], 21)


    def test_equal_disassembly_does_not_hide_different_output(self):
        case = dict(kind="runConformTest", expected="true", files=["T.java", ""],
                    suite="F_21", hints=[], options=[])
        reference = dict(rc=0, err="", classes={"T.class": "a"},
                         run=dict(rc=0, out="true", err=""))
        result = dict(rc=0, err="", classes={"T.class": "b"})
        with tempfile.TemporaryDirectory() as tmp, patch.object(ecj, "disassemble", return_value="same"), \
                patch.object(ecj, "run_java", return_value=dict(rc=0, out="false", err="")):
            self.assertEqual(ecj.judge(case, Path(tmp), reference, result, None), "run")
