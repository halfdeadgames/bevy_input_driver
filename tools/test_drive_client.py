"""Tests for tools/drive_client.py. No game is started. Run: python -I -m unittest discover -s tools -p test_drive_client.py"""

import http.client
import json
import subprocess
import sys
import tempfile
import threading
import unittest
import urllib.error
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import drive_client  # noqa: E402
from drive_client import DriveError, Game  # noqa: E402

drive = drive_client.drive


class FakeServer:
    """A tiny JSON-RPC server that answers each request with the reply `respond` returns."""

    def __init__(self, respond):
        self.requests = []
        outer = self

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self):
                length = int(self.headers["Content-Length"])
                body = json.loads(self.rfile.read(length))
                outer.requests.append(body)
                payload = json.dumps(respond(body)).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)

            def log_message(self, *_arguments):
                pass

        self.server = HTTPServer(("127.0.0.1", 0), Handler)
        self.port = self.server.server_address[1]
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *_exception):
        self.server.shutdown()
        self.server.server_close()


class ProblemLineTests(unittest.TestCase):
    def lines(self, items, ids, reply):
        return drive_client.problem_lines(items, ids, reply, 30.0)

    def test_failed_come_before_skipped(self):
        reply = {
            "done": True,
            "results": [
                {"id": 1, "text": "click Nope", "outcome": "skipped", "message": None},
                {"id": 2, "text": "expect a == 1", "outcome": "failed", "message": "a was 2"},
            ],
        }
        self.assertEqual(
            self.lines(["click Nope", "expect a == 1"], [1, 2], reply),
            [
                "expect a == 1: a was 2",
                "click Nope: skipped because an earlier command failed",
            ],
        )

    def test_missing_id_names_the_command_and_reason(self):
        reply = {"done": True, "results": [], "missing": [{"id": 4, "reason": "dropped"}]}
        lines = self.lines(["key_tap Enter"], [4], reply)
        self.assertEqual(len(lines), 1)
        self.assertTrue(lines[0].startswith("key_tap Enter: "), lines[0])
        self.assertIn("dropped", lines[0])

    def test_timeout_names_the_pending_command(self):
        reply = {"done": False, "results": [], "pending": [7]}
        lines = self.lines(["wait_until a == 1"], [7], reply)
        self.assertEqual(len(lines), 1)
        self.assertTrue(lines[0].startswith("wait_until a == 1: still running after 30"))

    def test_all_good_gives_no_lines(self):
        reply = {"done": True, "results": [{"id": 1, "text": "x", "outcome": "ok"}]}
        self.assertEqual(self.lines(["x"], [1], reply), [])

    def test_dict_commands_are_named_by_their_json(self):
        reply = {"done": True, "results": [], "missing": [{"id": 1, "reason": "gone"}]}
        lines = self.lines([{"command": "quit"}], [1], reply)
        self.assertTrue(lines[0].startswith('{"command": "quit"}: '))


class RpcTests(unittest.TestCase):
    def test_returns_the_result(self):
        def respond(body):
            return {"jsonrpc": "2.0", "id": body["id"], "result": {"pid": 5}}

        with FakeServer(respond) as server:
            self.assertEqual(Game.connect(server.port).rpc("drive/status"), {"pid": 5})
            self.assertEqual(server.requests[0]["method"], "drive/status")
            self.assertNotIn("params", server.requests[0])

    def test_error_reply_raises_drive_error_with_the_message(self):
        def respond(body):
            return {"jsonrpc": "2.0", "id": 1, "error": {"code": -1, "message": "bad things"}}

        with FakeServer(respond) as server:
            with self.assertRaises(DriveError) as caught:
                Game.connect(server.port).rpc("drive/send", ["x"])
        self.assertIn("bad things", str(caught.exception))

    def test_unreachable_raises_drive_error(self):
        port = drive.pick_free_port()
        with self.assertRaises(DriveError) as caught:
            Game.connect(port).rpc("drive/status", timeout=2)
        self.assertIn(str(port), str(caught.exception))


