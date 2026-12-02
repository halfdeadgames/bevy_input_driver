#!/usr/bin/env python3
"""Command line helper for the bevy_input_driver BRP methods (Python 3 standard library only)."""

import argparse
import json
import re
import socket
import sys
import urllib.error
import urllib.request

EXIT_TIMEOUT = 1
EXIT_UNREACHABLE = 2
EXIT_BRP_ERROR = 3
# The `list` subcommand's section words and the keys of the drive/list reply they map to.
LIST_SECTIONS = {
    "checks": "checks",
    "targets": "targets",
    "states": "states",
    "entities": "named_entities",
}
# Other spellings of a section word.
LIST_ALIASES = {
    "named_entities": "entities",
}


class DriverUnreachable(Exception):
    """Raised when the game does not answer on the chosen port."""


class DriverTimeout(Exception):
    """Raised when the game accepted the connection but did not reply in time."""

    def __init__(self, seconds):
        super().__init__(f"no reply from the game within {seconds} seconds")


def report_script_line(error, origin):
    """Maps a "command N: ..." error back to a line of the file the commands came from."""
    path, source_lines = origin
    found = re.match(r"command (\d+): (.*)", str(error.get("message", "")), re.DOTALL)
    if found and int(found.group(1)) < len(source_lines):
        line = source_lines[int(found.group(1))]
        print(f"{path} line {line}: {found.group(2)}", file=sys.stderr)


