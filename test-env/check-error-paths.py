#!/usr/bin/env python3
"""Assert every front-door-taken-over family has a non-fallback error-path case.

Usage: python3 test-env/check-error-paths.py <replay-report.json> [more.json ...]

Input is the JSON printed by `rust-anything app replay --json` (pinned 4.2.0).
Fields used, verified against the installed 4.2.0 `ReplayOutcome`:
  * `report`           - path of the markdown report; its directory is the case set.
  * `failures[].case`  - cases whose replay mismatched (not passed).
  * `fallback.names`   - cases the front door handed to the original.
Case names come from the case set's `rust-anything.json` -> `recorded` list:
the replay JSON has aggregate `passed`/`total` but no per-case `cases` field.

A family is covered when at least one of its *explicit* error-path cases is
recorded, not a failure and not a fallback in any of the supplied reports.
Happy-path cases never count, even when they share a channel prefix.
"""

import json
import sys
from pathlib import Path

# Only families the front door actually answers. Each name is a verified
# error-path case (non-2xx HTTP status or JSON-RPC/XML-RPC fault); a bare
# `json-`/`xml-` prefix would let happy paths satisfy the assertion.
FAMILIES = {
    # 404 download error path (zz-404-*) and HTTP-404 transport error path.
    "http-404": (
        "zz-404-add-uri",
        "zz-404-global-stat",
        "json-unknown-path",
    ),
    "rpc-json-err": (
        "json-invalid-request",
        "json-invalid-params",
        "json-parse-error",
        "json-tell-status-missing",
        "json-unauthorized",
        "json-unknown-method",
    ),
    "rpc-xml-err": (
        "xml-malformed",
        "xml-tell-status-missing",
        "xml-unauthorized",
    ),
}

# Deliberately excluded (adding them would make CI red for work not taken over):
#   http-refused - CLI connect errors still `return None` (fall back to aria2).
#   ctl-pause    - PR #6 pause/unpause has an open functional review blocker.
# Add a family here only when the front door answers it and a case exists.


def read_report(path):
    """Return (passed case names, fallback case names) for one replay report."""
    data = json.loads(Path(path).read_text(encoding="utf-8"))
    case_dir = Path(data["report"]).parent
    if not case_dir.is_absolute():
        case_dir = (Path.cwd() / case_dir).resolve()
    config = json.loads((case_dir / "rust-anything.json").read_text(encoding="utf-8"))
    passed = set(config["recorded"])
    passed -= {failure["case"] for failure in data.get("failures", [])}
    fallback = data.get("fallback") or {}
    return passed, set(fallback.get("names", []))


def main(argv):
    if not argv:
        print("usage: check-error-paths.py <replay-report.json> [more.json ...]", file=sys.stderr)
        return 2

    passed, fallback = set(), set()
    for path in argv:
        try:
            one_passed, one_fallback = read_report(path)
        except (OSError, KeyError, TypeError, ValueError) as exc:
            print(f"FAIL: cannot read replay report {path}: {exc}")
            return 2
        passed |= one_passed
        fallback |= one_fallback

    missing = []
    for family, names in FAMILIES.items():
        hits = passed.intersection(names)
        if not hits or hits <= fallback:
            missing.append(family)

    if missing:
        print("FAIL: 前门已接管但缺错误路径用例的行为族: " + ", ".join(missing))
        return 1
    print(f"OK: {len(FAMILIES)} 个行为族的错误路径用例覆盖有效")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
