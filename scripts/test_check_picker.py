"""Negative checks for the contributor runner. Requires local PostgreSQL tools."""
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest

RUNNER = Path(__file__).with_name('check-picker.py').resolve()
ROOT = RUNNER.parents[1]


class PickerChecks(unittest.TestCase):
    def test_rejects_wrong_and_abbreviated_commits(self):
        head = subprocess.check_output(['git', 'rev-parse', 'HEAD'], text=True).strip()
        for wrong in ('0' * 40, head[:12]):
            result = subprocess.run([
                sys.executable, '-I', '-B', RUNNER, '--core', ROOT, '--core-commit', wrong,
                '--storefront', ROOT, '--storefront-commit', head,
            ], capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('full commit mismatch', result.stderr)
            self.assertNotIn('Storefront', result.stdout)

    def test_stops_cluster_if_comparison_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            work = Path(directory)
            binary = work / 'target/debug/compare'
            binary.parent.mkdir(parents=True)
            binary.write_text('#!/bin/sh\necho "$1" > socket\nexit 42\n')
            binary.chmod(0o700)
            with self.assertRaises(subprocess.CalledProcessError) as failed:
                runpy.run_path(str(RUNNER))['run_fixture'](work)
            self.assertEqual(failed.exception.returncode, 42)
            self.assertFalse((work / 'data/postmaster.pid').exists())
            self.assertFalse(Path((work / 'socket').read_text().strip()).exists())


if __name__ == '__main__':
    unittest.main()