def call(port, method, parameters=None, origin=None, timeout=10):
    """Sends one JSON-RPC 2.0 request and returns the `result`, or exits 3 on a BRP error.

    `origin` is an optional (path, source_lines) pair that lets a "command N: ..." error name the
    file line it came from. `timeout` is how many seconds to wait for the game's reply.
    """
    body = {"jsonrpc": "2.0", "id": 1, "method": method}
    if parameters is not None:
        body["params"] = parameters
    request = urllib.request.Request(
        f"http://127.0.0.1:{port}/",
        data=json.dumps(body).encode("utf-8"),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            reply = json.load(response)
    except (TimeoutError, socket.timeout) as problem:
        raise DriverTimeout(timeout) from problem
    except (urllib.error.URLError, ConnectionError) as problem:
        if isinstance(getattr(problem, "reason", None), (TimeoutError, socket.timeout)):
            raise DriverTimeout(timeout) from problem
        raise DriverUnreachable(
            f"cannot reach the game on 127.0.0.1:{port} ({problem}). "
            "Is it running with the input driver active (launch it with --drive-port "
            f"{port})?"
        ) from problem
    if "error" in reply:
        print(json.dumps(reply["error"], indent=2), file=sys.stderr)
        if origin:
            report_script_line(reply["error"], origin)
        sys.exit(EXIT_BRP_ERROR)
    return reply.get("result")


def read_commands_from_file(path):
    """Reads a script file and returns (commands, source_lines).

    A `.drive` file gives its non-blank, non-comment lines as text strings, which the game
    parses. Any other file is JSON Lines: blank lines and lines starting with // or # are skipped
    and each remaining line is decoded. `source_lines[n]` is the file line of `commands[n]`.
    """
    is_text = path.lower().endswith(".drive")
    commands = []
    source_lines = []
    with open(path, encoding="utf-8-sig") as handle:
        for number, raw_line in enumerate(handle, start=1):
            line = raw_line.strip()
            if not line or line.startswith("#") or (not is_text and line.startswith("//")):
                continue
            if is_text:
                commands.append(line)
            else:
                try:
                    commands.append(json.loads(line))
                except json.JSONDecodeError as problem:
                    print(f"{path} line {number}: {problem}", file=sys.stderr)
                    sys.exit(EXIT_TIMEOUT)
            source_lines.append(number)
    return commands, source_lines


def send_commands(arguments, commands, origin=None):
    """Sends commands as one array, then optionally waits."""
    reply = call(arguments.port, "drive/send", commands, origin)
    print(json.dumps(reply, indent=2))
    if arguments.wait:
        sent_ids = reply.get("ids", []) if isinstance(reply, dict) else []
        finish_wait(arguments, game_was_reachable=True, sent_ids=sent_ids)


def print_read_results(results):
    """Prints one line for each finished command that read a value or could not read one.

    A result with a `value` prints `<text> = <compact JSON value>`. A result with a
    `message` that is a read (its text starts with `read ` or is JSON with "command":"read") and
    is still ok prints `<text>: <message>`, the case of a check that returned an error.
    """
    for result in results:
        text = result.get("text", "")
        if "value" in result:
            value = json.dumps(result["value"], separators=(",", ":"), ensure_ascii=False)
            print(f"{text} = {value}")
        elif result.get("outcome") == "ok" and result.get("message") and is_read_text(text):
            print(f"{text}: {result['message']}")


def is_read_text(text):
    """True when a result's command text is a `read` command, written as text or as JSON."""
    stripped = text.strip()
    try:
        parsed = json.loads(stripped)
    except ValueError:
        words = stripped.split()
        if words[:1] == ["always"]:
            words = words[1:]
        return words[:1] == ["read"]
    return isinstance(parsed, dict) and parsed.get("command") == "read"


def strip_text_comment(line):
    """Cuts a trailing `# comment` that is outside double quotes, like the game's parser."""
    in_string = False
    escaped = False
    for index, character in enumerate(line):
        if in_string:
            if escaped:
                escaped = False
            elif character == "\\":
                escaped = True
            elif character == '"':
                in_string = False
        elif character == '"':
            in_string = True
        elif character == "#":
            return line[:index]
    return line


def state_command_path(text):
    """Returns ("save" or "load", path) for a `save_state` or `load_state` command text, else None.

    The text is a .drive line such as `save_state saves/ledge.sav` (a path may be in double
    quotes), or JSON with "command" and "path".
    """
    stripped = text.strip()
    try:
        parsed = json.loads(stripped)
    except ValueError:
        words = stripped.split(None, 2 if stripped.split()[:1] == ["always"] else 1)
        if words[:1] == ["always"]:
            words = words[1:]
        if len(words) == 2 and words[0] in ("save_state", "load_state"):
            path = strip_text_comment(words[1]).strip()
            if path.startswith("path="):
                path = path[len("path="):].strip()
            if path.startswith('"'):
                try:
                    path = json.loads(path)
                except ValueError:
                    pass
            return words[0].split("_")[0], path
        return None
    if isinstance(parsed, dict) and parsed.get("command") in ("save_state", "load_state"):
        return parsed["command"].split("_")[0], str(parsed.get("path", ""))
    return None


PAST_TENSE = {"save": "saved", "load": "loaded"}


def print_state_results(results):
    """Prints `ok saved PATH` or `ok loaded PATH` for each finished save or load.

    A failed one prints `failed to save PATH: <message>` to standard error.
    """
    for result in results:
        found = state_command_path(result.get("text", ""))
        if found is None:
            continue
        verb, path = found
        if result.get("outcome") == "ok":
            print(f"ok {PAST_TENSE[verb]} {path}")
        elif result.get("outcome") == "failed":
            print(f"failed to {verb} {path}: {result.get('message')}", file=sys.stderr)


def finish_wait(arguments, game_was_reachable=False, sent_ids=()):
    """Calls drive/wait, prints its reply, and exits 1 when it timed out.

    With ids it waits for those commands, otherwise for an idle driver. Once the game has
    answered at least once (in the call that sent the commands), a later loss of the connection
    means it exited, for example after a quit command. That prints {"game_exited": true} and
    exits 0.
    """
    parameters = {"timeout_seconds": arguments.timeout}
    if sent_ids:
        parameters["ids"] = list(sent_ids)
    try:
        # The game holds the reply until the wait ends, so the connection must outlast it.
        reply = call(arguments.port, "drive/wait", parameters, timeout=arguments.timeout + 5)
    except DriverUnreachable:
        if not game_was_reachable:
            raise
        print(json.dumps({"game_exited": True}))
        sys.exit(0)
    print(json.dumps(reply, indent=2))
    results = reply.get("results", [])
    print_read_results(results)
    print_state_results(results)
    for missing in reply.get("missing", []):
        print(f"command {missing.get('id')}: {missing.get('reason')}", file=sys.stderr)
    if not reply.get("done"):
        pending = reply.get("pending", [])
        what = f"commands still pending: {pending}" if pending else "the driver was not idle"
        print(f"timed out after {arguments.timeout} seconds; {what}", file=sys.stderr)
        sys.exit(EXIT_TIMEOUT)


def build_parser():
    """Builds the argument parser."""
    parser = argparse.ArgumentParser(
        description=(
            "Drive a Bevy game running bevy_input_driver. The game must be launched with "
            "--drive-port <port> (matching --port here), or the driver stays idle."
        ),
        epilog=(
            "exit codes: 0 success (also when the game exited while waiting, after printing "
            '{"game_exited": true}), 1 timeout or bad input, 2 game unreachable at start, '
            "3 error reply from the game"
        ),
    )
    parser.add_argument("--port", type=int, default=15702)
    commands = parser.add_subparsers(dest="action", required=True)

    send = commands.add_parser("send", help="send JSON commands or .drive text lines")
    send.add_argument(
        "commands",
        nargs="+",
        help="a JSON command object or array (starts with { or [), or one .drive text line "
        "such as 'key_tap Space'",
    )
    send.add_argument(
        "--wait", action="store_true", help="wait until the sent commands finish (drive/wait)"
    )
    send.add_argument("--timeout", type=float, default=30.0)

    send_file = commands.add_parser("send-file", help="send a .jsonl or .drive file")
    send_file.add_argument("path")
    send_file.add_argument(
        "--wait", action="store_true", help="wait until the sent commands finish (drive/wait)"
    )
    send_file.add_argument("--timeout", type=float, default=30.0)

    commands.add_parser("status", help="print driver status")
    commands.add_parser("clear", help="empty the queue and release held input")

    listing = commands.add_parser(
        "list", help="list the checks, targets, states, and named entities the game offers"
    )
    listing.add_argument(
        "section",
        nargs="?",
        choices=sorted(set(LIST_SECTIONS) | set(LIST_ALIASES)),
        help="show only this section (default: all); entities and named_entities are the same",
    )
    listing.add_argument(
        "--json",
        action="store_true",
        help="print the raw reply; with a section word, only that section",
    )

    wait = commands.add_parser("wait", help="wait until the driver is idle (drive/wait)")
    wait.add_argument("--timeout", type=float, default=30.0)
    return parser


def collect_send_commands(raw_arguments):
    """Flattens each argument into one command list.

    An argument starting with { or [ is JSON (an object or an array). Any other argument is one
    .drive text line and goes through as a string for the game to parse.
    """
    commands = []
    for raw in raw_arguments:
        if not raw.lstrip().startswith(("{", "[")):
            commands.append(raw)
            continue
        try:
            parsed = json.loads(raw)
        except json.JSONDecodeError as problem:
            print(f"invalid JSON argument {raw!r}: {problem}", file=sys.stderr)
            sys.exit(EXIT_TIMEOUT)
        commands.extend(parsed if isinstance(parsed, list) else [parsed])
    return commands


def format_table(header, rows):
    """Returns the header and rows as left-aligned text lines with two spaces between columns."""
    table = [header] + rows
    widths = [max(len(row[column]) for row in table) for column in range(len(header))]
    return [
        "  ".join(cell.ljust(width) for cell, width in zip(row, widths)).rstrip()
        for row in table
    ]


def dash_if_empty(value):
    """Shows a null (or empty) value as a dash."""
    return "-" if value is None or value == "" else str(value)


def print_list_section(name, reply):
    """Prints one section of a drive/list reply as a table."""
    entries = reply.get(LIST_SECTIONS[name], [])
    if name in ("checks", "targets"):
        header = ["NAME", "FROM", "TAKES", "DESCRIPTION"]
        rows = [
            [
                entry["name"],
                entry["source"].replace("_", " "),
                entry.get("takes") or ("yes" if entry.get("takes_arguments") else "-"),
                dash_if_empty(entry.get("description")),
            ]
            for entry in entries
        ]
    elif name == "states":
        header = ["NAME", "CURRENT", "VALUES"]
        rows = [
            [
                entry["name"],
                dash_if_empty(entry.get("current")),
                dash_if_empty(", ".join(entry["values"]) if entry.get("values") else None),
            ]
            for entry in entries
        ]
    else:
        header = ["NAME", "ENTITY", "PARENT", "DISABLED"]
        rows = [
            [
                entry["name"],
                str(entry["entity"]),
                dash_if_empty(entry.get("parent")),
                "yes" if entry.get("disabled") else "no",
            ]
            for entry in entries
        ]
    print("\n".join(format_table(header, rows)))
    omitted = reply.get("named_entities_omitted", 0)
    if name == "entities" and omitted > 0:
        print(f"{omitted} more not shown")


def list_offerings(arguments):
    """Calls drive/list and prints the reply as tables, or as raw JSON with --json."""
    section = LIST_ALIASES.get(arguments.section, arguments.section)
    parameters = {"only": LIST_SECTIONS[section]} if section else None
    reply = call(arguments.port, "drive/list", parameters)
    if arguments.json:
        print(json.dumps(reply, indent=2))
        return
    names = [section] if section else list(LIST_SECTIONS)
    for position, name in enumerate(names):
        if position > 0:
            print()
        if len(names) > 1:
            print(name.upper())
        print_list_section(name, reply)


def run(arguments):
    """Runs the chosen action."""
    if arguments.action == "send":
        send_commands(arguments, collect_send_commands(arguments.commands))
    elif arguments.action == "send-file":
        commands, source_lines = read_commands_from_file(arguments.path)
        send_commands(arguments, commands, (arguments.path, source_lines))
    elif arguments.action == "status":
        print(json.dumps(call(arguments.port, "drive/status"), indent=2))
    elif arguments.action == "clear":
        print(json.dumps(call(arguments.port, "drive/clear"), indent=2))
    elif arguments.action == "list":
        list_offerings(arguments)
    elif arguments.action == "wait":
        finish_wait(arguments)


def main():
    """Entry point."""
    arguments = build_parser().parse_args()
    try:
        run(arguments)
    except DriverTimeout as problem:
        print(str(problem), file=sys.stderr)
        sys.exit(EXIT_TIMEOUT)
    except DriverUnreachable as problem:
        print(str(problem), file=sys.stderr)
        sys.exit(EXIT_UNREACHABLE)


if __name__ == "__main__":
    main()
