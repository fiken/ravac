import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import ecj


class Comparison(unittest.TestCase):
    def test_equal_disassembly_does_not_hide_different_output(self):
        case = dict(kind="runConformTest", expected="true", files=["T.java", ""],
                    suite="F_21", hints=[], options=[])
        reference = dict(rc=0, err="", classes={"T.class": "a"},
                         run=dict(rc=0, out="true", err=""))
        result = dict(rc=0, err="", classes={"T.class": "b"})
        with tempfile.TemporaryDirectory() as tmp, patch.object(ecj, "disassemble", return_value="same"), \
                patch.object(ecj, "run_java", return_value=dict(rc=0, out="false", err="")):
            self.assertEqual(ecj.judge(case, Path(tmp), reference, result, None), "run")
