import re
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

import ecj


class Comparison(unittest.TestCase):
    def test_baseline_counts_missing_cases_inside_filter(self):
        before = {"A.pass", "A.fail", "A.missing", "B.other"}
        results = {"A.pass": {"status": "ok"}, "A.fail": {"status": "code"}}
        self.assertEqual(ecj.lost_tests(before, results, re.compile(r"^A\.").search),
                         [("A.fail", "code"), ("A.missing", "not run")])
        self.assertEqual(len(ecj.lost_tests(before, {}, re.compile("").search)), len(before))

    def test_both_compilers_use_a_private_class_path(self):
        case = dict(kind="runNegativeTest", expected="ERROR in X.java", files=["X.java", "class X { Missing m; }"],
                    suite="F_21", hints=[], options=[])
        with tempfile.TemporaryDirectory() as tmp, patch.object(ecj.subprocess, "run") as run:
            base = Path(tmp)
            server = Mock()
            server.compile.return_value = 1
            run.return_value = Mock(returncode=1, stderr=b"")
            ecj.javac_side(case, base, server)
            ecj.ravac_side(case, base, "ravac")
            for command, out in [(server.compile.call_args.args[2], "javac-out"),
                                 (run.call_args.args[0], "ravac-out")]:
                self.assertEqual(command[command.index("-classpath") + 1], base / out)

    def test_reference_cache_distinguishes_builds_of_the_same_jdk(self):
        case = dict(kind="runConformTest", expected="21", files=["X.java", ""],
                    suite="F_21", hints=[], options=[])
        with tempfile.TemporaryDirectory() as tmp, patch.dict(ecj.JDKS, {21: Path(tmp)}):
            home = Path(tmp)
            (home / "lib").mkdir()
            image = home / "lib/modules"
            image.write_bytes(b"first")
            original = ecj.key(case)
            self.assertEqual(original, ecj.key(case))
            # The next CLI invocation starts with a fresh identity cache.
            image.write_bytes(b"other")
            ecj.jdk_identity.cache_clear()
            self.assertNotEqual(original, ecj.key(case))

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