class ReadAndSendTests(unittest.TestCase):
    def game_replying(self, result):
        def respond(body):
            if body["method"] == "drive/send":
                return {"result": {"ids": list(range(len(body["params"])))}}
            return {"result": {"done": True, "results": [dict(result, id=0)]}}

        return FakeServer(respond)

    def test_read_returns_the_value(self):
        result = {"text": "read GameState", "outcome": "ok", "message": None, "value": "Playing"}
        with self.game_replying(result) as server:
            self.assertEqual(Game.connect(server.port).read("GameState"), "Playing")
            self.assertEqual(server.requests[0]["params"], ["read GameState"])
            self.assertEqual(server.requests[1]["params"]["ids"], [0])

    def test_read_without_a_value_raises(self):
        result = {"text": "read x", "outcome": "ok", "message": "error: broken"}
        with self.game_replying(result) as server:
            with self.assertRaises(DriveError) as caught:
                Game.connect(server.port).read("x")
        self.assertIn("error: broken", str(caught.exception))

    def test_a_failed_command_raises(self):
        result = {"text": "click Z", "outcome": "failed", "message": "no entity named Z"}
        with self.game_replying(result) as server:
            with self.assertRaises(DriveError) as caught:
                Game.connect(server.port).send("click Z")
        self.assertEqual(str(caught.exception), "click Z: no entity named Z")


class FakeProcess:
    """Stands in for a game process that ignores quit."""

    pid = 99999
    returncode = None

    def wait(self, timeout=None):
        if self.returncode is None:
            raise subprocess.TimeoutExpired("game", timeout)
        return self.returncode


class CloseTests(unittest.TestCase):
    def test_a_game_that_ignores_quit_is_killed(self):
        process = FakeProcess()
        killed = []

        def kill(target):
            killed.append(target)
            target.returncode = -9

        game = Game(1, process)
        with mock.patch.object(Game, "rpc", return_value={"ids": [0]}) as rpc:
            with mock.patch.object(drive, "stop_process", kill):
                self.assertEqual(game.close(timeout=0.1), -9)
                self.assertEqual(game.close(timeout=0.1), -9)
        self.assertEqual(killed, [process])
        self.assertEqual(rpc.call_count, 1)
        self.assertEqual(rpc.call_args.args[:2], ("drive/send", ["quit"]))

    def closed_game(self, own_dir, code, error=False):
        process = FakeProcess()
        process.returncode = code
        game = Game(1, process, own_dir / "game.log", own_dir)
        with mock.patch.object(Game, "rpc", side_effect=DriveError("gone")):
            if error:
                with self.assertRaises(KeyError):
                    with game:
                        raise KeyError("original")
            else:
                game.close()

    def test_clean_exit_deletes_the_folder_launch_made(self):
        with tempfile.TemporaryDirectory() as parent:
            own = Path(parent) / "drive_x"
            own.mkdir()
            (own / "game.log").write_text("log")
            self.closed_game(own, 0)
            self.assertFalse(own.exists())

    def test_nonzero_exit_keeps_the_folder(self):
        with tempfile.TemporaryDirectory() as parent:
            own = Path(parent) / "drive_x"
            own.mkdir()
            self.closed_game(own, 1)
            self.assertTrue(own.exists())

    def test_an_error_in_the_with_block_keeps_the_folder(self):
        with tempfile.TemporaryDirectory() as parent:
            own = Path(parent) / "drive_x"
            own.mkdir()
            self.closed_game(own, 0, error=True)
            self.assertTrue(own.exists())

    def test_a_folder_the_caller_chose_is_never_deleted(self):
        with tempfile.TemporaryDirectory() as parent:
            process = FakeProcess()
            process.returncode = 0
            game = Game(1, process, Path(parent) / "game.log")
            with mock.patch.object(Game, "rpc", side_effect=DriveError("gone")):
                game.close()
            self.assertTrue(Path(parent).exists())

    def test_close_after_connect_returns_none(self):
        with mock.patch.object(Game, "rpc", side_effect=DriveError("gone")):
            self.assertIsNone(Game.connect(1).close())

    def test_the_context_manager_does_not_hide_the_original_error(self):
        process = FakeProcess()
        process.returncode = 0
        with mock.patch.object(Game, "rpc", side_effect=DriveError("gone")):
            with self.assertRaises(KeyError):
                with Game(1, process):
                    raise KeyError("original")


