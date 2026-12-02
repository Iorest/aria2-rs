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



BEHAVIOR_CASES = [
    "zz-404-add-uri",
    "json-parse-error",
    "xml-malformed",
    "zzz-00-purge",
    "zzz-01-lifecycle-pause",
    "zzz-02-lifecycle-unpause",
    "zzz-03-lifecycle-stat-1",
    "zzz-04-lifecycle-stat-2",
    "zzz-05-lifecycle-complete",
    "zzz-06-purge-401",
    "zzz-07-http-401-add",
    "zzz-08-http-401-status",
    "zzz-09-purge-403",
    "zzz-10-http-403-add",
    "zzz-11-http-403-status",
    "zzz-12-purge-500",
    "zzz-13-http-500-add",
    "zzz-14-http-500-status",
    "zzz-15-purge-multi",
    "zzz-16-multi-uri-add",
    "zzz-17-multi-uri-status",
    "zzz-18-purge-trunc",
    "zzz-19-trunc-source-add",
    "zzz-20-trunc-source-status",
]


def write_cases(root, names):
    path = root / "rpc-cases.jsonl"
    path.write_text(
        "".join(json.dumps({"name": name}) + "\n" for name in names),
        encoding="utf-8",
    )
    return path


def run_behavior_checker(report, cases, *, self_check=False):
    argv = [sys.executable, str(CHECKER), str(report), "--cases", str(cases)]
    if self_check:
        argv.append("--self-check")
    return subprocess.run(argv, cwd=ROOT, capture_output=True, text=True, check=False)


class BehaviorFamilyGateTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.report = write_case_set(self.root, "behavior", BEHAVIOR_CASES)
        self.cases = write_cases(self.root, BEHAVIOR_CASES)

    def test_all_four_families_pass_with_self_check(self):
        result = run_behavior_checker(self.report, self.cases, self_check=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("4 个行为族", result.stdout)

    def test_deleting_any_family_from_registry_turns_gate_red(self):
        families = [
            ["zzz-01-lifecycle-pause", "zzz-02-lifecycle-unpause", "zzz-05-lifecycle-complete"],
            ["zzz-01-lifecycle-pause", "zzz-03-lifecycle-stat-1"],
            ["zzz-08-http-401-status", "zzz-11-http-403-status", "zzz-14-http-500-status"],
            ["zzz-17-multi-uri-status", "zzz-20-trunc-source-status"],
        ]
        for deleted in families:
            cases = write_cases(
                self.root, [name for name in BEHAVIOR_CASES if name not in deleted]
            )
            result = run_behavior_checker(self.report, cases, self_check=True)
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertIn("FAIL", result.stdout)

    def test_fallback_family_case_is_not_coverage(self):
        report = write_case_set(
            self.root, "behavior", BEHAVIOR_CASES, fallback=["zzz-20-trunc-source-status"]
        )
        result = run_behavior_checker(report, self.cases)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("rpc-error-state", result.stdout)

    def test_inert_self_check_is_rejected(self):
        # If the registry is missing a family, --self-check must not say OK.
        cases = write_cases(
            self.root, [name for name in BEHAVIOR_CASES if name != "zzz-20-trunc-source-status"]
        )
        result = run_behavior_checker(self.report, cases, self_check=True)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
