"""A small Python client for a game that runs the bevy_input_driver plugin.

It launches the game, sends `.drive` lines, waits for each one to finish, and raises a plain
error when one fails. It uses only the standard library and needs `drive.py` next to it.

    from drive_client import Game, DriveError

    with Game.launch(example="s1_menu_flow", seed=42) as game:
        game.send('click "New Game"', 'type_text "Ayla"', "key_tap Enter")
        assert game.read("GameState") == "Playing"
"""

from __future__ import annotations

import http.client
import importlib.util
import json
import shutil
import socket
import subprocess
import sys
import tempfile
import types
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

_DRIVE_MODULE = "_bevy_input_driver_drive"


def _load_drive() -> types.ModuleType:
    """Loads drive.py from the folder of this file, once, under a private module name."""
    if _DRIVE_MODULE in sys.modules:
        return sys.modules[_DRIVE_MODULE]
    path = Path(__file__).resolve().with_name("drive.py")
    if not path.is_file():
        raise ImportError(f"drive_client.py needs drive.py: copy drive.py next to it ({path})")
    spec = importlib.util.spec_from_file_location(_DRIVE_MODULE, path)
    module = importlib.util.module_from_spec(spec)
    sys.modules[_DRIVE_MODULE] = module
    try:
        spec.loader.exec_module(module)
    except BaseException:
        del sys.modules[_DRIVE_MODULE]
        raise
    return module


drive = _load_drive()

__all__ = ["DriveError", "Game"]


class DriveError(AssertionError):
    """A drive command failed, or the game could not be reached or launched.

    The message is plain words from the game and names the command text. It is an
    `AssertionError`, so pytest shows it as a test failure with the message.
    """


def _command_text(item: Any) -> str:
    """Returns the text that names a command in an error message."""
    return item if isinstance(item, str) else json.dumps(item)


def problem_lines(items: list, ids: list, reply: dict, seconds: float) -> list[str]:
    """Returns one `<command text>: <message>` line for each problem in a drive/wait reply.

    Failed commands come first, then skipped ones, then missing ids, then commands that were
    still running when the wait timed out.
    """
    texts = {ident: _command_text(item) for ident, item in zip(ids, items)}
    results = {result.get("id"): result for result in reply.get("results", [])}
    reasons = {entry.get("id"): entry.get("reason") for entry in reply.get("missing", [])}
    pending_ids = list(reply.get("pending", []))
    failed, skipped, missing, pending = [], [], [], []
    for ident in ids:
        result = results.get(ident)
        if result is not None:
            text = result.get("text") or texts[ident]
            if result.get("outcome") == "failed":
                failed.append(f"{text}: {result.get('message') or 'failed'}")
            elif result.get("outcome") == "skipped":
                skipped.append(f"{text}: skipped because an earlier command failed")
        elif ident in reasons:
            missing.append(f"{texts[ident]}: the game has no record of it ({reasons[ident]})")
        elif ident in pending_ids:
            pending.append(
                f"{texts[ident]}: still running after {seconds:g} seconds; "
                "raise the timeout or check the game"
            )
        else:
            missing.append(f"{texts[ident]}: the game gave no result for command {ident}")
    lines = failed + skipped + missing + pending
    if not lines and not reply.get("done"):
        lines.append(f"the commands did not finish within {seconds:g} seconds")
    return lines


