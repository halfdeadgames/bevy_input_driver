"""Tests for the launcher parts of tools/drive.py. No game is started. Run: python -I -m unittest discover -s tools -p test_drive.py"""

import json
import os
import socket
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import drive  # noqa: E402


class SessionFileTests(unittest.TestCase):
    def test_write_then_read_round_trips(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / ".drive" / "session.json"
            record = drive.session_record(
                8812, 51234, 7, "/g/game", ["--drive-port", "51234"], "/g/.drive/game.log", "/g"
            )
            drive.write_session(record, path)
            self.assertEqual(drive.read_session(path), record)
            self.assertEqual(record["version"], 1)
            self.assertTrue(record["started_at"].endswith("Z"))
            drive.remove_session(path)
            self.assertIsNone(drive.read_session(path))

    def test_seed_may_be_null(self):
        record = drive.session_record(1, 2, None, "g", [], "l", "c")
        self.assertIsNone(json.loads(json.dumps(record))["seed"])

    def test_paths_are_absolute_and_normalized(self):
        record = drive.session_record(1, 2, None, "a/b/../g.exe", [], "x/./l.log", "c/d/..")
        for key in ("exe", "log", "cwd"):
            self.assertTrue(os.path.isabs(record[key]))
            self.assertNotIn("..", record[key].split(os.sep))
        self.assertTrue(record["exe"].endswith(os.path.join("a", "g.exe")))

    def test_broken_file_is_ignored(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "session.json"
            path.write_text("not json", encoding="utf-8")
            self.assertIsNone(drive.read_session(path))


class StaleDetectionTests(unittest.TestCase):
    session = {"pid": 10, "port": 5000}

    def check(self, alive, status):
        return drive.check_session(self.session, lambda pid: alive, lambda port: status)

    def test_live_game_is_ok(self):
        self.assertEqual(self.check(True, {"pid": 10}), ("ok", ""))

    def test_dead_process_is_gone(self):
        kind, why = self.check(False, None)
        self.assertEqual(kind, "stale")
        self.assertEqual(why, "the game from .drive/session.json (pid 10) is gone")

    def test_other_pid_on_the_port(self):
        kind, why = self.check(True, {"pid": 11})
        self.assertEqual(kind, "stale")
        self.assertEqual(why, "port 5000 now answers with pid 11, not pid 10")

    def test_silent_port_is_not_stale(self):
        self.assertEqual(self.check(True, None)[0], "silent")

    def test_explicit_port_skips_the_session(self):
        self.assertEqual(drive.resolve_port(4242, path=Path("/nonexistent/session.json")), 4242)

    def test_no_session_gives_the_default_port(self):
        self.assertEqual(
            drive.resolve_port(None, path=Path("/nonexistent/session.json")), drive.DEFAULT_PORT
        )

    def test_session_port_is_used_and_stale_file_is_removed(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "session.json"
            drive.write_session(drive.session_record(10, 5000, None, "g", [], "l", "c"), path)
            port = drive.resolve_port(
                None, path, alive=lambda pid: True, status_of=lambda port: {"pid": 10}
            )
            self.assertEqual(port, 5000)
            with self.assertRaises(SystemExit):
                drive.resolve_port(None, path, alive=lambda pid: False, status_of=lambda p: None)
            self.assertFalse(path.exists())


class PortTests(unittest.TestCase):
    def test_picked_port_is_free_and_in_range(self):
        port = drive.pick_free_port()
        self.assertTrue(1 <= port <= 65535)
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", port))


class ArtifactTests(unittest.TestCase):
    lines = [
        '{"reason":"compiler-message","message":{}}',
        "not json at all",
        '{"reason":"compiler-artifact","target":{"name":"lib","kind":["lib"]},"executable":null}',
        '{"reason":"compiler-artifact","target":{"name":"driver_demo","kind":["example"]},'
        '"executable":"/t/examples/driver_demo"}',
        '{"reason":"compiler-artifact","target":{"name":"other","kind":["example"]},'
        '"executable":"/t/examples/other"}',
        '{"reason":"compiler-artifact","target":{"name":"game","kind":["bin"]},'
        '"executable":"/t/game"}',
        '{"reason":"build-finished","success":true}',
    ]

    def test_example_by_name(self):
        self.assertEqual(
            drive.find_executables(self.lines, "example", "driver_demo"), ["/t/examples/driver_demo"]
        )

    def test_default_bin(self):
        self.assertEqual(drive.find_executables(self.lines, "bin", None), ["/t/game"])

    def test_several_examples_without_a_name(self):
        self.assertEqual(len(drive.find_executables(self.lines, "example", None)), 2)

    def test_no_match(self):
        self.assertEqual(drive.find_executables(self.lines, "bin", "nope"), [])


class VerdictTests(unittest.TestCase):
    def test_all_zero_is_pass(self):
        self.assertEqual(drive.verdict_from_status({"checks_failed": 0, "reads_failed": 0}), 0)

    def test_any_counter_fails(self):
        self.assertEqual(drive.verdict_from_status({"checks_failed": 0, "reads_failed": 2}), 1)

    def test_other_fields_are_ignored(self):
        self.assertEqual(drive.verdict_from_status({"errors": ["x"], "failed_pipelines": [1]}), 0)

    def test_quit_exit_status(self):
        def result(code, verdict, killed=False):
            return {"exit_code": code, "verdict": verdict, "killed": killed}

        self.assertEqual(drive.quit_exit_status(result(0, 0)), 0)
        self.assertEqual(drive.quit_exit_status(result(1, 1)), 1)
        self.assertEqual(drive.quit_exit_status(result(2, 0)), 2)
        self.assertEqual(drive.quit_exit_status(result(None, 1)), 1)
        self.assertEqual(drive.quit_exit_status(result(None, 0)), 0)
        self.assertEqual(drive.quit_exit_status(result(None, None)), 0)
        self.assertEqual(drive.quit_exit_status(result(0, 0, killed=True)), 1)

    def test_quit_message_prefix(self):
        def result(code, verdict, killed=False):
            return {"pid": 5, "exit_code": code, "verdict": verdict, "killed": killed}

        self.assertEqual(drive.quit_message(result(0, 0), 10), "ok quit exit_code=0")
        self.assertEqual(
            drive.quit_message(result(1, 1), 10),
            "quit exit_code=1 (the game reported a failure)",
        )
        self.assertEqual(
            drive.quit_message(result(None, 0), 10),
            "ok quit verdict=0 (exit code not readable on this OS)",
        )
        self.assertEqual(
            drive.quit_message(result(None, 1), 10),
            "quit verdict=1 (exit code not readable on this OS; the driver's verdict)",
        )
        self.assertEqual(drive.quit_message(result(None, 0, True), 10), "killed pid=5 after 10s")

    def test_unreachable_hint(self):
        self.assertEqual(
            drive.unreachable_hint(None, False, "/w"),
            "\nno .drive/session.json in /w; run drive.py launch here, or pass --port",
        )
        self.assertEqual(drive.unreachable_hint(5000, False, "/w"), "")
        self.assertEqual(drive.unreachable_hint(None, True, "/w"), "")

    def test_readiness(self):
        self.assertTrue(drive.status_is_ready({"render_ready": True, "render_frame_count": 1}))
        self.assertFalse(drive.status_is_ready({"render_ready": True, "render_frame_count": None}))
        self.assertFalse(drive.status_is_ready({"render_ready": False, "render_frame_count": 5}))


class GameArgumentTests(unittest.TestCase):
    def test_off_screen_by_default(self):
        self.assertEqual(
            drive.build_game_args(5000, 7, False, ["--x"]),
            ["--drive-port", "5000", "--seed", "7", "--drive-off-screen", "--x"],
        )

    def test_on_screen_and_no_seed(self):
        self.assertEqual(drive.build_game_args(5000, None, True, []), ["--drive-port", "5000"])

    def test_extra_arguments_split_at_double_dash(self):
        self.assertEqual(
            drive.split_extra_arguments(["launch", "--seed", "1", "--", "--level", "2"]),
            (["launch", "--seed", "1"], ["--level", "2"]),
        )
        self.assertEqual(drive.split_extra_arguments(["status"]), (["status"], []))

    def test_double_dash_splits_only_for_launch(self):
        self.assertEqual(
            drive.split_extra_arguments(["--port", "5", "launch", "--", "-x"]),
            (["--port", "5", "launch"], ["-x"]),
        )
        self.assertEqual(
            drive.split_extra_arguments(["send", "launch", "--", "x"]),
            (["send", "launch", "--", "x"], []),
        )

    def test_global_port_stands_in_for_launch_port(self):
        parse = drive.build_parser().parse_args
        arguments = parse(["--port", "6000", "launch"])
        drive.apply_global_port(arguments)
        self.assertEqual(arguments.game_port, 6000)
        arguments = parse(["--port", "6000", "launch", "--port", "7000"])
        drive.apply_global_port(arguments)
        self.assertEqual(arguments.game_port, 7000)
        arguments = parse(["launch"])
        drive.apply_global_port(arguments)
        self.assertIsNone(arguments.game_port)

    def test_failed_session_write_kills_the_game(self):
        killed = []

        def broken_writer(record):
            raise OSError("disk full")

        with self.assertRaises(OSError):
            drive.write_session_or_kill(
                {"pid": 99}, broken_writer, killed.append, lambda: killed.append("removed")
            )
        self.assertEqual(killed, [99, "removed"])

    def test_cargo_command(self):
        arguments = drive.build_parser().parse_args(
            ["launch", "--example", "driver_demo", "--features", "a", "--release"]
        )
        self.assertEqual(
            drive.cargo_build_command(arguments),
            [
                "cargo", "build", "--message-format=json-render-diagnostics",
                "--example", "driver_demo", "--features", "a", "--release",
            ],
        )


if __name__ == "__main__":
    unittest.main()