class BrokenReplyTests(unittest.TestCase):
    """Every broken reply becomes a DriveError, and close() still returns quietly."""

    broken_connections = [
        http.client.IncompleteRead(b"par"),
        http.client.BadStatusLine("garbage"),
        http.client.RemoteDisconnected("closed"),
        urllib.error.HTTPError("http://127.0.0.1:1/", 500, "Internal Server Error", {}, None),
    ]

    def test_http_layer_problems_raise_drive_error(self):
        for problem in self.broken_connections:
            with mock.patch.object(
                drive_client.urllib.request, "urlopen", side_effect=problem
            ):
                with self.assertRaises(DriveError, msg=repr(problem)):
                    Game.connect(1).rpc("drive/status")
                self.assertIsNone(Game.connect(1).close())

    def test_an_http_error_names_the_status(self):
        problem = urllib.error.HTTPError("http://127.0.0.1:1/", 503, "Busy", {}, None)
        with mock.patch.object(drive_client.urllib.request, "urlopen", side_effect=problem):
            with self.assertRaises(DriveError) as caught:
                Game.connect(1).rpc("drive/status")
        self.assertIn("HTTP error 503 (Busy)", str(caught.exception))

    def test_json_that_is_not_an_object_raises_drive_error(self):
        for reply in ([1, 2], None, "text", 7):
            with FakeServer(lambda body, reply=reply: reply) as server:
                with self.assertRaises(DriveError, msg=repr(reply)) as caught:
                    Game.connect(server.port).rpc("drive/status")
                self.assertIn("not a JSON-RPC object", str(caught.exception))
                self.assertIsNone(Game.connect(server.port).close())


if __name__ == "__main__":
    unittest.main()


class LaunchRetryTests(unittest.TestCase):
    def launch(self, outcomes):
        calls = []
        ports = iter([6001, 6002])

        def fake_wait(process, port, timeout, log, check_port, limit=None):
            calls.append(port)
            outcome = outcomes[len(calls) - 1]
            if isinstance(outcome, Exception):
                raise outcome
            return 1.0

        process = mock.Mock(pid=9)
        process.poll.return_value = None
        stopped = []
        with (
            mock.patch.object(drive, "pick_free_port", lambda: next(ports)),
            mock.patch.object(drive, "spawn_game", lambda exe, args, log: process),
            mock.patch.object(drive, "stop_process", stopped.append),
            mock.patch.object(drive, "wait_until_ready", fake_wait),
            mock.patch.object(sys, "stderr", mock.Mock()),
            tempfile.TemporaryDirectory() as folder,
        ):
            try:
                game = Game.launch(exe="g", log_path=Path(folder) / "game.log")
            except DriveError as problem:
                return problem, calls, stopped
        return game, calls, stopped

    def test_retries_once_on_a_new_port(self):
        game, calls, stopped = self.launch([drive.PortNotAnswering("taken"), None])
        self.assertEqual(game.port, 6002)
        self.assertEqual(calls, [6001, 6002])
        self.assertEqual(len(stopped), 1)

    def test_second_failure_raises_drive_error_and_stops_the_game(self):
        problem, calls, stopped = self.launch(
            [drive.PortNotAnswering("one"), drive.PortNotAnswering("two")]
        )
        self.assertIsInstance(problem, DriveError)
        self.assertIn("two", str(problem))
        self.assertEqual(len(stopped), 2)
