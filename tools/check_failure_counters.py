#!/usr/bin/env python3
"""Checks that every failure counter in DriverStatus decides the exit code.

`exit_for_failures` in src/checks.rs reads only the counters it names. A new kind of failure that
adds a `*_failed: u64` field to `DriverStatus` in src/status.rs but is missing from that function
lets a failing script exit 0. This script lists the counter fields, lists the counters the
function reads, and prints every field the function does not read.

Usage: python -I tools/check_failure_counters.py [repo folder]
The repo folder defaults to the folder above this script. Exits 0 when every counter is read, 1
when some are missing, and 2 when a file or the expected code could not be found.
"""

import re
import sys
from pathlib import Path

PROJECT_ROOT = Path(__file__).resolve().parent.parent
STATUS_STRUCT = re.compile(r"pub struct DriverStatus\s*\{(.*?)\n\}", re.DOTALL)
COUNTER_FIELD = re.compile(r"^\s*pub\s+(\w+_failed)\s*:\s*u64\s*,", re.MULTILINE)
EXIT_FUNCTION = re.compile(r"pub fn exit_for_failures\([^)]*\)[^{]*\{(.*?)\n\}", re.DOTALL)
COUNTER_READ = re.compile(r"\bstatus\.(\w+_failed)\b")


def main() -> int:
    repo = Path(sys.argv[1]) if len(sys.argv) > 1 else PROJECT_ROOT
    try:
        status_source = (repo / "src" / "status.rs").read_text(encoding="utf-8")
        checks_source = (repo / "src" / "checks.rs").read_text(encoding="utf-8")
    except OSError as error:
        print(f"cannot read the sources: {error}")
        return 2
    status_struct = STATUS_STRUCT.search(status_source)
    exit_function = EXIT_FUNCTION.search(checks_source)
    if status_struct is None or exit_function is None:
        print("cannot find `pub struct DriverStatus` in src/status.rs "
              "or `pub fn exit_for_failures` in src/checks.rs")
        return 2
    counters = COUNTER_FIELD.findall(status_struct.group(1))
    read = set(COUNTER_READ.findall(exit_function.group(1)))
    missing = [counter for counter in counters if counter not in read]
    unknown = sorted(read - set(counters))
    print(f"{len(counters)} failure counters in DriverStatus, "
          f"{len(read)} read by exit_for_failures, {len(missing)} missing")
    for counter in missing:
        print(f"MISSING\t{counter}")
    for counter in unknown:
        print(f"NOT A FIELD\t{counter}")
    return 1 if missing or unknown else 0


if __name__ == "__main__":
    sys.exit(main())
