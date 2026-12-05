#!/usr/bin/env python3
"""Command line helper for the bevy_input_driver BRP methods (Python 3 standard library only)."""

import argparse
import http.client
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

# Exit codes: 0 passed; 1 something ran and failed (a failed or skipped command, a missing id, or
# a timeout); 2 nothing could run (bad usage, the game unreachable, an error reply, or a launch
# failure).
EXIT_TIMEOUT = 1
EXIT_FAILED = 1
EXIT_UNREACHABLE = 2
EXIT_BRP_ERROR = 2
EXIT_NOT_RUN = 2
# The shell convention for Ctrl-C.
EXIT_INTERRUPTED = 130
DEFAULT_PORT = 15702
SESSION_PATH = Path(".drive") / "session.json"
LOG_PATH = Path(".drive") / "game.log"
# The environment variable that names the session file when --session is not given.
SESSION_ENVIRONMENT_VARIABLE = "DRIVE_SESSION"
# Seconds a freshly started game gets to open its port before launch kills it and tries once more.
PORT_OPEN_SECONDS = 15.0
# How long a picked port may accept connections without a drive/status reply from the game's pid.
PORT_ANSWER_SECONDS = 15.0
WINDOWS = sys.platform == "win32"
# The game's final verdict line in game.log; group 1 is the text after `[drive] `.
VERDICT_LINE = re.compile(r"^\[drive\] ((?:PASS|FAIL)(?:[ :].*)?)$")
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


class DriverReplyError(Exception):
    """Raised when the game answers a request with a JSON-RPC error object."""

    def __init__(self, error):
        message = error.get("message", "") if isinstance(error, dict) else str(error)
        super().__init__(str(message))
        self.error = error


class DriverBadReply(ValueError):
    """Raised when the game's reply is not a JSON-RPC object."""


class ScriptFileError(Exception):
    """Raised when a script file cannot be read or has a bad .jsonl line.

    `line` is the file line of a bad .jsonl line, else None.
    """

    def __init__(self, path, message, line=None):
        super().__init__(message)
        self.path = path
        self.message = message
        self.line = line

    def describe(self):
        """Returns the plain message, naming the file and line."""
        if self.line is None:
            return f"{self.path}: {self.message}"
        return f"{self.path} line {self.line}: {self.message}"


# True under --json: every error exit then also prints one JSON object on standard output.
JSON_OUTPUT = False


def set_json_output(enabled):
    """Turns the JSON error objects on or off."""
    global JSON_OUTPUT
    JSON_OUTPUT = bool(enabled)


def emit_error(code, message, **extra):
    """Prints a diagnostic on standard error and, under --json, one error object on stdout.

    The object is {"ok": false, "error": <code>, "message": <message>} plus any `extra` keys.
    """
    print(message, file=sys.stderr)
    if JSON_OUTPUT:
        print(json.dumps(dict({"ok": False, "error": code, "message": message}, **extra)))


def exit_for_reply_error(error, origin=None):
    """Reports an error reply from the game in plain words and exits EXIT_BRP_ERROR.

    Standard error gets one line: the file line the error points at when the commands came from
    a file, else "error: <message>". Under --json, standard output also gets one error object.
    """
    message = error.get("message", "") if isinstance(error, dict) else str(error)
    if not (origin and report_script_line(error, origin)):
        print(f"error: {message}", file=sys.stderr)
    if JSON_OUTPUT:
        print(
            json.dumps(
                {"ok": False, "error": "error_reply", "message": str(message), "details": error}
            )
        )
    sys.exit(EXIT_BRP_ERROR)


DURATION_PATTERN = re.compile(r"\s*(\d+(?:\.\d*)?|\.\d+)\s*(ms|s|m)?\s*")
DURATION_UNIT_SECONDS = {None: 1.0, "s": 1.0, "ms": 0.001, "m": 60.0}
# One day: longer waits are almost surely typos, and Windows waits take at most 0xFFFFFFFE ms.
MAXIMUM_DURATION_SECONDS = 86400.0


def parse_duration(text):
    """Returns seconds for a plain number of seconds or a duration such as 500ms, 30s, 2m, 1.5s.

    Raises argparse.ArgumentTypeError naming the text when it is neither, or when it is longer
    than one day (MAXIMUM_DURATION_SECONDS).
    """
    found = DURATION_PATTERN.fullmatch(str(text))
    if found is None:
        raise argparse.ArgumentTypeError(
            f"invalid duration {text!r}: write a number of seconds or a number with ms, s, or m, "
            "such as 500ms, 30s, 2m, or 1.5s"
        )
    seconds = float(found.group(1)) * DURATION_UNIT_SECONDS[found.group(2)]
    if seconds > MAXIMUM_DURATION_SECONDS:
        raise argparse.ArgumentTypeError(
            f"duration {text!r} is too long: the most is one day (86400 seconds or 1440m)"
        )
    return seconds


def split_script_error(message, source_lines):
    """Splits a "command N: ..." error message into (file line, message without the prefix).

    The line is None when the message has no command number or the number is out of range.
    """
    found = re.match(r"command (\d+): (.*)", str(message), re.DOTALL)
    if found is None:
        return None, str(message)
    position = int(found.group(1))
    line = source_lines[position] if position < len(source_lines) else None
    return line, found.group(2)


def report_script_line(error, origin):
    """Maps a "command N: ..." error back to a line of the file the commands came from.

    Prints "<path> line N: <message>" on standard error and returns True, or returns False when
    the error names no command of the file.
    """
    path, source_lines = origin
    line, message = split_script_error(error.get("message", ""), source_lines)
    if line is None:
        return False
    print(f"{path} line {line}: {message}", file=sys.stderr)
    return True


def call(port, method, parameters=None, origin=None, timeout=10):
    """Sends one JSON-RPC 2.0 request and returns the `result`, or exits 2 on a BRP error.

    `origin` is an optional (path, source_lines) pair that lets a "command N: ..." error name the
    file line it came from. `timeout` is how many seconds to wait for the game's reply.
    """
    try:
        return call_raw(port, method, parameters, timeout)
    except DriverReplyError as problem:
        exit_for_reply_error(problem.error, origin)