class Game:
    """A running game that answers the `drive/*` methods on a local port."""

    def __init__(
        self,
        port: int,
        process: subprocess.Popen | None = None,
        log_path: Path | None = None,
        own_log_dir: Path | None = None,
    ) -> None:
        """Wraps a running game. Prefer `Game.launch` or `Game.connect`.

        `own_log_dir` is a folder that `launch` made for the log; `close()` may delete it.
        """
        self.port = port
        self.log_path = log_path
        self._own_log_dir = own_log_dir
        self._process = process
        self._closed = False

    @property
    def pid(self) -> int | None:
        """The game's process id, or None for a game attached with `connect`."""
        return self._process.pid if self._process is not None else None

    @classmethod
    def launch(
        cls,
        *,
        exe: str | Path | None = None,
        example: str | None = None,
        bin: str | None = None,
        features: str | None = None,
        release: bool = False,
        seed: int | None = None,
        on_screen: bool = False,
        timeout: float = 60.0,
        log_path: str | Path | None = None,
        extra: tuple | list = (),
    ) -> "Game":
        """Starts the game and waits until it has drawn its first frame.

        Give exactly one of `exe` (a built game), `example`, or `bin` (built with cargo first,
        with `features` and `release` as given). The game runs off screen unless `on_screen` is
        True. Its output goes to `log_path`; pass `log_path` to choose where, and it is never
        deleted. Without `log_path` the log goes to a new temp folder. `close()` deletes that
        folder when the game exited with code 0, and keeps it after any other outcome (a nonzero
        code, a kill, or an exception in the `with` block) so you can read the log. The path is
        kept in `game.log_path`. Raises DriveError when the game cannot start, with the last
        lines of the log (the temp folder is kept), and never leaves a failed game running.
        Writes no session file.
        """
        if sum(choice is not None for choice in (exe, example, bin)) != 1:
            raise ValueError("give exactly one of exe, example, or bin to Game.launch")
        if exe is None:
            try:
                exe = drive.build_game(
                    types.SimpleNamespace(
                        bin=bin, example=example, features=features, release=release
                    )
                )
            except drive.LaunchError as problem:
                raise DriveError(f"cannot launch the game: {problem}") from problem
        own_dir = None if log_path else Path(tempfile.mkdtemp(prefix="drive_"))
        log = Path(log_path) if log_path else own_dir / "game.log"
        port = drive.pick_free_port()
        process = None
        try:
            process = drive.spawn_game(
                Path(exe), drive.build_game_args(port, seed, on_screen, list(extra)), log
            )
            drive.wait_until_ready(process, port, timeout, log, True)
        except (drive.LaunchError, OSError) as problem:
            if process is not None:
                drive.stop_process(process)
            message = f"cannot launch the game: {problem}"
            if "Last lines of" not in message:
                message += f"\nLast lines of {log.as_posix()}:\n{drive.log_tail(log)}"
            raise DriveError(message) from problem
        except BaseException:
            if process is not None:
                drive.stop_process(process)
            raise
        return cls(port, process, log, own_dir)

    @classmethod
    def connect(cls, port: int) -> "Game":
        """Attaches to a game that is already running. `close()` then only sends quit."""
        return cls(port)

    def rpc(self, method: str, params: Any = None, timeout: float = 10.0) -> Any:
        """Sends one JSON-RPC 2.0 request and returns its result.

        Raises DriveError on an error reply (with the game's message), when the game cannot
        be reached within `timeout` seconds, or when the reply is not a JSON-RPC object.
        """
        body: dict[str, Any] = {"jsonrpc": "2.0", "id": 1, "method": method}
        if params is not None:
            body["params"] = params
        request = urllib.request.Request(
            f"http://127.0.0.1:{self.port}/",
            data=json.dumps(body).encode("utf-8"),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        try:
            with urllib.request.urlopen(request, timeout=timeout) as response:
                reply = json.load(response)
        except (TimeoutError, socket.timeout) as problem:
            raise DriveError(
                f"{method}: no reply from the game within {timeout:g} seconds"
            ) from problem
        # HTTPError is a URLError, but the game did answer, so it must not read as unreachable.
        except urllib.error.HTTPError as problem:
            problem.close()
            raise DriveError(
                f"{method}: the game on 127.0.0.1:{self.port} answered with HTTP error "
                f"{problem.code} ({problem.reason}) instead of a JSON-RPC reply; is another "
                "program using this port?"
            ) from problem
        # A connection cut before a full reply is what a game that exits mid-call looks like.
        except (urllib.error.URLError, OSError, http.client.IncompleteRead) as problem:
            raise DriveError(
                f"{method}: cannot reach the game on 127.0.0.1:{self.port} ({problem}). "
                "Is it running with the input driver active?"
            ) from problem
        except (ValueError, http.client.HTTPException) as problem:
            raise DriveError(
                f"{method}: the game on 127.0.0.1:{self.port} did not answer with JSON "
                f"({problem}); is another program using this port?"
            ) from problem
        if not isinstance(reply, dict):
            raise DriveError(
                f"{method}: the game on 127.0.0.1:{self.port} answered with something that is "
                "not a JSON-RPC object"
            )
        if "error" in reply:
            error = reply["error"]
            message = error.get("message") if isinstance(error, dict) else None
            raise DriveError(f"{method}: {message or json.dumps(error)}")
        return reply.get("result")

    def send(self, *items: str | dict, timeout: float = 30.0) -> list[dict]:
        """Sends `.drive` lines or command dicts, waits for all of them, and returns the results.

        Raises DriveError when a command failed or was skipped, a result is missing, or the wait
        timed out. The message has one `<command text>: <message>` line for each problem.
        """
        commands = list(items)
        sent = self.rpc("drive/send", commands)
        ids = list(sent.get("ids", [])) if isinstance(sent, dict) else []
        if len(ids) != len(commands):
            raise DriveError(
                f"drive/send: sent {len(commands)} commands but the game returned {len(ids)} ids"
            )
        reply = self.rpc(
            "drive/wait", {"ids": ids, "timeout_seconds": timeout}, timeout=timeout + 5
        )
        reply = reply if isinstance(reply, dict) else {}
        problems = problem_lines(commands, ids, reply, timeout)
        if problems:
            raise DriveError("\n".join(problems))
        by_id = {result.get("id"): result for result in reply.get("results", [])}
        return [by_id[ident] for ident in ids]

    def read(self, check: str, timeout: float = 30.0) -> Any:
        """Reads a check once and returns its value as plain JSON (str, number, bool, list, dict)."""
        (result,) = self.send(f"read {check}", timeout=timeout)
        if "value" not in result:
            raise DriveError(f"read {check}: {result.get('message') or 'the check gave no value'}")
        return result["value"]

    def status(self) -> dict:
        """Returns the drive/status reply."""
        return self.rpc("drive/status")

    def list(self, section: str | None = None) -> dict:
        """Returns the drive/list reply, or only one section (such as "checks") when named."""
        return self.rpc("drive/list", None if section is None else {"only": section})

    def close(self, timeout: float = 10.0) -> int | None:
        """Quits the game, kills it if it is still running after `timeout` seconds, and returns
        its exit code (None for a game attached with `connect`). Safe to call twice.

        When `launch` made the log folder and the game exited with code 0, the folder is deleted
        (a failed delete is ignored). In every other case it is kept."""
        return self._close(timeout, keep_log=False)

    def _close(self, timeout: float, keep_log: bool) -> int | None:
        """Does the work of `close`. `keep_log` keeps the log folder whatever the exit code."""
        process = self._process
        if not self._closed:
            self._closed = True
            try:
                self.rpc("drive/send", ["quit"], timeout=5)
            except DriveError:
                pass  # The game may exit before it replies, or be gone already.
            if process is not None:
                try:
                    process.wait(timeout=timeout)
                except subprocess.TimeoutExpired:
                    drive.stop_process(process)
            if (
                process is not None
                and not keep_log
                and self._own_log_dir is not None
                and process.returncode == 0
            ):
                shutil.rmtree(self._own_log_dir, ignore_errors=True)
        return process.returncode if process is not None else None

    def __enter__(self) -> "Game":
        return self

    def __exit__(self, exception_type: object, *_rest: object) -> None:
        self._close(10.0, keep_log=exception_type is not None)
