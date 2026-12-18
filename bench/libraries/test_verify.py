import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import verify
from common import quote


class JavacCache(unittest.TestCase):
    def test_source_change_at_the_same_path(self):
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp, "generated #1", "Example.java")
            source.parent.mkdir()
            source.write_text("class Example { int n = 1; }")
            args = Path(tmp, "args.txt")
            args.write_text("-g\n" + quote(str(source)) + "\n")
            record = dict(cwd=tmp, argfile=str(args), options=["-g"], sources=1)
            first = verify.javac_key("jdk", record)
            self.assertIsNotNone(first)
            self.assertEqual(first, verify.javac_key("jdk", record))
            source.write_text("class Example { int n = 2; }")
            self.assertNotEqual(first, verify.javac_key("jdk", record))
            args.write_text("-g\n")
            self.assertIsNone(verify.javac_key("jdk", record))

    def test_full_run_ignores_matching_stamp(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(verify.subprocess, "run") as run:
            out = Path(tmp, "classes")
            out.mkdir()
            (out / ".key").write_text("same")
            record = dict(cwd=tmp, argfile="args.txt")

            def compile_class(command, **kwargs):
                out.mkdir()
                return verify.subprocess.CompletedProcess(command, 0)

            run.side_effect = compile_class
            verify.compile_with("javac", record, out, "same")
            run.assert_not_called()
            verify.compile_with("javac", record, out, "same", force=True)
            run.assert_called_once()
            self.assertEqual((out / ".key").read_text(), "same")
