"""Deterministic regression for the ml-14 (-j2) Metalink replay flake (TELE-138).

The real aria2c emits the same per-file notice and Download Results lines in
different orders under -j2.  This test drives rust-anything's own comparator
with a sandbox emitter that always prints the permuted order, using the real
recorded config: it is red until that config marks ml-14 stdout unordered.

Run: python3 -m unittest test-env/test_replay_order.py -v
"""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
CONFIG = REPO / "metalink-cases" / "rust" / "app-cases" / "rust-anything.json"
EQUIVALENCE = REPO / "docs" / "EQUIVALENCE.md"
RECORD_CASES = REPO / "docs" / "RECORD-CASES.md"
CASE = "ml-14-two-metalinks-j2"

GOLDEN = (
    "[NOTICE] Verification finished successfully. file=downloads/1kib.bin\n"
    "[NOTICE] Download complete: downloads/1kib.bin\n"
    "[NOTICE] Verification finished successfully. file=downloads/1mib.bin\n"
    "[NOTICE] Download complete: downloads/1mib.bin\n"
)
PERMUTED = (
    "[NOTICE] Verification finished successfully. file=downloads/1mib.bin\n"
    "[NOTICE] Download complete: downloads/1mib.bin\n"
    "[NOTICE] Verification finished successfully. file=downloads/1kib.bin\n"
    "[NOTICE] Download complete: downloads/1kib.bin\n"
)
CHANGED = PERMUTED.replace("downloads/1mib.bin", "downloads/2mib.bin", 1)


class ReplayOrderTest(unittest.TestCase):
    def replay(self, printed: str) -> subprocess.CompletedProcess:
        with tempfile.TemporaryDirectory(prefix="te138-replay-") as tmp:
            root = Path(tmp)
            home = root / "home"
            cases = root / "rust" / "app-cases"
            home.mkdir()
            cases.mkdir(parents=True)
            (cases / f"{CASE}.toml").write_text(
                'bin.name = "aria2c"\nargs = []\nstatus.code = 0\nfs.sandbox = true\n',
                encoding="utf-8",
            )
            (cases / f"{CASE}.stdout").write_text(GOLDEN, encoding="utf-8")
            (cases / f"{CASE}.stderr").write_text("", encoding="utf-8")

            emitter = root / "emit.py"
            emitter.write_text("import sys\nsys.stdout.write(sys.argv[1])\n", encoding="utf-8")
            config = json.loads(CONFIG.read_text(encoding="utf-8"))
            config["run"] = [sys.executable, str(emitter), printed]
            config["fresh"] = []
            (cases / "rust-anything.json").write_text(
                json.dumps(config), encoding="utf-8"
            )

            return subprocess.run(
                ["rust-anything", "app", "replay", str(root), "--timeout", "10"],
                cwd=root,
                env={**os.environ, "HOME": str(home)},
                capture_output=True,
                text=True,
            )

    def test_permuted_notice_lines_pass_with_real_config(self):
        result = self.replay(PERMUTED)
        self.assertEqual(
            result.returncode,
            0,
            f"permuted -j2 notices must compare equal:\n{result.stdout}\n{result.stderr}",
        )

    def test_changed_lines_still_fail_with_real_config(self):
        result = self.replay(CHANGED)
        self.assertNotEqual(
            result.returncode, 0, "order-insensitive comparison must not hide changed content"
        )
        self.assertIn("stdout", result.stdout + result.stderr)


    def test_contract_documents_unordered_exception(self):
        # EQUIVALENCE §7: a comparison-scope change is a contract change;
        # the recorded config and the docs must not drift apart.
        n9 = next(
            line for line in EQUIVALENCE.read_text(encoding="utf-8").splitlines()
            if line.startswith("| N9 |")
        )
        self.assertIn("unordered", n9)
        self.assertIn(CASE, n9)
        j2_line = next(
            line for line in RECORD_CASES.read_text(encoding="utf-8").splitlines()
            if "ml-14" in line and "-j2" in line
        )
        self.assertIn("unordered", j2_line)

if __name__ == "__main__":
    unittest.main()
