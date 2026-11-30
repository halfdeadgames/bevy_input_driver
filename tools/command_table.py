"""Print a markdown outline of every script command in src/commands.rs.

Reads the `DriverCommand` enum and lists each command's JSON name, its summary,
and its fields with their types, defaults, and descriptions. Use it to keep
docs/script-format.md in step with the code.

Usage: python tools/command_table.py [path/to/commands.rs]
"""

import re
import sys
from pathlib import Path

ENUM_START = "pub enum DriverCommand {"


def snake_case(name: str) -> str:
    """Turn a Rust variant name such as `KeyTap` into `key_tap`."""
    return re.sub(r"(?<!^)(?=[A-Z])", "_", name).lower()


def default_values(source: str, constant_sources: list[str]) -> dict[str, str]:
    """Map each `default_*` function name to the value it returns.

    Constants are looked up in every given source, since a default may use one
    defined in another module.
    """
    constants = {}
    for text in constant_sources:
        constants.update(re.findall(r"const (\w+): \w+ = ([^;]+);", text))
    values = {}
    for name, body in re.findall(r"fn (default_\w+)\(\) -> \w+ \{\s*([^}]+?)\s*\}", source):
        values[name] = constants.get(body, body)
    return values


def enum_body(source: str) -> list[str]:
    """Return the lines inside the DriverCommand enum."""
    start = source.index(ENUM_START) + len(ENUM_START)
    depth = 1
    for index in range(start, len(source)):
        if source[index] == "{":
            depth += 1
        elif source[index] == "}":
            depth -= 1
            if depth == 0:
                return source[start:index].splitlines()
    raise ValueError("DriverCommand enum is not closed")


def parse_commands(source: str, constant_sources: list[str]) -> list[dict]:
    """Collect each variant's name, summary, and fields."""
    defaults = default_values(source, constant_sources)
    commands = []
    docs: list[str] = []
    attributes: list[str] = []
    current = None
    for raw in enum_body(source):
        line = raw.strip()
        indent = len(raw) - len(raw.lstrip())
        if line.startswith("///"):
            docs.append(line[3:].strip())
            continue
        if line.startswith("#["):
            attributes.append(line)
            continue
        variant = re.match(r"([A-Z]\w*)\s*\{(\})?,?$", line)
        if variant and indent == 4:
            rename = next(
                (m.group(1) for a in attributes if (m := re.search(r'rename = "(\w+)"', a))),
                None,
            )
            current = {
                "name": rename or snake_case(variant.group(1)),
                "summary": " ".join(docs),
                "fields": [],
            }
            commands.append(current)
        else:
            field = re.match(r"(\w+): (.+),$", line)
            if field and current is not None and indent == 8:
                name, kind = field.groups()
                default = "required"
                for attribute in attributes:
                    renamed = re.search(r'rename = "(\w+)"', attribute)
                    if renamed:
                        name = renamed.group(1)
                    function = re.search(r'default = "(\w+)"', attribute)
                    if function:
                        default = defaults.get(function.group(1), function.group(1))
                    elif re.search(r"\bdefault\b", attribute) and default == "required":
                        default = "none" if kind.startswith("Option<") else "type default"
                current["fields"].append(
                    {"name": name, "type": kind, "default": default, "doc": " ".join(docs)}
                )
        docs = []
        attributes = []
    return commands


def render(commands: list[dict]) -> str:
    """Format the commands as a markdown outline."""
    lines = [f"# Script commands ({len(commands)})", ""]
    for command in commands:
        lines.append(f"## {command['name']}")
        lines.append("")
        lines.append(command["summary"])
        lines.append("")
        if not command["fields"]:
            lines.append("No fields.")
        for field in command["fields"]:
            lines.append(
                f"- `{field['name']}`: `{field['type']}`, default {field['default']}. {field['doc']}"
            )
        lines.append("")
    return "\n".join(lines)


def main() -> None:
    root = Path(__file__).resolve().parent.parent
    path = Path(sys.argv[1]) if len(sys.argv) > 1 else root / "src" / "commands.rs"
    sys.stdout.reconfigure(encoding="utf-8")
    constant_sources = [
        module.read_text(encoding="utf-8") for module in sorted(path.parent.glob("*.rs"))
    ]
    print(render(parse_commands(path.read_text(encoding="utf-8"), constant_sources)))


if __name__ == "__main__":
    main()