def call_raw(port, method, parameters=None, timeout=10):
    """Like call, but raises DriverReplyError for an error reply instead of exiting."""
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
    # HTTPError is a URLError, but the game did answer, so it must not read as a lost connection.
    except urllib.error.HTTPError as problem:
        problem.close()
        raise DriverBadReply(
            f"the game on 127.0.0.1:{port} answered {method} with HTTP error {problem.code} "
            f"({problem.reason}) instead of a JSON-RPC reply; is another program using this port?"
        ) from problem
    # A connection closed or reset before a full response is a lost connection, not a bad reply:
    # it is what a game that exits during a wait looks like.
    except (
        urllib.error.URLError,
        ConnectionError,
        http.client.RemoteDisconnected,
        http.client.IncompleteRead,
    ) as problem:
        if isinstance(getattr(problem, "reason", None), (TimeoutError, socket.timeout)):
            raise DriverTimeout(timeout) from problem
        raise DriverUnreachable(
            f"cannot reach the game on 127.0.0.1:{port} ({problem}). "
            "Is it running with the input driver active (launch it with --drive-port "
            f"{port})?"
        ) from problem
    except (ValueError, http.client.HTTPException) as problem:
        raise DriverBadReply(
            f"the game on 127.0.0.1:{port} did not answer with JSON ({problem}); is another "
            "program using this port?"
        ) from problem
    if not isinstance(reply, dict):
        raise DriverBadReply(
            f"the game on 127.0.0.1:{port} answered with something that is not a JSON-RPC object"
        )
    if "error" in reply:
        raise DriverReplyError(reply["error"])
    return reply.get("result")


def read_commands_from_file(path):
    """Reads a script file and returns (commands, source_lines).

    A `.drive` file gives its non-blank, non-comment lines as text strings, which the game
    parses. Any other file is JSON Lines: blank lines and lines starting with // or # are skipped
    and each remaining line is decoded. `source_lines[n]` is the file line of `commands[n]`.

    Raises ScriptFileError when the file cannot be read or decoded, or a .jsonl line is not JSON.
    """
    is_text = path.lower().endswith(".drive")
    commands = []
    source_lines = []
    try:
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
                        raise ScriptFileError(path, str(problem), number) from problem
                source_lines.append(number)
    except UnicodeDecodeError as problem:
        raise ScriptFileError(path, f"it is not valid UTF-8 text ({problem})") from problem
    except OSError as problem:
        raise ScriptFileError(path, f"cannot read it ({problem.strerror or problem})") from problem
    return commands, source_lines


def load_commands(arguments):
    """Reads the file named by `arguments.path`, or reports the problem and exits EXIT_NOT_RUN.

    Under `run`, a bad .jsonl line is reported like a rejected script, with its line.
    """
    try:
        return read_commands_from_file(arguments.path)
    except ScriptFileError as problem:
        if arguments.action == "run" and problem.line is not None:
            report_rejection(arguments, problem.line, problem.message)
        emit_error("bad_file", problem.describe(), line=problem.line)
        sys.exit(EXIT_NOT_RUN)


def send_commands(arguments, commands, origin=None):
    """Sends commands as one array, then optionally waits.

    Without --wait it prints `ok queued N` (with --json, the drive/send reply as one object).
    """
    # Opened before the send, so the game's exit code stays readable if it quits while we wait.
    handle = open_session_exit_handle(arguments) if arguments.wait else None
    session = confirm_session(arguments) if arguments.wait and handle is None else None
    try:
        reply = call(arguments.port, "drive/send", commands, origin)
        if arguments.wait:
            sent_ids = reply.get("ids", []) if isinstance(reply, dict) else []
            finish_wait(
                arguments,
                game_was_reachable=True,
                sent_ids=sent_ids,
                exit_handle=handle,
                session=session,
            )
    finally:
        close_exit_handle(handle)
    if arguments.wait:
        return
    if arguments.json:
        print(json.dumps(reply))
    else:
        print(f"ok queued {len(commands)}")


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


def wait_exit_code(reply):
    """Returns drive.py's exit code for a drive/wait reply.

    EXIT_TIMEOUT when the wait did not finish, EXIT_FAILED when a command failed or was skipped or
    an id is missing, else 0.
    """
    if not reply.get("done"):
        return EXIT_TIMEOUT
    if reply.get("missing"):
        return EXIT_FAILED
    outcomes = [result.get("outcome") for result in reply.get("results", [])]
    if "failed" in outcomes or "skipped" in outcomes:
        return EXIT_FAILED
    return 0


def result_line(result):
    """Returns the one line for a command result, so nothing is printed twice.

    `FAIL <text>: <message>`, `skip <text>`, or an ok line: `ok <text> = <value>` for a read,
    `ok saved <path>` or `ok loaded <path>` for a state command, else `ok <text>`.
    """
    text = result.get("text", "")
    outcome = result.get("outcome")
    if outcome == "failed":
        return f"FAIL {text}: {result.get('message')}"
    if outcome == "skipped":
        return f"skip {text}"
    if "value" in result:
        value = json.dumps(result["value"], separators=(",", ":"), ensure_ascii=False)
        return f"ok {text} = {value}"
    state = state_command_path(text)
    if state is not None:
        return f"ok {PAST_TENSE[state[0]]} {state[1]}"
    if result.get("message") and is_read_text(text):
        return f"ok {text}: {result['message']}"
    return f"ok {text}"


def wait_json_object(reply, sent_ids, code):
    """Returns the one JSON object that `send --wait --json` prints."""
    return {
        "ok": code == 0,
        "ids": list(sent_ids),
        "done": bool(reply.get("done")),
        "ended": "finished" if reply.get("done") else "timed_out",
        "exit_code": None,
        "results": reply.get("results", []),
        "pending": reply.get("pending", []),
        "missing": reply.get("missing", []),
    }


def open_session_exit_handle(arguments):
    """Opens the exit handle of the session's game when the session names the port in use."""
    session = read_session(arguments.session_path)
    if session is not None and session["port"] == arguments.port:
        return open_exit_handle(session["pid"])
    return None


def game_exit_status(exit_code, verdict=None):
    """Returns 0 when the game exited with code 0, else EXIT_FAILED (also when unreadable).

    When the code is unreadable (None) and `verdict` is the game's final verdict line (see
    read_game_verdict), a PASS verdict gives 0 and a FAIL verdict gives EXIT_FAILED.
    """
    if exit_code is None and verdict is not None:
        return 0 if verdict.startswith("PASS") else EXIT_FAILED
    return 0 if exit_code == 0 else EXIT_FAILED


def confirm_session(arguments):
    """Returns the session record when it belongs to the game now answering on the port.

    Called before a send. The session must name the port in use, and drive/status must report the
    session's pid, so a leftover session of another game is never trusted. Returns None otherwise,
    also when the game does not answer.
    """
    session_path = getattr(arguments, "session_path", None)
    if session_path is None:
        return None
    session = read_session(session_path)
    if session is None or session["port"] != arguments.port:
        return None
    status = try_status(arguments.port)
    if status is None or status.get("pid") != session["pid"]:
        return None
    return session


