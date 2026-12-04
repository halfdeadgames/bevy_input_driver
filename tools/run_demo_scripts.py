#!/usr/bin/env python3
"""Runs every scripts/*.jsonl and scripts/*.drive through the driver demo, one at a time.

A script whose name ends in `_fail.jsonl` or `_fail.drive` must exit with code 1; every other
script must exit with code 0. A script can name another code in a comment line near its top,
such as `# expected exit code: 2` (`//` works in a .jsonl file); that line wins over the name.
Two more rules catch a script that fails for the wrong reason:
- A script that must exit with code 1 must also print a verdict line that starts with
  `[drive] FAIL` and is not a "script not run" verdict. A parse error or startup error gives
  no such line, so it does not pass as an expected failure.
- A script can declare text its output must contain with header comment lines such as
  `# expected output: no such target` (`//` works in a .jsonl file). Each text must appear in the
  output, and this applies to every script, not only the `_fail` ones.
Prints a pass/fail table with a reason for each failure and exits non-zero if any script fails.

Usage: python tools/run_demo_scripts.py [script.jsonl|script.drive ...]
"""

import re
import subprocess
import sys
from pathlib import Path

PROJECT_ROOT = Path(__file__).resolve().parent.parent
DECLARED_EXIT_CODE = re.compile(r"^\s*(?:#|//)\s*expected exit code:\s*(\d+)\s*$", re.IGNORECASE)
DECLARED_OUTPUT = re.compile(r"^\s*(?:#|//)\s*expected output:(.*)$", re.IGNORECASE)
# A failing verdict starts the line (spaces allowed) and is not the "script not run" form.
FAIL_VERDICT = re.compile(r"^\s*\[drive\] FAIL\b")
NOT_RUN_SUFFIX = ": script not run"
# Only the header is searched, so a comment deep in a script is never mistaken for the rule.
HEADER_LINES = 20


def header_lines(script: Path) -> list[str]:
    with script.open(encoding="utf-8-sig") as lines:
        return [line for _, line in zip(range(HEADER_LINES), lines)]


def declared_outputs(lines: list[str]) -> list[str]:
    """Returns the trimmed `expected output:` texts found in the header lines."""
    found = []
    for line in lines[:HEADER_LINES]:
        match = DECLARED_OUTPUT.match(line)
        if match and match.group(1).strip():
            found.append(match.group(1).strip())
    return found


def has_fail_verdict(output: str) -> bool:
    """True when the output holds a driver FAIL verdict that is not a "script not run" one."""
    for line in output.splitlines():
        if FAIL_VERDICT.match(line) and not line.rstrip().endswith(NOT_RUN_SUFFIX):
            return True
    return False


def judge(expected: int, actual: int, output: str, outputs: list[str]) -> list[str]:
    """Returns the reasons a script failed; an empty list means it passed."""
    reasons = []
    if actual != expected:
        reasons.append(f"wrong exit code (expected {expected}, got {actual})")
    if expected == 1 and not has_fail_verdict(output):
        reasons.append("no FAIL verdict line")
    for text in outputs:
        if text not in output:
            reasons.append(f'missing output "{text}"')
    return reasons


def declared_exit_code(script: Path) -> int | None:
    for line in header_lines(script):
        match = DECLARED_EXIT_CODE.match(line)
        if match:
            return int(match.group(1))
    return None


def expected_exit_code(script: Path) -> int:
    declared = declared_exit_code(script)
    if declared is not None:
        return declared
    return 1 if script.stem.endswith("_fail") else 0


def run_script(script: Path) -> tuple[int, str]:
    """Runs one script, echoing the game's output live; returns the exit code and the output."""
    # cargo has no separate "binary" to find for an example, so one command both builds and runs.
    command = [
        "cargo",
        "run",
        "--example",
        "driver_demo",
        "--",
        "--drive-script",
        str(script),
    ]
    with subprocess.Popen(
        command,
        cwd=PROJECT_ROOT,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        encoding="utf-8",
        errors="replace",
    ) as process:
        captured = []
        assert process.stdout is not None
        for line in process.stdout:
            print(line, end="", flush=True)
            captured.append(line)
        return process.wait(), "".join(captured)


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
        actual, output = run_script(script)
        reasons = judge(expected, actual, output, declared_outputs(header_lines(script)))
        rows.append((script.name, expected, actual, reasons))

    width = max(len(name) for name, _, _, _ in rows)
    print()
    print(f"{'script'.ljust(width)}  expected  actual  result")
    for name, expected, actual, reasons in rows:
        result = "FAIL" if reasons else "pass"
        print(f"{name.ljust(width)}  {expected:>8}  {actual:>6}  {result}")

    failures = [(name, reasons) for name, _, _, reasons in rows if reasons]
    if failures:
        print("\nreasons:")
        for name, reasons in failures:
            print(f"  {name}: {'; '.join(reasons)}")
        print(f"\n{len(failures)} of {len(rows)} scripts failed a check")
        return 1
    print(f"\nall {len(rows)} scripts passed every check")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
