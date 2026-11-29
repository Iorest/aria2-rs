#!/usr/bin/env python3
"""Contract tests for check-error-paths.py using real rust-anything 4.2.0 report fields."""

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CHECKER = ROOT / "test-env" / "check-error-paths.py"


def write_case_set(root, name, recorded, *, failures=(), fallback=()):
    """Write a mini case set: config with `recorded`, replay JSON with 4.2.0 fields."""
    case_dir = root / name
    case_dir.mkdir(parents=True, exist_ok=True)
    (case_dir / "rust-anything.json").write_text(
        json.dumps({"recorded": list(recorded)}), encoding="utf-8"
    )
    report = case_dir / "replay-report.json"
    report.write_text(
        json.dumps(
            {
                "build": ["front-door"],
                "passed": len(recorded) - len(failures),
                "total": len(recorded),
                "skipped": 0,
                "failures": [{"case": c, "args": [], "problems": []} for c in failures],
                "fallback": (
                    {"cases": len(fallback), "total": len(recorded), "rate": 0.0,
                     "names": list(fallback)}
                    if fallback
                    else None
                ),
                "report": str(case_dir / "replay-report.md"),
            }
        ),
        encoding="utf-8",
    )
    return report


def run_checker(*reports):
    return subprocess.run(
        [sys.executable, str(CHECKER), *(str(r) for r in reports)],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=False,
    )


class ErrorPathGateTests(unittest.TestCase):
    def test_covered_families_exit_zero(self):
        with tempfile.TemporaryDirectory() as tmp:
            report = write_case_set(
                Path(tmp),
                "rpc",
                ["zz-404-add-uri", "json-parse-error", "xml-malformed", "json-add-uri"],
            )
            result = run_checker(report)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn("OK", result.stdout)

    def test_happy_paths_only_do_not_cover(self):
        # Reviewer repro: delete every json/xml error case but keep happy paths
        # and the 404 family; both error families must go red.
        with tempfile.TemporaryDirectory() as tmp:
            report = write_case_set(
                Path(tmp),
                "rpc",
                ["zz-404-add-uri", "json-unknown-path",
                 "json-add-uri", "json-batch", "xml-add-uri", "xml-get-version"],
            )
            result = run_checker(report)
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertIn("rpc-json-err", result.stdout)
            self.assertIn("rpc-xml-err", result.stdout)
            self.assertNotIn("http-404", result.stdout)

    def test_missing_family_exits_nonzero_with_family_name(self):
        with tempfile.TemporaryDirectory() as tmp:
            report = write_case_set(
                Path(tmp), "rpc", ["zz-404-add-uri", "json-parse-error"]
            )
            result = run_checker(report)
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertIn("rpc-xml-err", result.stdout)

    def test_all_fallback_does_not_cover(self):
        with tempfile.TemporaryDirectory() as tmp:
            report = write_case_set(
                Path(tmp),
                "rpc",
                ["zz-404-add-uri", "json-parse-error", "xml-malformed"],
                fallback=["xml-malformed"],
            )
            result = run_checker(report)
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertIn("rpc-xml-err", result.stdout)

    def test_failed_case_does_not_cover(self):
        with tempfile.TemporaryDirectory() as tmp:
            report = write_case_set(
                Path(tmp),
                "rpc",
                ["zz-404-add-uri", "json-parse-error", "xml-malformed"],
                failures=["xml-malformed"],
            )
            result = run_checker(report)
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertIn("rpc-xml-err", result.stdout)

    def test_multiple_reports_union_coverage(self):
        with tempfile.TemporaryDirectory() as tmp:
            cli = write_case_set(Path(tmp), "cli", ["json-unknown-path"])
            rpc = write_case_set(Path(tmp), "rpc", ["json-parse-error", "xml-malformed"])
            result = run_checker(cli, rpc)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