def read_game_verdict(arguments, exit_code, session=None):
    """Returns the game's last verdict line without its `[drive] ` prefix, or None.

    Used only when the process exit code could not be read (`exit_code` is None) and `session` is
    the record confirmed before the send (see confirm_session). The line comes from the session's
    log (its `log` field, else game.log beside the session file). A verdict line is `[drive] PASS`
    or `[drive] FAIL` followed by the end of the line, a space, or a colon; per-command result
    lines never match.
    """
    session_path = getattr(arguments, "session_path", None)
    if exit_code is not None or session is None or session_path is None:
        return None
    log = session.get("log")
    log_path = Path(log) if isinstance(log, str) and log else log_path_beside(session_path)
    try:
        text = log_path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None
    verdict = None
    for line in text.splitlines():
        match = VERDICT_LINE.match(line.strip())
        if match:
            verdict = match.group(1)
    return verdict


def verdict_exit_phrase(verdict):
    """Returns the text saying the driver's verdict stands in for an unreadable exit code."""
    return f'its driver verdict was "{verdict}"'


def report_game_exit(as_json, sent_ids, exit_code, verdict=None):
    """Prints that the game exited during a wait and returns the exit status.

    `exit_code` is the game's exit code, or None when it could not be read. `verdict` is the
    game's final verdict line when the code was unreadable (see read_game_verdict), or None.
    Text is one line; with --json it is the wait object with `ended` "game_exited".
    """
    status = game_exit_status(exit_code, verdict)
    if as_json:
        print(
            json.dumps(
                {
                    "ok": status == 0,
                    "ids": list(sent_ids),
                    "done": False,
                    "ended": "game_exited",
                    "exit_code": exit_code,
                    "verdict": verdict,
                    "results": [],
                    "pending": list(sent_ids),
                    "missing": [],
                }
            )
        )
    elif exit_code is None and verdict is not None:
        word = "ok" if status == 0 else "FAIL"
        print(
            f"{word} the game exited; {verdict_exit_phrase(verdict)} "
            "(the process exit code could not be read)"
        )
    elif exit_code is None:
        print("FAIL the game exited before its results were read")
    elif exit_code == 0:
        print("ok the game exited with code 0")
    else:
        print(f"FAIL the game exited with code {exit_code}")
    return status


def finish_wait(
    arguments, game_was_reachable=False, sent_ids=(), exit_handle=None, session=None
):
    """Calls drive/wait, prints the outcome, and exits 1 when it timed out or anything failed.

    With ids it waits for those commands, otherwise for an idle driver. Once the game has
    answered at least once (in the call that sent the commands), a later loss of the connection
    means it exited, for example after a quit command. The game's exit code is then read through
    `exit_handle` (see open_session_exit_handle): code 0 exits 0, any other code or no readable
    code exits 1, with one line saying so.

    Text output is one line per finished command; with --json it is one JSON object. The `wait`
    subcommand has no --json option and prints the whole reply.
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
        exit_code, _ = game_exit_after_lost_connection(exit_handle)
        verdict = read_game_verdict(arguments, exit_code, session)
        status = report_game_exit(
            getattr(arguments, "json", False), sent_ids, exit_code, verdict
        )
        if status:
            sys.exit(status)
        return
    code = wait_exit_code(reply)
    results = reply.get("results", [])
    style = getattr(arguments, "json", None)
    if style is None:
        print(json.dumps(reply, indent=2))
    elif style:
        print(json.dumps(wait_json_object(reply, sent_ids, code)))
    else:
        for result in results:
            print(result_line(result))
    if style is None:
        print_read_results(results)
        print_state_results(results)
    for missing in reply.get("missing", []):
        print(f"command {missing.get('id')}: {missing.get('reason')}", file=sys.stderr)
    if not reply.get("done"):
        pending = reply.get("pending", [])
        what = f"commands still pending: {pending}" if pending else "the driver was not idle"
        print(f"timed out after {arguments.timeout:g} seconds; {what}", file=sys.stderr)
    if code:
        sys.exit(code)


def build_parser():
    """Builds the argument parser."""
    parser = argparse.ArgumentParser(
        description=(
            "Drive a Bevy game running bevy_input_driver. The game must be launched with "
            "--drive-port <port> (matching --port here), or the driver stays idle."
        ),
        epilog=(
            "exit codes: 0 passed (also when the game exits with code 0 while send or run is "
            "waiting); 1 something ran and failed (a failed or skipped command, a missing id, "
            "a timeout, or a game that exited with another code or an unreadable one while "
            "waiting); 2 nothing could run (bad usage, the game "
            "unreachable, an error reply from the game, or a launch failure). Durations "
            "(--timeout) are seconds or a number with ms, s, or m, such as 500ms, 30s, 2m, "
            "and at most one day (1440m)."
        ),
    )
    parser.add_argument(
        "--port",
        type=int,
        default=None,
        help="the game's drive port (default: the port in the session file, else 15702)",
    )
    parser.add_argument(
        "--session",
        default=None,
        help="the session file to use (default: $DRIVE_SESSION, else ./.drive/session.json); "
        "launch writes it and the game log (game.log) in the same folder",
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
    send.add_argument("--timeout", type=parse_duration, default=30.0)
    send.add_argument("--json", action="store_true", help="print the result as one JSON object")

    send_file = commands.add_parser("send-file", help="send a .jsonl or .drive file")
    send_file.add_argument("path")
    send_file.add_argument(
        "--wait", action="store_true", help="wait until the sent commands finish (drive/wait)"
    )
    send_file.add_argument("--timeout", type=parse_duration, default=30.0)
    send_file.add_argument(
        "--json", action="store_true", help="print the result as one JSON object"
    )

    run_file = commands.add_parser(
        "run",
        help="send a .drive or .jsonl file, wait for every command, and print PASS or FAIL",
    )
    run_file.add_argument("path")
    run_file.add_argument(
        "--timeout", type=parse_duration, default=30.0, help="how long to wait for the commands"
    )
    run_file.add_argument(
        "--json", action="store_true", help="print the result as one JSON object"
    )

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
    wait.add_argument("--timeout", type=parse_duration, default=30.0)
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
            emit_error("bad_input", f"invalid JSON argument {raw!r}: {problem}")
            sys.exit(EXIT_NOT_RUN)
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
    listed = status.get("screenshots_saved") or []
    saved = status.get("screenshots_saved_count", len(listed))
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
    """Raised when the game cannot be started or never became ready.

    `code` is one of "already_running", "build_failed", "port_in_use", "not_ready", or
    "stale_session".
    """

    def __init__(self, message, code="not_ready"):
        super().__init__(message)
        self.code = code

    def details(self):
        """Returns the extra keys of the --json error object (none by default)."""
        return {}


class RetryablePortProblem(LaunchError):
    """Base of the launch errors that a new port may fix (the launcher retries once)."""


class PortNeverOpened(RetryablePortProblem):
    """Raised when the game is alive but its port accepts no connection in time."""


class PortNotAnswering(RetryablePortProblem):
    """Raised when the picked port accepts connections but the game's driver does not answer.

    Another program probably took the port between the probe and the game's bind.
    """


class NotTheGame(LaunchError):
    """Raised instead of killing a process that may not be the session's game.

    The session file is already removed when it is raised. `program` is the path the pid runs
    (None when it could not be read) and `game` is the game path the session records (None when
    it records none).
    """

    def __init__(self, message, pid, program, game):
        super().__init__(message, "stale_session")
        self.pid = pid
        self.program = program
        self.game = game

    def details(self):
        """Returns {"pid", "program", "game"} for the --json error object."""
        return {"pid": self.pid, "program": self.program, "game": self.game}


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
        "--timeout",
        type=parse_duration,
        default=60.0,
        help="how long to wait for the game to be ready",
    )
    launch.add_argument(
        "--replace", action="store_true", help="quit a game that is already in the session first"
    )
    launch.add_argument("--json", action="store_true", help="print the result as one JSON object")
    quitting = commands.add_parser(
        "quit",
        help="quit the launched game; exits 0 when it exited with code 0, 1 when it exited with "
        "another code or had to be killed, and 2 when there is no game to quit",
    )
    quitting.add_argument(
        "--timeout",
        type=parse_duration,
        default=10.0,
        help="how long to wait before killing the game",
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
    """True when a process with this id is running. Always False for a pid of 1 or less."""
    if not is_game_pid(pid):
        return False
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


def is_game_pid(pid):
    """True for an int pid above 1 (not a bool).

    On POSIX, os.kill(-1) signals every process the user owns, 0 signals the process group, and 1
    is init, so no game can have those ids.
    """
    return isinstance(pid, int) and not isinstance(pid, bool) and pid > 1


def is_port_number(port):
    """True for an int port from 1 to 65535 (not a bool)."""
    return isinstance(port, int) and not isinstance(port, bool) and 1 <= port <= 65535


def kill_process(pid):
    """Ends a process at once (TerminateProcess on Windows, SIGKILL elsewhere).

    Does nothing for a pid of 1 or less.
    """
    if not is_game_pid(pid):
        return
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


def program_of_process(pid):
    """Returns the full path of the program a process runs, or None when it cannot be read."""
    if not is_game_pid(pid):
        return None
    if WINDOWS:
        return _windows_program_path(pid)
    if sys.platform.startswith("linux"):
        return _linux_program_path(pid)
    if sys.platform == "darwin":
        return _macos_program_path(pid)
    return None


def _windows_program_path(pid):
    """Reads a process's program path with QueryFullProcessImageNameW."""
    import ctypes
    from ctypes import wintypes

    kernel = _kernel32()
    kernel.QueryFullProcessImageNameW.argtypes = [
        wintypes.HANDLE,
        wintypes.DWORD,
        wintypes.LPWSTR,
        ctypes.POINTER(wintypes.DWORD),
    ]
    handle = kernel.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
    if not handle:
        return None
    try:
        size = wintypes.DWORD(32768)
        buffer = ctypes.create_unicode_buffer(size.value)
        if not kernel.QueryFullProcessImageNameW(handle, 0, buffer, ctypes.byref(size)):
            return None
        return buffer.value
    finally:
        kernel.CloseHandle(handle)


