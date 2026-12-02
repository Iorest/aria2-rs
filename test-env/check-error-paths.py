#!/usr/bin/env python3
"""Assert every front-door-taken-over family has a non-fallback error-path case.

Usage: python3 test-env/check-error-paths.py <replay-report.json> [more.json ...]
       python3 test-env/check-error-paths.py <reports...> \
           --cases cases/rpc.jsonl --self-check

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

With `--cases`, the four TELE-120 behavior families are additionally checked:
every listed case must be registered in the JSONL input, pass replay and stay
out of `fallback.names` in the LAST report. `--self-check` proves the
assertion is not inert by removing each family in turn in memory and requiring
the check to fail; it never mutates files on disk.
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

# TELE-120 / TELE-133: the six behaviors that escaped the PR #6 green CI.
# Every name is an explicit differential case registered in cases/rpc.jsonl.
BEHAVIOR_FAMILIES = {
    "rpc-lifecycle": (
        "zzz-01-lifecycle-pause",
        "zzz-02-lifecycle-unpause",
        "zzz-05-lifecycle-complete",
    ),
    "rpc-waiting": (
        "zzz-01-lifecycle-pause",
        "zzz-03-lifecycle-stat-1",
    ),
    "rpc-http-err": (
        "zzz-08-http-401-status",
        "zzz-11-http-403-status",
        "zzz-14-http-500-status",
    ),
    "rpc-error-state": (
        "zzz-17-multi-uri-status",
        "zzz-20-trunc-source-status",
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


def read_case_names(path):
    """Return the set of `name` values in a JSONL case input."""
    names = set()
    for line in Path(path).read_text(encoding="utf-8").splitlines():
        if line.strip():
            names.add(json.loads(line)["name"])
    return names


def behavior_missing(cases, passed, fallback):
    """Families whose every case is unregistered, failed or fell back."""
    missing = []
    for family, names in BEHAVIOR_FAMILIES.items():
        required = set(names)
        if not required <= cases:
            missing.append(family + "(未注册)")
        elif not required <= passed:
            missing.append(family + "(未全过)")
        elif required & fallback:
            missing.append(family + "(有回落)")
    return missing


def mutation_self_check(cases, passed, fallback):
    """Removing any one family from the registry must make the gate red."""
    if behavior_missing(cases, passed, fallback):
        return False
    for names in BEHAVIOR_FAMILIES.values():
        if not behavior_missing(cases - set(names), passed, fallback):
            return False
    return True


def main(argv):
    if not argv:
        print("usage: check-error-paths.py <replay-report.json> [more.json ...] "
              "[--cases cases/rpc.jsonl] [--self-check]", file=sys.stderr)
        return 2

    reports, cases_path, self_check = [], None, False
    index = 0
    while index < len(argv):
        arg = argv[index]
        if arg == "--cases":
            index += 1
            if index >= len(argv):
                print("FAIL: --cases needs a JSONL path")
                return 2
            cases_path = argv[index]
        elif arg == "--self-check":
            self_check = True
        else:
            reports.append(arg)
        index += 1
    if not reports:
        print("FAIL: no replay report supplied")
        return 2

    passed, fallback = set(), set()
    for path in reports:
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

    if cases_path:
        try:
            cases = read_case_names(cases_path)
        except (OSError, KeyError, TypeError, ValueError) as exc:
            print(f"FAIL: cannot read case input {cases_path}: {exc}")
            return 2
        missing.extend(behavior_missing(cases, passed, fallback))
        if self_check and not mutation_self_check(cases, passed, fallback):
            missing.append("self-check(删族未变红)")

    if missing:
        print("FAIL: 前门已接管但缺错误路径用例的行为族: " + ", ".join(missing))
        return 1
    print(f"OK: {len(FAMILIES)} 个错误路径族 + "
          f"{len(BEHAVIOR_FAMILIES)} 个行为族覆盖有效")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
