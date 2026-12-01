#!/usr/bin/env python3
"""Runs every scripts/*.jsonl and scripts/*.drive through the driver demo, one at a time.

A script whose name ends in `_fail.jsonl` or `_fail.drive` must exit with code 1; every other
script must exit with code 0. A script can name another code in a comment line near its top,
such as `# expected exit code: 2` (`//` works in a .jsonl file); that line wins over the name.
Prints a pass/fail table and exits non-zero if any script gives another code.

Usage: python tools/run_demo_scripts.py [script.jsonl|script.drive ...]
"""

import re
import subprocess
import sys
from pathlib import Path

PROJECT_ROOT = Path(__file__).resolve().parent.parent
DECLARED_EXIT_CODE = re.compile(r"^\s*(?:#|//)\s*expected exit code:\s*(\d+)\s*$", re.IGNORECASE)
# Only the header is searched, so a comment deep in a script is never mistaken for the rule.
HEADER_LINES = 20


def declared_exit_code(script: Path) -> int | None:
    with script.open(encoding="utf-8-sig") as lines:
        for _, line in zip(range(HEADER_LINES), lines):
            match = DECLARED_EXIT_CODE.match(line)
            if match:
                return int(match.group(1))
    return None


def expected_exit_code(script: Path) -> int:
    declared = declared_exit_code(script)
    if declared is not None:
        return declared
    return 1 if script.stem.endswith("_fail") else 0


def run_script(script: Path) -> int:
    # cargo has no separate "binary" to find for an example, so one command both builds and runs.
    command = [
        "cargo",
        "run",
        "--example",
        "driver_demo",
        "--",
        "--input-script",
        str(script),
    ]
    return subprocess.run(command, cwd=PROJECT_ROOT, check=False).returncode


def main(arguments: list[str]) -> int:
    if arguments:
        scripts = [Path(argument).resolve() for argument in arguments]
    else:
        scripts_folder = PROJECT_ROOT / "scripts"
        scripts = sorted([*scripts_folder.glob("*.jsonl"), *scripts_folder.glob("*.drive")])
    if not scripts:
        print("no scripts found", file=sys.stderr)
        return 2

    # A new modification time makes cargo rebuild this worktree instead of reusing artifacts
    # that a sibling worktree left in the shared target folder.
    (PROJECT_ROOT / "src" / "lib.rs").touch()

    rows = []
    for script in scripts:
        expected = expected_exit_code(script)
        actual = run_script(script)
        rows.append((script.name, expected, actual, actual == expected))

    width = max(len(name) for name, _, _, _ in rows)
    print()
    print(f"{'script'.ljust(width)}  expected  actual  result")
    for name, expected, actual, passed in rows:
        result = "pass" if passed else "FAIL"
        print(f"{name.ljust(width)}  {expected:>8}  {actual:>6}  {result}")

    failures = [name for name, _, _, passed in rows if not passed]
    if failures:
        print(f"\n{len(failures)} of {len(rows)} scripts gave an unexpected exit code")
        return 1
    print(f"\nall {len(rows)} scripts gave the expected exit code")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