def _linux_program_path(pid):
    """Reads a process's program path from /proc."""
    try:
        path = os.readlink(f"/proc/{pid}/exe")
    except OSError:
        return None
    # A program file replaced while it runs, as cargo build does, reads as "<path> (deleted)".
    return path.removesuffix(" (deleted)")


def _macos_program_path(pid):
    """Reads a process's program path with ps."""
    try:
        finished = subprocess.run(
            ["ps", "-p", str(pid), "-o", "comm="],
            capture_output=True,
            text=True,
            timeout=5,
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    path = finished.stdout.strip()
    return path if finished.returncode == 0 and path else None


def session_program(session):
    """Returns the absolute game path the session records, or None when it records none.

    A relative `exe` is taken relative to the session's `cwd`.
    """
    exe = session.get("exe")
    if not isinstance(exe, str) or not exe:
        return None
    cwd = session.get("cwd")
    if not os.path.isabs(exe) and isinstance(cwd, str) and cwd:
        exe = os.path.join(cwd, exe)
    return os.path.normpath(os.path.abspath(exe))


def program_matches(program, expected, windows=WINDOWS):
    """True when a process's program path is the game path a session records.

    Both are absolute paths; they are compared after folding `.` and `..`, and without regard to
    case on Windows. A missing path on either side never matches.
    """
    if not program or not expected:
        return False

    def normalized(path):
        folded = os.path.normpath(path)
        return folded.casefold() if windows else folded

    return normalized(program) == normalized(expected)


def open_exit_handle(pid):
    """On Windows, opens a handle that can wait for the process and read its exit code, else None.

    Open it before asking the game to quit, so the exit code stays readable.
    """
    if not WINDOWS:
        return None
    return _kernel32().OpenProcess(SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, False, pid) or None


# WaitForSingleObject reads 0xFFFFFFFF as "wait forever" and wraps larger values.
LONGEST_WINDOWS_WAIT_MILLISECONDS = 0xFFFFFFFE


def windows_wait_milliseconds(seconds):
    """Returns `seconds` as whole milliseconds clamped to what WaitForSingleObject accepts."""
    milliseconds = int(min(max(seconds, 0.0), LONGEST_WINDOWS_WAIT_MILLISECONDS / 1000) * 1000)
    return min(milliseconds, LONGEST_WINDOWS_WAIT_MILLISECONDS)


def wait_for_exit_code(handle, seconds):
    """Waits for the process behind the handle. Returns its exit code, or None on a timeout."""
    kernel = _kernel32()
    if kernel.WaitForSingleObject(handle, windows_wait_milliseconds(seconds)) != 0:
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
    if not is_valid_session(record):
        print(f"ignoring {path}: it is not a valid session file", file=sys.stderr)
        return None
    return record


def is_valid_session(record):
    """True for a dict whose `pid` is above 1 and whose `port` is from 1 to 65535."""
    return (
        isinstance(record, dict)
        and is_game_pid(record.get("pid"))
        and is_port_number(record.get("port"))
    )


def remove_session(path=SESSION_PATH):
    """Deletes the session file if it exists."""
    try:
        path.unlink()
    except FileNotFoundError:
        pass


def resolve_session_path(option, environment):
    """Returns the session file to use: --session, else $DRIVE_SESSION, else .drive/session.json.

    `environment` is a mapping such as os.environ. An empty value counts as not set.
    """
    chosen = option or environment.get(SESSION_ENVIRONMENT_VARIABLE)
    return Path(chosen) if chosen else SESSION_PATH


def log_path_beside(session_path):
    """Returns game.log in the same folder as the session file."""
    return Path(session_path).parent / "game.log"


def check_session(session, alive, status_of, path=SESSION_PATH):
    """Returns ("ok", ""), ("stale", why), or ("silent", why) for a session record.

    Stale means the game is gone or the port now belongs to another process. Silent means the
    process is alive but its port does not answer (it may be busy or still starting).
    """
    pid, port = session["pid"], session["port"]
    name = f"the game from {Path(path).as_posix()} (pid {pid})"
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
    kind, why = check_session(session, alive, status_of or try_status, path)
    if kind == "stale":
        remove_session(path)
        emit_error("stale_session", f"{why}; run drive.py launch again")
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
        reply = call_raw(port, "drive/status", timeout=timeout)
    except (DriverUnreachable, DriverTimeout, DriverReplyError, ValueError, SystemExit):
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
        raise LaunchError(
            f"cannot run cargo ({problem}); is it installed and on PATH?", "build_failed"
        ) from problem
    lines = list(process.stdout)
    code = process.wait()
    if code != 0:
        raise LaunchError(
            f"cargo build failed with exit code {code}; the messages are above", "build_failed"
        )
    kind = "example" if arguments.example else "bin"
    name = arguments.example or arguments.bin
    found = find_executables(lines, kind, name)
    if len(found) != 1:
        raise LaunchError(
            f"cargo build made {len(found)} executables, so I cannot tell which one is the game; "
            "choose one with --bin or --example, or give a path with --game",
            "build_failed",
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


def wait_until_ready(process, port, timeout, log_path, check_port, answer_limit=None):
    """Polls until the spawned game reports itself ready. Returns the seconds it took.

    With `check_port` true, a port that never opens raises PortNeverOpened. With `answer_limit`
    (seconds) too, a port that accepts connections but gives no drive/status reply with the
    game's own pid within that time raises PortNotAnswering. A reply with the game's pid that
    is not ready yet ends that limit for good.
    """
    start = time.monotonic()
    connected = False
    connected_at = 0.0
    own_seen = False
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
            if connected:
                connected_at = elapsed
            elif check_port and elapsed >= PORT_OPEN_SECONDS:
                raise PortNeverOpened(
                    f"the game is running but port {port} accepted no connection in "
                    f"{PORT_OPEN_SECONDS:g} seconds"
                )
        if connected:
            status = try_status(port)
            if status is not None:
                if status.get("pid") == process.pid:
                    own_seen = True
                    if status_is_ready(status):
                        return elapsed
                else:
                    other_pid = status.get("pid")
            if (
                check_port
                and answer_limit is not None
                and not own_seen
                and elapsed - connected_at >= answer_limit
            ):
                if other_pid is not None:
                    raise PortNotAnswering(
                        f"port {port} answers with pid {other_pid}, not the game's pid "
                        f"{process.pid}"
                    )
                raise PortNotAnswering(
                    f"port {port} accepted a connection but did not answer drive/status in "
                    f"{answer_limit:g} seconds; another program may be using it"
                )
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
    """Sends the quit command. A game that exits before replying is fine.

    A reply that is not JSON-RPC is ignored too: the caller still waits for the process to end.
    """
    try:
        call(port, "drive/send", ["quit"], timeout=5)
    except (DriverUnreachable, DriverTimeout, DriverBadReply):
        pass


def runs_session_game(program, game):
    """True when `program` is the session's game path `game`, also through a symbolic link."""
    if game is None:
        return False
    return program_matches(program, game) or program_matches(program, os.path.realpath(game))


def not_the_game_message(pid, program, game, path):
    """Returns why a session's pid was not stopped."""
    session_name = Path(path).as_posix()
    game_text = Path(game).as_posix() if game else "it records no game path"
    if program is None:
        return (
            f"not stopped: the program that pid {pid} runs could not be read, so it was not "
            f"stopped (the game from {session_name} is {game_text}); the session file was "
            "removed, so end the game yourself if it still runs"
        )
    return (
        f"not stopped: pid {pid} is running {Path(program).as_posix()}, not the game from "
        f"{session_name} ({game_text}); the session is stale and was removed"
    )


def refuse_unless_game(session, path, program_of=None):
    """Returns when the session's pid runs the game the session records.

    Otherwise, also when the program cannot be read, removes the session file and raises
    NotTheGame, so a pid that the OS reused for another program is never killed.
    """
    pid = session["pid"]
    program = (program_of or program_of_process)(pid)
    game = session_program(session)
    if runs_session_game(program, game):
        return
    remove_session(path)
    raise NotTheGame(not_the_game_message(pid, program, game, path), pid, program, game)


def stop_game(session, timeout, path=SESSION_PATH, program_of=None):
    """Quits the session's game and returns {"pid", "exit_code", "verdict", "killed"}.

    The exit code is read on Windows only. Elsewhere it is None and `verdict` (0 or 1, from the
    last status) stands in for it. The session file at `path` is removed at the end.

    When drive/status does not confirm the session's pid, the pid is checked with
    refuse_unless_game (using `program_of`, default program_of_process) before anything is sent
    and again before a kill; it raises NotTheGame when the pid runs another program.
    """
    pid, port = session["pid"], session["port"]
    status = try_status(port)
    confirmed = status is not None and status.get("pid") == pid
    if not confirmed:
        refuse_unless_game(session, path, program_of)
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
            if not confirmed:
                refuse_unless_game(session, path, program_of)
            kill_process(pid)
    finally:
        close_exit_handle(handle)
        remove_session(path)
    if exit_code is not None:
        verdict = 1 if exit_code else 0
    return {"pid": pid, "exit_code": exit_code, "verdict": verdict, "killed": not exited}


def read_finished_exit_code(pid):
    """Returns the exit code of a process that has already ended, or None when it is unreadable."""
    handle = open_exit_handle(pid)
    if not handle:
        return None
    try:
        return wait_for_exit_code(handle, 0)
    finally:
        close_exit_handle(handle)


def no_game_message(session, path, exit_code, last_log_line):
    """Returns the message for a session whose game has already exited."""
    text = f"no game is running: pid {session['pid']} (from {Path(path).as_posix()}) has exited"
    if exit_code is not None:
        text += f" with code {exit_code}"
    text += "."
    if last_log_line:
        text += f" Last log line: {last_log_line}"
    return text


def quit_without_game(arguments, message, started, code="no_game", **extra):
    """Prints why there is no game to quit and exits with EXIT_NOT_RUN.

    Under --json the object is {"ok": false, "error": <code>, "message", "elapsed_ms"} plus any
    `extra` keys.
    """
    if arguments.json:
        elapsed = elapsed_milliseconds(started)
        reply = {"ok": False, "error": code, "message": message, "elapsed_ms": elapsed}
        print(json.dumps(dict(reply, **extra)))
    print(message, file=sys.stderr)
    sys.exit(EXIT_NOT_RUN)


def elapsed_milliseconds(started):
    """Returns the whole milliseconds since a time.monotonic() reading."""
    return int((time.monotonic() - started) * 1000)


def quit_game(arguments):
    """The `quit` subcommand."""
    started = time.monotonic()
    path = arguments.session_path
    session = None if arguments.port is not None else read_session(path)
    if session is not None:
        kind, why = check_session(session, is_process_alive, try_status, path)
        if kind == "stale":
            if is_process_alive(session["pid"]):
                message = f"no game is running: {why}"
            else:
                last_line = log_tail(session.get("log", ""), 1) if session.get("log") else ""
                message = no_game_message(
                    session, path, read_finished_exit_code(session["pid"]), last_line
                )
            remove_session(path)
            quit_without_game(arguments, message, started)
    else:
        port = resolve_port(arguments.port, path)
        if try_status(port) is None:
            quit_without_game(
                arguments, f"no game is running: nothing answers on port {port}", started
            )
        send_quit(port)
        if arguments.json:
            sent = {"ok": True, "sent": True, "port": port, "tracked": False}
            print(json.dumps(dict(sent, elapsed_ms=elapsed_milliseconds(started))))
        else:
            print(f"ok quit sent to port {port} (no session, so the exit was not tracked)")
        return
    try:
        result = stop_game(session, arguments.timeout, path)
    except NotTheGame as problem:
        quit_without_game(arguments, str(problem), started, problem.code, **problem.details())
    code = quit_exit_status(result)
    if arguments.json:
        print(json.dumps(dict(result, ok=code == 0, elapsed_ms=elapsed_milliseconds(started))))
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


def unreachable_hint(explicit_port, session_exists, cwd, path=SESSION_PATH):
    """Returns a hint for the unreachable message when the default port was used without a session.

    The hint names the session file that was looked at.
    """
    if explicit_port is not None or session_exists:
        return ""
    if Path(path) == SESSION_PATH:
        return f"\nno {SESSION_PATH.as_posix()} in {cwd}; run drive.py launch here, or pass --port"
    return (
        f"\nno session file at {Path(path).as_posix()}; run drive.py launch --session "
        f"{Path(path).as_posix()}, or pass --port"
    )


def quit_exit_status(result):
    """Returns drive.py's exit code for a stop_game result.

    EXIT_FAILED when the game had to be killed or exited with a code other than 0. 0 when its
    exit code was 0. When the code was not readable, the verdict from the last status decides
    (0 when unknown).
    """
    if result["killed"]:
        return EXIT_FAILED
    if result["exit_code"] is not None:
        return 0 if result["exit_code"] == 0 else EXIT_FAILED
    return EXIT_FAILED if result["verdict"] else 0


def clear_old_session(arguments):
    """Handles a session file left from an earlier launch: removes it, refuses, or replaces it."""
    path = arguments.session_path
    session = read_session(path)
    if session is None:
        return
    kind, why = check_session(session, is_process_alive, try_status, path)
    if kind == "stale":
        remove_session(path)
        print(f"removed the old session file: {why}", file=sys.stderr)
        return
    if not arguments.replace:
        raise LaunchError(
            f"a game is already running (pid {session['pid']}, port {session['port']}); "
            "run drive.py quit first, or launch again with --replace",
            "already_running",
        )
    stop_game(session, 10.0, path)
    print(f"stopped the old game (pid {session['pid']})", file=sys.stderr)


def port_in_use_message(port, status):
    """Returns why a port the caller asked for cannot be used.

    `status` is the drive/status reply from that port, or None.
    """
    pid = status.get("pid") if status else None
    if pid is not None:
        return (
            f"port {port} is already used by pid {pid} (a game with the driver); run drive.py "
            f"quit --port {port} first, or pick another port"
        )
    return f"port {port} is already in use by another program; pick another port"


def check_port_free(port, accepts=port_accepts_connections, status_of=try_status):
    """Raises LaunchError("port_in_use") when something already accepts connections on the port."""
    if accepts(port):
        raise LaunchError(port_in_use_message(port, status_of(port)), "port_in_use")


def spawn_and_wait(
    exe, seed, on_screen, extra, log_path, timeout, game_port=None, on_retry=None
):
    """Spawns the game and waits until it is ready, retrying once on a new port.

    With `game_port` None the port is picked here. Then a port that never opens, or that
    accepts connections without the game's driver answering (PORT_ANSWER_SECONDS), is retried
    once with a new port; only the first attempt uses the answer limit. A given `game_port` is
    never retried or checked. `on_retry`, when given, receives a one-line message before the
    retry (the CLI prints it; the library stays quiet). Returns (process, port, args,
    ready_after_seconds). Kills the game and raises when it does not become ready.
    """
    picked = game_port is None
    for attempt in (1, 2):
        port = pick_free_port() if picked else game_port
        args = build_game_args(port, seed, on_screen, extra)
        process = spawn_game(exe, args, log_path)
        limit = PORT_ANSWER_SECONDS if picked and attempt == 1 else None
        try:
            ready_after = wait_until_ready(process, port, timeout, log_path, picked, limit)
        except RetryablePortProblem as problem:
            stop_process(process)
            if picked and attempt == 1:
                if on_retry is not None:
                    on_retry(f"{problem}; trying once more with a new port")
                continue
            raise
        except BaseException:
            stop_process(process)
            raise
        return process, port, args, ready_after
    raise LaunchError("the game never opened its port")  # not reached


def start_game(arguments, exe):
    """Spawns the game (one retry on a new port when a picked port is unusable).

    Returns (record, ready_after_seconds). Kills the game when it does not become ready.
    """
    log_path = arguments.log_path
    process, port, args, ready_after = spawn_and_wait(
        exe,
        arguments.seed,
        arguments.on_screen,
        arguments.extra,
        log_path,
        arguments.timeout,
        arguments.game_port,
        on_retry=lambda message: print(message, file=sys.stderr),
    )
    record = session_record(
        process.pid, port, arguments.seed, exe, args, log_path.resolve(), Path.cwd()
    )
    return record, ready_after


def launch_game(arguments):
    """The `launch` subcommand. Every failure exits EXIT_NOT_RUN."""
    started = time.monotonic()
    path = arguments.session_path
    try:
        clear_old_session(arguments)
        if arguments.game_port is not None:
            check_port_free(arguments.game_port)
    except LaunchError as problem:
        print(f"launch refused: {problem}", file=sys.stderr)
        fail_launch(arguments, problem)
    try:
        exe = Path(arguments.game).resolve() if arguments.game else build_game(arguments)
        record, ready_after = start_game(arguments, exe)
    except OSError as problem:
        remove_session(path)
        failure = LaunchError(f"cannot start the game ({problem})", "not_ready")
        print(f"launch failed: {failure}", file=sys.stderr)
        fail_launch(arguments, failure)
    except LaunchError as problem:
        remove_session(path)
        print(f"launch failed: {problem}", file=sys.stderr)
        fail_launch(arguments, problem)
    try:
        write_session_or_kill(
            record,
            writer=lambda session: write_session(session, path),
            remover=lambda: remove_session(path),
        )
    except OSError as problem:
        failure = LaunchError(
            f"cannot write the session file {path.as_posix()} ({problem}); the game was stopped",
            "session_failed",
        )
        print(f"launch failed: {failure}", file=sys.stderr)
        fail_launch(arguments, failure)
    if arguments.json:
        result = dict(
            record,
            ok=True,
            ready_after=round(ready_after, 1),
            elapsed_ms=elapsed_milliseconds(started),
            session=path.as_posix(),
        )
        print(json.dumps(result))
    else:
        seed = "none" if record["seed"] is None else record["seed"]
        print(
            f"ok launched pid={record['pid']} port={record['port']} seed={seed} "
            f"ready_after={ready_after:.1f}s session={path.as_posix()}"
        )


def fail_launch(arguments, problem):
    """With --json prints {"ok": false, "error": <code>, "message": ...}, then exits.

    The object also has the problem's details() keys. The exit code is EXIT_NOT_RUN.
    """
    if arguments.json:
        reply = {"ok": False, "error": problem.code, "message": str(problem)}
        print(json.dumps(dict(reply, **problem.details())))
    sys.exit(EXIT_NOT_RUN)


# The `run` subcommand: send a file, wait for it, and say PASS or FAIL.


def run_summary(
    path, ids, source_lines, reply, elapsed_ms, ended="finished", exit_code=None, verdict=None
):
    """Builds the result of a `run` from the ids drive/send returned and a drive/wait reply.

    The n-th id is the n-th command, so `source_lines[n]` is its file line. `reply` is the
    drive/wait reply, or None when the game exited before the results were read. `ended` is
    "finished", "timed_out", or "game_exited"; `exit_code` is the game's exit code when known.
    `verdict` is the game's final verdict line when the code was unreadable, else None.
    """
    line_of = {
        command_id: source_lines[position]
        for position, command_id in enumerate(ids)
        if position < len(source_lines)
    }
    results = [
        dict(result, line=line_of.get(result.get("id")))
        for result in (reply or {}).get("results", [])
    ]

    def count(outcome):
        return sum(1 for result in results if result.get("outcome") == outcome)

    failures = [
        {"line": result["line"], "text": result.get("text", ""), "message": result.get("message")}
        for result in results
        if result.get("outcome") == "failed"
    ]
    pending_lines = [
        line_of[command_id]
        for command_id in (reply or {}).get("pending", [])
        if command_id in line_of
    ]
    if ended == "game_exited":
        passed_overall = game_exit_status(exit_code, verdict) == 0
    else:
        passed_overall = ended == "finished" and wait_exit_code(reply or {}) == 0
    return {
        "ok": passed_overall,
        "script": Path(path).name,
        "commands": len(ids),
        "passed": count("ok"),
        "failed": count("failed"),
        "skipped": count("skipped"),
        "unread": len(ids) - len(results),
        "elapsed_ms": elapsed_ms,
        "failures": failures,
        "results": results,
        "ended": ended,
        "pending_lines": pending_lines,
        "exit_code": exit_code,
        "verdict": verdict,
    }


def run_exit_code(summary):
    """Returns 0 when a run passed, else EXIT_FAILED."""
    return 0 if summary["ok"] else EXIT_FAILED


def run_result_line(result):
    """Returns one command's line in a run, such as `line 7 ok click "Buy"`."""
    line = result.get("line")
    text = result_line(result)
    return text if line is None else f"line {line} {text}"


def run_verdict_line(summary, timeout):
    """Returns the last line of a run: PASS or FAIL, and why."""
    name = summary["script"]
    commands = summary["commands"]
    if summary["ended"] == "game_exited":
        unread = f"{summary['unread']} of {commands} commands had no result read"
        code = summary["exit_code"]
        if code == 0:
            return f"PASS {name} (the game exited with code 0; {unread})"
        verdict = summary.get("verdict")
        if code is None and verdict is not None:
            phrase = verdict_exit_phrase(verdict)
            if summary["ok"]:
                return (
                    f"PASS {name} (the game exited; {phrase}; "
                    f"the process exit code could not be read; {unread})"
                )
            return (
                f"FAIL {name}: the game exited; {phrase} "
                f"(the process exit code could not be read; {unread})"
            )
        if code is None:
            return (
                f"FAIL {name}: the game exited before its results were read ({unread}); "
                "end scripts sent with run without quit"
            )
        return f"FAIL {name}: the game exited with code {code} ({unread})"
    if summary["ended"] == "timed_out":
        lines = ", ".join(str(line) for line in summary["pending_lines"])
        where = f"; lines still pending: {lines}" if lines else ""
        return f"FAIL {name}: timed out after {timeout:g} seconds{where}"
    if summary["ok"]:
        seconds = summary["elapsed_ms"] / 1000
        return f"PASS {name} ({summary['passed']} of {commands} commands, {seconds:.1f} s)"
    if summary["failures"]:
        first = summary["failures"][0]
        return f"FAIL {name} line {first['line']}: {first['message']}"
    return (
        f"FAIL {name}: {summary['passed']} of {commands} commands passed "
        f"({summary['skipped']} skipped, {summary['unread']} with no result)"
    )


def print_run_summary(summary, timeout, as_json):
    """Prints a run's result as one JSON object, or as one line per command and the verdict."""
    if as_json:
        print(json.dumps(summary))
        return
    for result in summary["results"]:
        print(run_result_line(result))
    print(run_verdict_line(summary, timeout))


def print_script_rejected(arguments, error, source_lines):
    """Reports a drive/send error reply for a `run` file (nothing ran) and exits EXIT_NOT_RUN."""
    line, message = split_script_error(
        error.get("message", "") if isinstance(error, dict) else error, source_lines
    )
    report_rejection(arguments, line, message)


def report_rejection(arguments, line, message):
    """Prints that a `run` file was rejected (nothing ran) and exits EXIT_NOT_RUN.

    `line` is the file line of the problem, or None when it is not known.
    """
    if arguments.json:
        print(
            json.dumps(
                {"ok": False, "error": "script_rejected", "line": line, "message": message}
            )
        )
    elif line is None:
        print(f"{arguments.path}: {message} (nothing was run)")
    else:
        print(f"{arguments.path} line {line}: {message} (nothing was run)")
    sys.exit(EXIT_NOT_RUN)


def report_run_problem(arguments, code, message):
    """Prints a `run` problem that is not a rejected script and exits EXIT_NOT_RUN.

    Text is `<file>: <message>`; with --json it is {"ok": false, "error": <code>, "message": ...}.
    """
    if arguments.json:
        print(json.dumps({"ok": False, "error": code, "message": message}))
    else:
        print(f"{arguments.path}: {message}")
    sys.exit(EXIT_NOT_RUN)


def exit_code_after_game_ended(handle, seconds=10.0):
    """Returns the exit code behind a handle from open_exit_handle, or None when unreadable."""
    if not handle:
        return None
    return wait_for_exit_code(handle, seconds)


def game_exit_after_lost_connection(handle):
    """Returns (exit code or None, verdict status) once the connection was lost after a send.

    Both `send --wait` and `run` decide a game that exited during the wait with this, so they
    cannot drift apart. The verdict is game_exit_status of the code read through `handle`.
    """
    exit_code = exit_code_after_game_ended(handle)
    return exit_code, game_exit_status(exit_code)


def run_script(arguments):
    """The `run` subcommand: send the whole file, wait for its commands, and print PASS or FAIL.

    Exits 0 on a pass, EXIT_FAILED when a command failed or was skipped, the wait timed out, or
    the game exited with another code, and EXIT_NOT_RUN when the game rejected the script.
    """
    commands, source_lines = load_commands(arguments)
    if not commands:
        report_run_problem(arguments, "no_commands", "nothing to run (no commands)")
    handle = open_session_exit_handle(arguments)
    session = confirm_session(arguments) if handle is None else None
    started = time.monotonic()
    missing_ids = []
    try:
        try:
            sent = call_raw(arguments.port, "drive/send", commands)
        except DriverReplyError as problem:
            print_script_rejected(arguments, problem.error, source_lines)
        ids = sent.get("ids", []) if isinstance(sent, dict) else []
        if len(ids) != len(commands):
            report_run_problem(
                arguments,
                "queue_mismatch",
                f"the game queued {len(ids)} of {len(commands)} commands",
            )
        parameters = {"timeout_seconds": arguments.timeout, "ids": list(ids)}
        try:
            # The game holds the reply until the wait ends, so the connection must outlast it.
            reply = call_raw(
                arguments.port, "drive/wait", parameters, timeout=arguments.timeout + 5
            )
        except DriverReplyError as problem:
            exit_for_reply_error(problem.error)
        except DriverUnreachable:
            exit_code, _ = game_exit_after_lost_connection(handle)
            summary = run_summary(
                arguments.path,
                ids,
                source_lines,
                None,
                elapsed_milliseconds(started),
                "game_exited",
                exit_code,
                read_game_verdict(arguments, exit_code, session),
            )
        else:
            missing_ids = reply.get("missing", [])
            ended = "finished" if reply.get("done") else "timed_out"
            summary = run_summary(
                arguments.path,
                ids,
                source_lines,
                reply,
                elapsed_milliseconds(started),
                ended,
            )
    finally:
        close_exit_handle(handle)
    for missing in missing_ids:
        print(f"command {missing.get('id')}: {missing.get('reason')}", file=sys.stderr)
    print_run_summary(summary, arguments.timeout, arguments.json)
    code = run_exit_code(summary)
    if code:
        sys.exit(code)


def run(arguments):
    """Runs the chosen action."""
    if arguments.action == "send":
        send_commands(arguments, collect_send_commands(arguments.commands))
    elif arguments.action == "send-file":
        commands, source_lines = load_commands(arguments)
        send_commands(arguments, commands, (arguments.path, source_lines))
    elif arguments.action == "run":
        run_script(arguments)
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
        index += 2 if argv[index] in ("--port", "--session") else 1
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
    arguments.session_path = resolve_session_path(arguments.session, os.environ)
    arguments.log_path = log_path_beside(arguments.session_path)
    set_json_output(getattr(arguments, "json", False))
    hint = ""
    try:
        if arguments.action not in ("launch", "quit"):
            hint = unreachable_hint(
                arguments.port, arguments.session_path.exists(), Path.cwd(), arguments.session_path
            )
            arguments.port = resolve_port(arguments.port, arguments.session_path)
        run(arguments)
    except KeyboardInterrupt:
        emit_error("interrupted", "interrupted")
        sys.exit(EXIT_INTERRUPTED)
    except DriverTimeout as problem:
        emit_error("timeout", str(problem))
        sys.exit(EXIT_TIMEOUT)
    except DriverUnreachable as problem:
        emit_error("unreachable", f"{problem}{hint}")
        sys.exit(EXIT_UNREACHABLE)
    except DriverBadReply as problem:
        emit_error("bad_reply", str(problem))
        sys.exit(EXIT_BRP_ERROR)


if __name__ == "__main__":
    main()
