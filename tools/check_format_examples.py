#!/usr/bin/env python3
"""Checks that every .drive/JSON example pair in docs/script-format.md has an exact tsv row.

The tables in docs/script-format.md show each example twice: as a .drive line in one cell and
as the matching JSON Lines command in the next. tests/data/script_format_examples.tsv holds the
same pairs for the parser tests, and nothing generates it, so a new docs example can be left out.
This script pairs the code spans of the two cells one by one (a cell may join several examples
with ", or ") and prints every pair with no exact row.

Usage: python -I tools/check_format_examples.py [repo folder]
The repo folder defaults to the folder above this script. Exits 0 when every pair has a row and
1 when some are missing.
"""

import re
import sys
from pathlib import Path

PROJECT_ROOT = Path(__file__).resolve().parent.parent
CODE_SPAN = re.compile(r"`([^`]*)`")


def cells(row: str) -> list[str]:
    """Splits a markdown table row on pipes that are not escaped or inside backticks."""
    parts, current, in_code = [], [], False
    index = 0
    while index < len(row):
        char = row[index]
        if char == "\\" and index + 1 < len(row) and row[index + 1] == "|":
            current.append("|")
            index += 2
            continue
        if char == "`":
            in_code = not in_code
        if char == "|" and not in_code:
            parts.append("".join(current).strip())
            current = []
        else:
            current.append(char)
        index += 1
    parts.append("".join(current).strip())
    return parts[1:-1]


def main() -> int:
    repo = Path(sys.argv[1]) if len(sys.argv) > 1 else PROJECT_ROOT
    docs = (repo / "docs" / "script-format.md").read_text(encoding="utf-8")
    tsv = (repo / "tests" / "data" / "script_format_examples.tsv").read_text(encoding="utf-8")
    rows = {line.rstrip("\r") for line in tsv.splitlines() if line.strip()}
    pairs = []
    for line in docs.splitlines():
        if not line.startswith("|"):
            continue
        row = cells(line)
        for position, cell in enumerate(row):
            jsons = CODE_SPAN.findall(cell)
            if position == 0 or not jsons or not all(j.startswith('{"command"') for j in jsons):
                continue
            texts = CODE_SPAN.findall(row[position - 1])
            if len(texts) != len(jsons):
                print(f"UNPAIRED\t{line}")
                continue
            pairs.extend(zip(texts, jsons))
    missing = [pair for pair in pairs if f"{pair[0]}\t{pair[1]}" not in rows]
    print(f"{len(pairs)} documented pairs, {len(rows)} tsv rows, {len(missing)} missing")
    for text, json in missing:
        print(f"MISSING\t{text}\t{json}")
    return 1 if missing else 0


if __name__ == "__main__":
    sys.exit(main())
