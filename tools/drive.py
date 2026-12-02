#!/usr/bin/env python3
"""Command line helper for the bevy_input_driver BRP methods (Python 3 standard library only)."""

import argparse
import json
import os
import re
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

EXIT_TIMEOUT = 1
EXIT_UNREACHABLE = 2
EXIT_BRP_ERROR = 3
DEFAULT_PORT = 15702
SESSION_PATH = Path(".drive") / "session.json"
LOG_PATH = Path(".drive") / "game.log"
# Seconds a freshly started game gets to open its port before launch kills it and tries once more.
PORT_OPEN_SECONDS = 15.0
WINDOWS = sys.platform == "win32"
# The `list` subcommand's section words and the keys of the drive/list reply they map to.
LIST_SECTIONS = {
    "checks": "checks",
    "targets": "targets",
    "states": "states",
    "entities": "named_entities",
    "commands": "commands",
    "methods": "methods",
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
    parser.add_argument(
        "--port",
        type=int,
        default=None,
        help="the game's drive port (default: the port in .drive/session.json, else 15702)",
    )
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

    status = commands.add_parser("status", help="print driver status as short text")
    status.add_argument("--json", action="store_true", help="print the raw drive/status JSON")
    commands.add_parser("clear", help="empty the queue and release held input")

    listing = commands.add_parser(
        "list",
        help="list the checks, targets, states, named entities, script commands, and game "
        "methods the game offers",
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
    add_launcher_parsers(commands)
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


def format_command_fields(fields: list) -> str:
    """Shows a command's fields as one text: positional ones first, optional ones in brackets."""
    ordered = sorted(fields, key=lambda field: not field.get("positional"))
    texts = [
        field["name"] if field.get("required") else f"[{field['name']}]" for field in ordered
    ]
    return " ".join(texts) if texts else "-"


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
    elif name == "commands":
        header = ["NAME", "FIELDS", "EXAMPLE"]
        rows = [
            [entry["name"], format_command_fields(entry.get("fields", [])), entry["example"]]
            for entry in entries
        ]
    elif name == "methods":
        header = ["NAME", "DESCRIPTION"]
        rows = [
            [entry["name"], dash_if_empty(entry.get("description"))] for entry in entries
        ]
    else:
        header = ["NAME", "ENTITY", "PARENT", "DISABLED", "COMPONENTS"]
        rows = [
            [
                entry["name"],
                str(entry["entity"]),
                dash_if_empty(entry.get("parent")),
                "yes" if entry.get("disabled") else "no",
                format_components(entry),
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
    names = [section] if section else [name for name in LIST_SECTIONS if name != "commands"]
    for position, name in enumerate(names):
        if position > 0:
            print()
        if len(names) > 1:
            print(name.upper())
        print_list_section(name, reply)
    if not section:
        count = len(reply.get("commands") or [])
        print()
        print(f'{count} script commands: run "drive.py list commands" to see them')


STATUS_KEY_WIDTH = 12


def status_line(key: str, value) -> str:
    """Returns one `key  value` line of the status text, with the value column aligned."""
    return f"{key:<{STATUS_KEY_WIDTH}}{value}"


def format_waiting(waiting: dict) -> str:
    """Shows the active wait as one text: the command as written, or its name, and what is left."""
    text = waiting.get("text") or waiting.get("command", "wait")
    if waiting.get("seconds_left") is not None:
        text += f" ({waiting['seconds_left']:.1f}s left)"
    elif waiting.get("frames_left") is not None:
        text += f" ({waiting['frames_left']} frames left)"
    return text


def format_status_lines(status: dict, states: list | None) -> list[str]:
    """Turns a drive/status reply into the short text lines `drive.py status` prints.

    `states` is the `states` list of drive/list, or None when it could not be read, which leaves
    the states line out. A field the reply lacks leaves its line out too.
    """
    lines = []
    if "frame_count" in status:
        lines.append(status_line("frame", status["frame_count"]))
    size = status.get("window_size")
    window = "none" if not size else f"{size[0]}x{size[1]}"
    window += f" minimized={str(bool(status.get('window_minimized'))).lower()}"
    if status.get("window_os_focused") is not None:
        window += f" focused={str(status['window_os_focused']).lower()}"
    lines.append(status_line("window", window))
    fixed_step = status.get("fixed_step_milliseconds")
    fixed_step_text = "none" if fixed_step is None else f"{fixed_step}ms"
    lines.append(
        status_line(
            "time",
            f"paused={str(bool(status.get('paused'))).lower()} speed={status.get('speed', 0)} "
            f"fixed_step={fixed_step_text}",
        )
    )
    seed = status.get("seed")
    lines.append(status_line("seed", "none" if seed is None else seed))
    queued = status.get("queue_length", 0)
    queue = f"{'idle' if status.get('idle') else 'busy'} ({queued} queued)"
    if status.get("script_loaded"):
        queue += f" script={status['script_loaded']}"
    lines.append(status_line("queue", queue))
    if status.get("waiting"):
        lines.append(status_line("waiting", format_waiting(status["waiting"])))
    if status.get("render_ready"):
        lines.append(status_line("ready", "yes"))
    else:
        pending = status.get("pipelines_pending", 0)
        lines.append(status_line("ready", f"no ({pending} pipelines pending)"))
    if states is not None:
        shown = ", ".join(
            f"{entry['name']}={dash_if_none(entry.get('current'))}" for entry in states
        )
        lines.append(status_line("states", shown or "none"))
    failed = {
        key: value
        for key, value in status.items()
        if (key.endswith("_failed") or key == "commands_skipped")
        and isinstance(value, int)
        and value > 0
    }
    errors = status.get("errors") or []
    if not failed and not errors:
        lines.append(status_line("failures", "none"))
    if failed:
        counts = " ".join(f"{key}={value}" for key, value in failed.items())
        lines.append(status_line("failures", counts))
    for position, message in enumerate(errors):
        lines.append(status_line("errors" if position == 0 else "", message))
    for position, pipeline in enumerate(status.get("failed_pipelines") or []):
        label = pipeline.get("label") or "unnamed pipeline"
        first_line = (pipeline.get("error") or "").strip().splitlines()[:1]
        detail = f": {first_line[0][:80]}" if first_line else ""
        lines.append(status_line("pipelines" if position == 0 else "", f"failed {label}{detail}"))
    if status.get("real_input_blocked"):
        lines.append(status_line("input", "real input blocked"))
    saved = len(status.get("screenshots_saved") or [])
    pending_screenshots = len(status.get("pending_screenshots") or [])
    if saved or pending_screenshots:
        lines.append(
            status_line("screenshots", f"{saved} saved, {pending_screenshots} pending")
        )
    return lines


def format_components(entry: dict) -> str:
    """Shows a named entity's components as one text, ending in `+N more` when some were left out."""
    names = list(entry.get("components") or [])
    omitted = entry.get("components_omitted") or 0
    if omitted > 0:
        names.append(f"+{omitted} more")
    return dash_if_empty(", ".join(names))


def dash_if_none(value) -> str:
    """Shows a null value as the word none."""
    return "none" if value is None else str(value)


def print_status_text(status: dict, states: list | None) -> None:
    """Prints the short status text."""
    print("\n".join(format_status_lines(status, states)))


def read_states(port, timeout: float = 10) -> list | None:
    """Returns the states list of drive/list, or None on any failure.

    It does not use call(): that prints an error reply and exits, and the status text is still
    useful without the optional states line.
    """
    body = {"jsonrpc": "2.0", "id": 1, "method": "drive/list", "params": {"only": "states"}}
    request = urllib.request.Request(
        f"http://127.0.0.1:{port}/",
        data=json.dumps(body).encode("utf-8"),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            reply = json.load(response)
    except (OSError, ValueError):
        return None
    result = reply.get("result") if isinstance(reply, dict) else None
    states = result.get("states") if isinstance(result, dict) else None
    return states if isinstance(states, list) else None


def show_status(arguments) -> None:
    """Prints drive/status as short text, or as raw JSON with --json."""
    status = call(arguments.port, "drive/status")
    if arguments.json:
        print(json.dumps(status, indent=2))
        return
    print_status_text(status, read_states(arguments.port))


class LaunchError(Exception):
    """Raised when the game cannot be started or never became ready."""


class PortNeverOpened(LaunchError):
    """Raised when the game is alive but its port accepts no connection in time."""


def add_launcher_parsers(commands):
    """Adds the `launch` and `quit` subcommands."""
    launch = commands.add_parser(
        "launch", help="build and start the game off screen, then wait until it is ready"
    )
    what = launch.add_mutually_exclusive_group()
    what.add_argument("--bin", help="cargo binary to build and run")
    what.add_argument("--example", help="cargo example to build and run")
    what.add_argument("--game", help="path of a game executable (no build)")
    launch.add_argument("--features", help="cargo features to build with")
    launch.add_argument("--release", action="store_true", help="build in release mode")
    launch.add_argument("--seed", type=int, help="pass --seed N to the game")
    launch.add_argument(
        "--port", dest="game_port", type=int, help="drive port (default: a free port)"
    )
    launch.add_argument(
        "--on-screen",
        action="store_true",
        help="show the window: the game gets no --drive-off-screen flag (it is not given "
        "--drive-on-screen either; add that after -- if the game needs it)",
    )
    launch.add_argument(
        "--timeout", type=float, default=60.0, help="seconds to wait for the game to be ready"
    )
    launch.add_argument(
        "--replace", action="store_true", help="quit a game that is already in the session first"
    )
    launch.add_argument("--json", action="store_true", help="print the result as one JSON object")
    quitting = commands.add_parser(
        "quit",
        help="quit the launched game; exits with the game's exit code (else its verdict), "
        "or 1 if it had to be killed",
    )
    quitting.add_argument(
        "--timeout", type=float, default=10.0, help="seconds to wait before killing the game"
    )
    quitting.add_argument("--json", action="store_true", help="print the result as JSON")


# Process helpers. On Windows os.kill must never be used: any signal terminates the process.


def _kernel32():
    """Returns kernel32 with the argument types the process helpers need (Windows only)."""
    import ctypes
    from ctypes import wintypes

    kernel = ctypes.WinDLL("kernel32")
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel.GetExitCodeProcess.argtypes = [wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD)]
    kernel.WaitForSingleObject.restype = wintypes.DWORD
    kernel.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
    kernel.TerminateProcess.argtypes = [wintypes.HANDLE, wintypes.UINT]
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    return kernel


STILL_ACTIVE = 259
PROCESS_TERMINATE = 0x0001
SYNCHRONIZE = 0x00100000
PROCESS_QUERY_LIMITED_INFORMATION = 0x1000


def _windows_exit_code(kernel, handle):
    """Returns the exit code behind a process handle, or None when it cannot be read."""
    import ctypes
    from ctypes import wintypes

    code = wintypes.DWORD()
    if kernel.GetExitCodeProcess(handle, ctypes.byref(code)):
        return code.value
    return None


def is_process_alive(pid):
    """True when a process with this id is running."""
    if WINDOWS:
        kernel = _kernel32()
        handle = kernel.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
        if not handle:
            return False
        try:
            return _windows_exit_code(kernel, handle) == STILL_ACTIVE
        finally:
            kernel.CloseHandle(handle)
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True


def kill_process(pid):
    """Ends a process at once (TerminateProcess on Windows, SIGKILL elsewhere)."""
    if WINDOWS:
        kernel = _kernel32()
        handle = kernel.OpenProcess(PROCESS_TERMINATE, False, pid)
        if handle:
            kernel.TerminateProcess(handle, 1)
            kernel.CloseHandle(handle)
        return
    import signal

    try:
        os.kill(pid, signal.SIGKILL)
    except ProcessLookupError:
        pass


def open_exit_handle(pid):
    """On Windows, opens a handle that can wait for the process and read its exit code, else None.

    Open it before asking the game to quit, so the exit code stays readable.
    """
    if not WINDOWS:
        return None
    return _kernel32().OpenProcess(SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, False, pid) or None


def wait_for_exit_code(handle, seconds):
    """Waits for the process behind the handle. Returns its exit code, or None on a timeout."""
    kernel = _kernel32()
    if kernel.WaitForSingleObject(handle, int(seconds * 1000)) != 0:
        return None
    return _windows_exit_code(kernel, handle)


def close_exit_handle(handle):
    """Closes a handle from open_exit_handle."""
    if handle:
        _kernel32().CloseHandle(handle)


def wait_until_gone(pid, seconds):
    """Polls until the process has ended. Returns False when it is still alive after `seconds`."""
    deadline = time.monotonic() + seconds
    while is_process_alive(pid):
        if time.monotonic() >= deadline:
            return False
        time.sleep(0.1)
    return True


# Plain functions (no game needed) that the tests cover.


def pick_free_port():
    """Asks the OS for a free port on 127.0.0.1 and returns it."""
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def build_game_args(port, seed, on_screen, extra):
    """Returns the game's argument list (without the executable)."""
    args = ["--drive-port", str(port)]
    if seed is not None:
        args += ["--seed", str(seed)]
    if not on_screen:
        args.append("--drive-off-screen")
    return args + list(extra)


def find_executables(lines, kind, name):
    """Returns the distinct executables named by `compiler-artifact` messages.

    `lines` are the JSON lines of `cargo build --message-format=json`. `kind` is "bin" or
    "example", and `name` limits the match to one target (None takes any of that kind).
    """
    found = []
    for line in lines:
        try:
            message = json.loads(line)
        except ValueError:
            continue
        if not isinstance(message, dict) or message.get("reason") != "compiler-artifact":
            continue
        target = message.get("target") or {}
        executable = message.get("executable")
        if not executable or kind not in target.get("kind", []):
            continue
        if name is not None and target.get("name") != name:
            continue
        if executable not in found:
            found.append(executable)
    return found


def verdict_from_status(status):
    """Returns 1 when any `*_failed` counter in a drive/status reply is above 0, else 0."""
    for key, value in status.items():
        if key.endswith("_failed") and isinstance(value, int) and value > 0:
            return 1
    return 0


def status_is_ready(status):
    """True when drive/status says the first frame was drawn."""
    return status.get("render_ready") is True and (status.get("render_frame_count") or 0) >= 1


def utc_timestamp():
    """Returns the current time as ISO 8601 UTC text."""
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def clean_path(path):
    """Returns an absolute path with `..` and `.` parts folded away."""
    return os.path.normpath(os.path.abspath(str(path)))


def session_record(pid, port, seed, exe, args, log, cwd):
    """Returns the session file's content (version 1)."""
    return {
        "version": 1,
        "pid": pid,
        "port": port,
        "seed": seed,
        "exe": clean_path(exe),
        "args": list(args),
        "log": clean_path(log),
        "started_at": utc_timestamp(),
        "cwd": clean_path(cwd),
    }


def write_session(record, path=SESSION_PATH):
    """Writes the session file, creating its folder."""
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(record, indent=2) + "\n", encoding="utf-8")


def read_session(path=SESSION_PATH):
    """Returns the session record, or None when there is no usable file."""
    try:
        record = json.loads(path.read_text(encoding="utf-8"))
    except FileNotFoundError:
        return None
    except (OSError, ValueError):
        record = None
    if not isinstance(record, dict) or not isinstance(record.get("pid"), int) or not isinstance(
        record.get("port"), int
    ):
        print(f"ignoring {path}: it is not a valid session file", file=sys.stderr)
        return None
    return record


def remove_session(path=SESSION_PATH):
    """Deletes the session file if it exists."""
    try:
        path.unlink()
    except FileNotFoundError:
        pass


def check_session(session, alive, status_of):
    """Returns ("ok", ""), ("stale", why), or ("silent", why) for a session record.

    Stale means the game is gone or the port now belongs to another process. Silent means the
    process is alive but its port does not answer (it may be busy or still starting).
    """
    pid, port = session["pid"], session["port"]
    name = f"the game from {SESSION_PATH.as_posix()} (pid {pid})"
    if not alive(pid):
        return "stale", f"{name} is gone"
    status = status_of(port)
    if status is None:
        return "silent", f"{name} is running but port {port} does not answer"
    if status.get("pid") != pid:
        other = status.get("pid")
        return "stale", f"port {port} now answers with pid {other if other is not None else 'none'}, not pid {pid}"
    return "ok", ""


def resolve_port(explicit, path=SESSION_PATH, alive=is_process_alive, status_of=None):
    """Returns the port to use: the explicit one, the session's, or the default 15702.

    A stale session file is removed and ends the run with a message.
    """
    if explicit is not None:
        return explicit
    session = read_session(path)
    if session is None:
        return DEFAULT_PORT
    kind, why = check_session(session, alive, status_of or try_status)
    if kind == "stale":
        remove_session(path)
        print(f"{why}; run drive.py launch again", file=sys.stderr)
        sys.exit(EXIT_UNREACHABLE)
    return session["port"]


def log_tail(path, count=20):
    """Returns the last `count` lines of a text file (empty text when unreadable)."""
    try:
        lines = Path(path).read_text(encoding="utf-8", errors="replace").splitlines()
    except OSError:
        return ""
    return "\n".join(lines[-count:])


def try_status(port, timeout=2.0):
    """Returns the drive/status reply, or None when the game does not answer properly."""
    try:
        reply = call(port, "drive/status", timeout=timeout)
    except (DriverUnreachable, DriverTimeout, ValueError, SystemExit):
        return None
    return reply if isinstance(reply, dict) else None


def port_accepts_connections(port):
    """True when something accepts a TCP connection on 127.0.0.1:port."""
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=0.5):
            return True
    except OSError:
        return False


# Launching and quitting.


def cargo_build_command(arguments):
    """Returns the cargo command that builds the chosen target."""
    command = ["cargo", "build", "--message-format=json-render-diagnostics"]
    if arguments.bin:
        command += ["--bin", arguments.bin]
    if arguments.example:
        command += ["--example", arguments.example]
    if arguments.features:
        command += ["--features", arguments.features]
    if arguments.release:
        command.append("--release")
    return command


def build_game(arguments):
    """Builds the game with cargo and returns the executable's path."""
    try:
        process = subprocess.Popen(
            cargo_build_command(arguments),
            stdout=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            errors="replace",
        )
    except OSError as problem:
        raise LaunchError(f"cannot run cargo ({problem}); is it installed and on PATH?") from problem
    lines = list(process.stdout)
    code = process.wait()
    if code != 0:
        raise LaunchError(f"cargo build failed with exit code {code}; the messages are above")
    kind = "example" if arguments.example else "bin"
    name = arguments.example or arguments.bin
    found = find_executables(lines, kind, name)
    if len(found) != 1:
        raise LaunchError(
            f"cargo build made {len(found)} executables, so I cannot tell which one is the game; "
            "choose one with --bin or --example, or give a path with --game"
        )
    return Path(found[0])


def spawn_game(exe, args, log_path):
    """Starts the game detached from this script, with its output in the log file."""
    log_path.parent.mkdir(parents=True, exist_ok=True)
    options = {}
    if WINDOWS:
        # DETACHED_PROCESS: closing the launcher's console must not end the game.
        options["creationflags"] = subprocess.CREATE_NEW_PROCESS_GROUP | 0x00000008
    else:
        options["start_new_session"] = True
    with open(log_path, "wb") as log:
        return subprocess.Popen(
            [str(exe)] + args,
            stdin=subprocess.DEVNULL,
            stdout=log,
            stderr=subprocess.STDOUT,
            cwd=os.getcwd(),
            **options,
        )


def wait_until_ready(process, port, timeout, log_path, check_port):
    """Polls until the spawned game reports itself ready. Returns the seconds it took."""
    start = time.monotonic()
    connected = False
    other_pid = None
    while True:
        code = process.poll()
        if code is not None:
            raise LaunchError(
                f"the game exited with code {code} before it was ready. "
                f"Last lines of {log_path.as_posix()}:\n{log_tail(log_path)}"
            )
        elapsed = time.monotonic() - start
        if not connected:
            connected = port_accepts_connections(port)
            if not connected and check_port and elapsed >= PORT_OPEN_SECONDS:
                raise PortNeverOpened(
                    f"the game is running but port {port} accepted no connection in "
                    f"{PORT_OPEN_SECONDS:g} seconds"
                )
        if connected:
            status = try_status(port)
            if status is not None:
                if status.get("pid") == process.pid:
                    if status_is_ready(status):
                        return elapsed
                else:
                    other_pid = status.get("pid")
        if elapsed >= timeout:
            if other_pid is not None:
                raise LaunchError(
                    f"port {port} answers with pid {other_pid}, not the game's pid {process.pid}"
                )
            raise LaunchError(
                f"the game was not ready after {timeout:g} seconds (it must draw its first frame)"
            )
        time.sleep(0.25)


def stop_process(process):
    """Kills a spawned game that is still running."""
    if process.poll() is None:
        kill_process(process.pid)
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            pass


def send_quit(port):
    """Sends the quit command. A game that exits before replying is fine."""
    try:
        call(port, "drive/send", ["quit"], timeout=5)
    except (DriverUnreachable, DriverTimeout):
        pass


def stop_game(session, timeout):
    """Quits the session's game and returns {"pid", "exit_code", "verdict", "killed"}.

    The exit code is read on Windows only. Elsewhere it is None and `verdict` (0 or 1, from the
    last status) stands in for it. The session file is removed at the end.
    """
    pid, port = session["pid"], session["port"]
    status = try_status(port)
    verdict = verdict_from_status(status) if status else None
    handle = open_exit_handle(pid)
    exit_code = None
    try:
        send_quit(port)
        if handle:
            exit_code = wait_for_exit_code(handle, timeout)
            exited = exit_code is not None
        else:
            exited = wait_until_gone(pid, timeout)
        if not exited:
            kill_process(pid)
    finally:
        close_exit_handle(handle)
        remove_session()
    if exit_code is not None:
        verdict = 1 if exit_code else 0
    return {"pid": pid, "exit_code": exit_code, "verdict": verdict, "killed": not exited}


def quit_game(arguments):
    """The `quit` subcommand."""
    session = None if arguments.port is not None else read_session()
    port = resolve_port(arguments.port)
    if session is None:
        send_quit(port)
        print(f"ok quit sent to port {port} (no session, so the exit was not tracked)")
        return
    result = stop_game(session, arguments.timeout)
    code = quit_exit_status(result)
    if arguments.json:
        print(json.dumps(dict(result, ok=code == 0)))
    else:
        print(quit_message(result, arguments.timeout))
    if code:
        sys.exit(code)


def quit_message(result, timeout):
    """Returns the line `quit` prints. Only a game that ended with code 0 gets the `ok` prefix."""
    if result["killed"]:
        return f"killed pid={result['pid']} after {timeout:g}s"
    if result["exit_code"] is not None:
        if result["exit_code"] == 0:
            return "ok quit exit_code=0"
        return f"quit exit_code={result['exit_code']} (the game reported a failure)"
    verdict = "unknown" if result["verdict"] is None else result["verdict"]
    if verdict in (0, "unknown"):
        return f"ok quit verdict={verdict} (exit code not readable on this OS)"
    return f"quit verdict={verdict} (exit code not readable on this OS; the driver's verdict)"


def unreachable_hint(explicit_port, session_exists, cwd):
    """Returns a hint for the unreachable message when the default port was used without a session."""
    if explicit_port is not None or session_exists:
        return ""
    return f"\nno {SESSION_PATH.as_posix()} in {cwd}; run drive.py launch here, or pass --port"


def quit_exit_status(result):
    """Returns drive.py's exit code for a stop_game result.

    1 when the game had to be killed. Else the game's own exit code when it was read, else the
    verdict from the last status (0 when unknown).
    """
    if result["killed"]:
        return 1
    if result["exit_code"] is not None:
        return result["exit_code"]
    return result["verdict"] or 0


def clear_old_session(arguments):
    """Handles a session file left from an earlier launch: removes it, refuses, or replaces it."""
    session = read_session()
    if session is None:
        return
    kind, why = check_session(session, is_process_alive, try_status)
    if kind == "stale":
        remove_session()
        print(f"removed the old session file: {why}", file=sys.stderr)
        return
    if not arguments.replace:
        raise LaunchError(
            f"a game is already running (pid {session['pid']}, port {session['port']}); "
            "run drive.py quit first, or launch again with --replace"
        )
    stop_game(session, 10.0)
    print(f"stopped the old game (pid {session['pid']})", file=sys.stderr)


def start_game(arguments, exe):
    """Spawns the game (one retry on a new port when a picked port never opens).

    Returns (record, ready_after_seconds). Kills the game when it does not become ready.
    """
    picked = arguments.game_port is None
    for attempt in (1, 2):
        port = pick_free_port() if picked else arguments.game_port
        args = build_game_args(port, arguments.seed, arguments.on_screen, arguments.extra)
        process = spawn_game(exe, args, LOG_PATH)
        try:
            ready_after = wait_until_ready(process, port, arguments.timeout, LOG_PATH, picked)
        except PortNeverOpened as problem:
            stop_process(process)
            if picked and attempt == 1:
                print(f"{problem}; trying once more with a new port", file=sys.stderr)
                continue
            raise
        except BaseException:
            stop_process(process)
            raise
        record = session_record(
            process.pid, port, arguments.seed, exe, args, LOG_PATH.resolve(), Path.cwd()
        )
        return record, ready_after
    raise LaunchError("the game never opened its port")  # not reached


def launch_game(arguments):
    """The `launch` subcommand."""
    try:
        clear_old_session(arguments)
    except LaunchError as problem:
        print(f"launch refused: {problem}", file=sys.stderr)
        sys.exit(1)
    try:
        exe = Path(arguments.game).resolve() if arguments.game else build_game(arguments)
        record, ready_after = start_game(arguments, exe)
    except LaunchError as problem:
        remove_session()
        print(f"launch failed: {problem}", file=sys.stderr)
        sys.exit(1)
    write_session_or_kill(record)
    if arguments.json:
        result = dict(record, ready_after=round(ready_after, 1), session=SESSION_PATH.as_posix())
        print(json.dumps(result))
    else:
        seed = "none" if record["seed"] is None else record["seed"]
        print(
            f"ok launched pid={record['pid']} port={record['port']} seed={seed} "
            f"ready_after={ready_after:.1f}s session={SESSION_PATH.as_posix()}"
        )


def run(arguments):
    """Runs the chosen action."""
    if arguments.action == "send":
        send_commands(arguments, collect_send_commands(arguments.commands))
    elif arguments.action == "send-file":
        commands, source_lines = read_commands_from_file(arguments.path)
        send_commands(arguments, commands, (arguments.path, source_lines))
    elif arguments.action == "status":
        show_status(arguments)
    elif arguments.action == "clear":
        print(json.dumps(call(arguments.port, "drive/clear"), indent=2))
    elif arguments.action == "list":
        list_offerings(arguments)
    elif arguments.action == "wait":
        finish_wait(arguments)
    elif arguments.action == "launch":
        launch_game(arguments)
    elif arguments.action == "quit":
        quit_game(arguments)


def split_extra_arguments(argv):
    """Splits `launch` arguments at the first `--`: returns (own arguments, extra game arguments).

    Only the `launch` subcommand takes extra arguments: the subcommand is the first token after
    the global options (`--port N`).
    """
    index = 0
    while index < len(argv) and argv[index].startswith("-") and argv[index] != "--":
        index += 2 if argv[index] == "--port" else 1
    if index < len(argv) and argv[index] == "launch" and "--" in argv[index:]:
        cut = argv.index("--", index)
        return argv[:cut], argv[cut + 1 :]
    return argv, []


def apply_global_port(arguments):
    """Lets a global `--port` stand in for `launch --port`; the launch option wins."""
    if arguments.action == "launch" and arguments.game_port is None:
        arguments.game_port = arguments.port


def write_session_or_kill(
    record, writer=write_session, killer=kill_process, remover=remove_session
):
    """Writes the session file. If that fails or is interrupted, kills the game and cleans up."""
    try:
        writer(record)
    except BaseException:
        killer(record["pid"])
        remover()
        raise


def main():
    """Entry point."""
    own, extra = split_extra_arguments(sys.argv[1:])
    arguments = build_parser().parse_args(own)
    arguments.extra = extra
    apply_global_port(arguments)
    hint = ""
    try:
        if arguments.action not in ("launch", "quit"):
            hint = unreachable_hint(arguments.port, SESSION_PATH.exists(), Path.cwd())
            arguments.port = resolve_port(arguments.port)
        run(arguments)
    except KeyboardInterrupt:
        print("interrupted", file=sys.stderr)
        sys.exit(130)
    except DriverTimeout as problem:
        print(str(problem), file=sys.stderr)
        sys.exit(EXIT_TIMEOUT)
    except DriverUnreachable as problem:
        print(f"{problem}{hint}", file=sys.stderr)
        sys.exit(EXIT_UNREACHABLE)


if __name__ == "__main__":
    main()
