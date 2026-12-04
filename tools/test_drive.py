"""Tests for the launcher parts of tools/drive.py. No game is started. Run: python -I -m unittest discover -s tools -p test_drive.py"""

import argparse
import contextlib
import http.client
import io
import json
import os
import socket
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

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
        self.assertEqual(drive.quit_exit_status(result(2, 0)), drive.EXIT_FAILED)
        self.assertEqual(drive.quit_exit_status(result(101, 1)), drive.EXIT_FAILED)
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


class ExitCodeTests(unittest.TestCase):
    def test_constants_follow_the_shared_scheme(self):
        self.assertEqual(drive.EXIT_TIMEOUT, 1)
        self.assertEqual(drive.EXIT_FAILED, 1)
        self.assertEqual(drive.EXIT_UNREACHABLE, 2)
        self.assertEqual(drive.EXIT_BRP_ERROR, 2)

    def test_wait_reply_mapping(self):
        ok = {"outcome": "ok"}
        self.assertEqual(drive.wait_exit_code({"done": True, "results": [ok]}), 0)
        self.assertEqual(
            drive.wait_exit_code({"done": True, "results": [ok, {"outcome": "failed"}]}),
            drive.EXIT_FAILED,
        )
        self.assertEqual(
            drive.wait_exit_code({"done": True, "results": [{"outcome": "skipped"}]}),
            drive.EXIT_FAILED,
        )
        self.assertEqual(
            drive.wait_exit_code({"done": True, "results": [ok], "missing": [{"id": 9}]}),
            drive.EXIT_FAILED,
        )
        self.assertEqual(drive.wait_exit_code({"done": False, "pending": [3]}), drive.EXIT_TIMEOUT)

    def test_result_lines(self):
        self.assertEqual(drive.result_line({"outcome": "ok", "text": "click Buy"}), "ok click Buy")
        self.assertEqual(
            drive.result_line({"outcome": "failed", "text": "expect a == 1", "message": "got 2"}),
            "FAIL expect a == 1: got 2",
        )
        self.assertEqual(drive.result_line({"outcome": "skipped", "text": "quit"}), "skip quit")

    def test_a_read_is_one_line(self):
        read = {"outcome": "ok", "text": "read x", "value": 5}
        self.assertEqual(drive.result_line(read), "ok read x = 5")
        failed = {"outcome": "failed", "text": "read nope", "message": "no check named nope"}
        self.assertEqual(drive.result_line(failed), "FAIL read nope: no check named nope")
        errored = {"outcome": "ok", "text": "read x", "message": "error: not ready"}
        self.assertEqual(drive.result_line(errored), "ok read x: error: not ready")

    def test_a_state_command_is_one_line(self):
        saved = {"outcome": "ok", "text": "save_state saves/a.sav"}
        self.assertEqual(drive.result_line(saved), "ok saved saves/a.sav")
        loaded = {"outcome": "ok", "text": "load_state saves/a.sav"}
        self.assertEqual(drive.result_line(loaded), "ok loaded saves/a.sav")

    def test_json_object_has_the_documented_keys(self):
        reply = {"done": True, "results": [{"outcome": "ok"}]}
        value = drive.wait_json_object(reply, [4], 0)
        self.assertEqual(
            sorted(value),
            ["done", "ended", "exit_code", "ids", "missing", "ok", "pending", "results"],
        )
        self.assertTrue(value["ok"])
        self.assertEqual(value["ids"], [4])


class DurationTests(unittest.TestCase):
    def test_accepted_forms(self):
        cases = {"30": 30.0, "1.5": 1.5, "500ms": 0.5, "30s": 30.0, "2m": 120.0, "1.5s": 1.5}
        for text, seconds in cases.items():
            self.assertAlmostEqual(drive.parse_duration(text), seconds, msg=text)

    def test_bad_text_names_the_value(self):
        import argparse

        for text in ["", "abc", "-5", "5h", "1..2s", "ms"]:
            with self.assertRaises(argparse.ArgumentTypeError) as caught:
                drive.parse_duration(text)
            self.assertIn(repr(text), str(caught.exception))

    def test_parser_uses_it(self):
        arguments = drive.build_parser().parse_args(["wait", "--timeout", "2m"])
        self.assertEqual(arguments.timeout, 120.0)
        with self.assertRaises(SystemExit) as caught:
            drive.build_parser().parse_args(["wait", "--timeout", "soon"])
        self.assertEqual(caught.exception.code, 2)


class RunSummaryTests(unittest.TestCase):
    ids = [1, 2, 3]
    source_lines = [7, 8, 9]

    def reply(self, outcomes, done=True, pending=()):
        results = [
            {"id": command_id, "text": f"cmd{command_id}", "outcome": outcome, "message": "bad"}
            for command_id, outcome in zip(self.ids, outcomes)
        ]
        return {"done": done, "results": results, "pending": list(pending), "missing": []}

    def summary(self, reply, **keywords):
        return drive.run_summary(
            "tests/buy_sword.drive", self.ids, self.source_lines, reply, 600, **keywords
        )

    def test_passing_run(self):
        summary = self.summary(self.reply(["ok", "ok", "ok"]))
        self.assertTrue(summary["ok"])
        self.assertEqual((summary["passed"], summary["commands"]), (3, 3))
        self.assertEqual(drive.run_exit_code(summary), 0)
        self.assertEqual(
            drive.run_verdict_line(summary, 30), "PASS buy_sword.drive (3 of 3 commands, 0.6 s)"
        )
        self.assertEqual(drive.run_result_line(summary["results"][0]), "line 7 ok cmd1")

    def test_failing_run_names_the_first_failure_line(self):
        summary = self.summary(self.reply(["ok", "failed", "skipped"]))
        self.assertFalse(summary["ok"])
        self.assertEqual(drive.run_exit_code(summary), drive.EXIT_FAILED)
        self.assertEqual(summary["failures"], [{"line": 8, "text": "cmd2", "message": "bad"}])
        self.assertEqual(drive.run_verdict_line(summary, 30), "FAIL buy_sword.drive line 8: bad")
        self.assertEqual(
            [drive.run_result_line(result) for result in summary["results"]],
            ["line 7 ok cmd1", "line 8 FAIL cmd2: bad", "line 9 skip cmd3"],
        )
        self.assertEqual(json.loads(json.dumps(summary))["results"][1]["line"], 8)

    def test_timeout_names_the_pending_lines(self):
        reply = self.reply(["ok"], done=False, pending=[2, 3])
        summary = self.summary(reply, ended="timed_out")
        self.assertEqual(drive.run_exit_code(summary), drive.EXIT_TIMEOUT)
        self.assertEqual(
            drive.run_verdict_line(summary, 30),
            "FAIL buy_sword.drive: timed out after 30 seconds; lines still pending: 8, 9",
        )

    def test_game_exit_uses_its_code(self):
        passed = self.summary(None, ended="game_exited", exit_code=0)
        self.assertEqual(drive.run_exit_code(passed), 0)
        self.assertEqual(passed["unread"], 3)
        self.assertIn("PASS", drive.run_verdict_line(passed, 30))
        failed = self.summary(None, ended="game_exited", exit_code=101)
        self.assertEqual(drive.run_exit_code(failed), drive.EXIT_FAILED)
        self.assertIn("exited with code 101", drive.run_verdict_line(failed, 30))
        unknown = self.summary(None, ended="game_exited")
        self.assertEqual(drive.run_exit_code(unknown), drive.EXIT_FAILED)
        self.assertIn("without quit", drive.run_verdict_line(unknown, 30))

    def test_error_reply_maps_to_the_file_line(self):
        line, message = drive.split_script_error("command 1: unknown check", [7, 8, 9])
        self.assertEqual((line, message), (8, "unknown check"))
        self.assertEqual(drive.split_script_error("odd", [7]), (None, "odd"))


class LaunchHelperTests(unittest.TestCase):
    def test_port_in_use_names_the_pid(self):
        self.assertEqual(
            drive.port_in_use_message(15702, {"pid": 9120}),
            "port 15702 is already used by pid 9120 (a game with the driver); run drive.py quit "
            "--port 15702 first, or pick another port",
        )
        self.assertEqual(
            drive.port_in_use_message(15702, None),
            "port 15702 is already in use by another program; pick another port",
        )

    def test_check_port_free(self):
        drive.check_port_free(5000, accepts=lambda port: False)
        with self.assertRaises(drive.LaunchError) as caught:
            drive.check_port_free(5000, accepts=lambda port: True, status_of=lambda port: None)
        self.assertEqual(caught.exception.code, "port_in_use")

    def test_launch_error_default_code(self):
        self.assertEqual(drive.LaunchError("x").code, "not_ready")
        self.assertEqual(drive.PortNeverOpened("x").code, "not_ready")


class SessionPathTests(unittest.TestCase):
    def test_precedence_of_option_environment_and_default(self):
        environment = {drive.SESSION_ENVIRONMENT_VARIABLE: "/env/session.json"}
        self.assertEqual(
            drive.resolve_session_path("/opt/session.json", environment), Path("/opt/session.json")
        )
        self.assertEqual(drive.resolve_session_path(None, environment), Path("/env/session.json"))
        self.assertEqual(drive.resolve_session_path(None, {}), drive.SESSION_PATH)
        self.assertEqual(
            drive.resolve_session_path(None, {drive.SESSION_ENVIRONMENT_VARIABLE: ""}),
            drive.SESSION_PATH,
        )

    def test_log_sits_beside_the_session(self):
        self.assertEqual(
            drive.log_path_beside(Path("/work/.drive/session.json")), Path("/work/.drive/game.log")
        )

    def test_explicit_port_beats_the_session_file(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "session.json"
            drive.write_session(drive.session_record(10, 5000, None, "g", [], "l", "c"), path)
            self.assertEqual(drive.resolve_port(4242, path), 4242)
            port = drive.resolve_port(
                None, path, alive=lambda pid: True, status_of=lambda port: {"pid": 10}
            )
            self.assertEqual(port, 5000)

    def test_unreachable_hint_names_the_path(self):
        hint = drive.unreachable_hint(None, False, "/w", Path("/x/session.json"))
        self.assertIn("/x/session.json", hint)

    def test_global_option_and_split(self):
        arguments = drive.build_parser().parse_args(["--session", "/x/s.json", "status"])
        self.assertEqual(arguments.session, "/x/s.json")
        self.assertEqual(
            drive.split_extra_arguments(["--session", "/x/s.json", "launch", "--", "-x"]),
            (["--session", "/x/s.json", "launch"], ["-x"]),
        )


class QuitMessageTests(unittest.TestCase):
    def test_dead_game_message(self):
        self.assertEqual(
            drive.no_game_message(
                {"pid": 18244},
                Path(".drive/session.json"),
                101,
                "thread 'main' panicked at src/shop.rs:57",
            ),
            "no game is running: pid 18244 (from .drive/session.json) has exited with code 101. "
            "Last log line: thread 'main' panicked at src/shop.rs:57",
        )

    def test_dead_game_without_code_or_log(self):
        self.assertEqual(
            drive.no_game_message({"pid": 7}, Path(".drive/session.json"), None, ""),
            "no game is running: pid 7 (from .drive/session.json) has exited.",
        )


def invoke(function, *positional):
    """Calls function, returning (exit code or None, standard output, standard error)."""
    output, errors = io.StringIO(), io.StringIO()
    code = None
    with contextlib.redirect_stdout(output), contextlib.redirect_stderr(errors):
        try:
            function(*positional)
        except SystemExit as stop:
            code = stop.code
    return code, output.getvalue(), errors.getvalue()


def only_object(test, text):
    """Asserts that text is exactly one JSON object line and returns it."""
    lines = text.strip().splitlines()
    test.assertEqual(len(lines), 1, text)
    return json.loads(lines[0])


class JsonOutputTestCase(unittest.TestCase):
    def tearDown(self):
        drive.set_json_output(False)

    def write_file(self, name, content):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        path = Path(folder.name) / name
        if isinstance(content, bytes):
            path.write_bytes(content)
        else:
            path.write_text(content, encoding="utf-8")
        return str(path)

    def run_arguments(self, path, as_json=False):
        return argparse.Namespace(
            path=path,
            action="run",
            json=as_json,
            timeout=5.0,
            port=5000,
            session_path=Path("/nonexistent/session.json"),
        )


class ErrorReplyTextTests(JsonOutputTestCase):
    def reply_error(self, error, origin=None):
        output, errors = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(output), contextlib.redirect_stderr(errors):
            with self.assertRaises(SystemExit) as exited:
                drive.exit_for_reply_error(error, origin)
        return exited.exception.code, output.getvalue(), errors.getvalue()

    def test_an_error_reply_is_one_plain_line(self):
        error = {"code": -32602, "message": 'command 0: no check named "scor"'}
        code, output, errors = self.reply_error(error)
        self.assertEqual(code, drive.EXIT_BRP_ERROR)
        self.assertEqual(output, "")
        self.assertEqual(errors, 'error: command 0: no check named "scor"\n')

    def test_an_error_reply_from_a_file_names_the_file_line_once(self):
        error = {"code": -32602, "message": 'command 1: no check named "scor"'}
        code, output, errors = self.reply_error(error, ("t.drive", [3, 7]))
        self.assertEqual(code, drive.EXIT_BRP_ERROR)
        self.assertEqual(errors, 't.drive line 7: no check named "scor"\n')

    def test_under_json_stdout_gets_one_object(self):
        drive.set_json_output(True)
        code, output, errors = self.reply_error({"code": -32602, "message": "bad"})
        self.assertEqual(json.loads(output)["error"], "error_reply")
        self.assertEqual(errors, "error: bad\n")


class RunRefusalTests(JsonOutputTestCase):
    def test_empty_file_is_refused_before_sending(self):
        path = self.write_file("empty.drive", "# only a comment\n\n")
        sent = []
        with mock.patch.object(drive, "call_raw", side_effect=lambda *a, **k: sent.append(a)):
            code, output, _ = invoke(drive.run_script, self.run_arguments(path))
            self.assertEqual(code, drive.EXIT_NOT_RUN)
            self.assertEqual(output.strip(), f"{path}: nothing to run (no commands)")
            code, output, _ = invoke(drive.run_script, self.run_arguments(path, True))
        self.assertEqual(code, drive.EXIT_NOT_RUN)
        self.assertEqual(sent, [])
        reply = only_object(self, output)
        self.assertEqual((reply["ok"], reply["error"]), (False, "no_commands"))

    def test_wrong_number_of_ids_is_never_a_pass(self):
        path = self.write_file("two.drive", "key_tap A\nkey_tap B\n")
        with mock.patch.object(drive, "call_raw", return_value={"ids": [1]}) as call:
            code, output, _ = invoke(drive.run_script, self.run_arguments(path))
            self.assertEqual(call.call_count, 1)
            self.assertEqual(code, drive.EXIT_NOT_RUN)
            self.assertIn("the game queued 1 of 2 commands", output)
            code, output, _ = invoke(drive.run_script, self.run_arguments(path, True))
        self.assertEqual(code, drive.EXIT_NOT_RUN)
        self.assertEqual(only_object(self, output)["error"], "queue_mismatch")


class FileProblemTests(JsonOutputTestCase):
    def test_unreadable_files_exit_2_without_a_traceback(self):
        with tempfile.TemporaryDirectory() as folder:
            cases = {
                "missing": str(Path(folder) / "nope.drive"),
                "folder": folder,
                "bytes": self.write_file("bad.drive", b"\xff\xfe\x00\xff"),
            }
            for name, path in cases.items():
                for action in ("run", "send-file"):
                    arguments = self.run_arguments(path)
                    arguments.action = action
                    code, _, errors = invoke(drive.load_commands, arguments)
                    self.assertEqual(code, drive.EXIT_NOT_RUN, name)
                    self.assertIn(path, errors, name)

    def test_bad_jsonl_line_under_run_is_a_rejection_with_its_line(self):
        path = self.write_file("bad.jsonl", '{"command":"quit"}\nnot json\n')
        code, output, _ = invoke(drive.load_commands, self.run_arguments(path, True))
        self.assertEqual(code, drive.EXIT_NOT_RUN)
        reply = only_object(self, output)
        self.assertEqual((reply["error"], reply["line"]), ("script_rejected", 2))
        code, output, _ = invoke(drive.load_commands, self.run_arguments(path))
        self.assertIn(f"{path} line 2:", output)
        self.assertIn("(nothing was run)", output)

    def test_bad_jsonl_line_under_send_file_is_a_bad_file(self):
        path = self.write_file("bad.jsonl", "not json\n")
        arguments = self.run_arguments(path, True)
        arguments.action = "send-file"
        drive.set_json_output(True)
        code, output, errors = invoke(drive.load_commands, arguments)
        self.assertEqual(code, drive.EXIT_NOT_RUN)
        self.assertEqual(only_object(self, output)["error"], "bad_file")
        self.assertIn("line 1", errors)

    def test_reply_that_is_not_json_is_a_bad_reply(self):
        with mock.patch.object(
            drive.urllib.request, "urlopen", return_value=io.BytesIO(b"<html>hi</html>")
        ):
            with self.assertRaises(drive.DriverBadReply):
                drive.call_raw(5000, "drive/status")
        with mock.patch.object(
            drive.urllib.request, "urlopen", return_value=io.BytesIO(b"[1, 2]")
        ):
            with self.assertRaises(drive.DriverBadReply):
                drive.call_raw(5000, "drive/status")


class LostConnectionTests(JsonOutputTestCase):
    lost = [
        http.client.RemoteDisconnected("Remote end closed connection without response"),
        ConnectionResetError("reset"),
        ConnectionAbortedError("aborted"),
        http.client.IncompleteRead(b"par"),
    ]
    send_reply = b'{"jsonrpc":"2.0","id":1,"result":{"queued":1,"ids":[1]}}'

    def test_a_closed_connection_is_unreachable_not_a_bad_reply(self):
        for problem in self.lost:
            with mock.patch.object(drive.urllib.request, "urlopen", side_effect=problem):
                with self.assertRaises(drive.DriverUnreachable, msg=repr(problem)):
                    drive.call_raw(5000, "drive/wait")

    def test_send_wait_treats_a_lost_connection_as_the_game_exiting(self):
        for problem in self.lost:
            arguments = argparse.Namespace(
                port=5000,
                timeout=5.0,
                json=False,
                wait=True,
                session_path=Path("/nonexistent/session.json"),
            )
            replies = [io.BytesIO(self.send_reply), problem]
            with mock.patch.object(drive.urllib.request, "urlopen", side_effect=replies):
                with mock.patch.object(drive, "exit_code_after_game_ended", return_value=0):
                    code, output, _ = invoke(drive.send_commands, arguments, ["quit"])
            self.assertIsNone(code, repr(problem))
            self.assertEqual(output.strip(), "ok the game exited with code 0")

    def test_run_treats_a_lost_connection_as_the_game_exiting(self):
        path = self.write_file("quit.drive", "quit\n")
        for problem in self.lost:
            for exit_code, expected in ((0, None), (101, drive.EXIT_FAILED)):
                replies = [io.BytesIO(self.send_reply), problem]
                with mock.patch.object(drive.urllib.request, "urlopen", side_effect=replies):
                    with mock.patch.object(
                        drive, "exit_code_after_game_ended", return_value=exit_code
                    ):
                        code, output, _ = invoke(drive.run_script, self.run_arguments(path))
                self.assertEqual(code, expected, repr(problem))
                self.assertIn(f"the game exited with code {exit_code}", output)


class JsonErrorObjectTests(JsonOutputTestCase):
    def run_main(self, *argv, problem):
        with mock.patch.object(sys, "argv", ["drive.py", *argv]):
            with mock.patch.object(drive, "call_raw", side_effect=problem):
                return invoke(drive.main)

    def test_each_error_path_prints_one_object_under_json(self):
        cases = [
            (drive.DriverUnreachable("cannot reach"), drive.EXIT_UNREACHABLE, "unreachable"),
            (drive.DriverReplyError({"code": -1, "message": "bad"}), 2, "error_reply"),
            (drive.DriverTimeout(3), drive.EXIT_TIMEOUT, "timeout"),
            (drive.DriverBadReply("not json"), drive.EXIT_BRP_ERROR, "bad_reply"),
        ]
        for problem, expected_code, error in cases:
            code, output, errors = self.run_main(
                "--port", "5000", "send", "key_tap Space", "--json", problem=problem
            )
            self.assertEqual(code, expected_code, error)
            reply = only_object(self, output)
            self.assertEqual((reply["ok"], reply["error"]), (False, error))
            self.assertTrue(errors.strip(), error)

    def test_text_mode_prints_nothing_on_standard_output(self):
        code, output, _ = self.run_main(
            "--port", "5000", "send", "key_tap Space", problem=drive.DriverUnreachable("x")
        )
        self.assertEqual((code, output), (drive.EXIT_UNREACHABLE, ""))

    def test_interrupt_exits_130(self):
        code, output, _ = self.run_main(
            "--port", "5000", "send", "x", "--json", problem=KeyboardInterrupt()
        )
        self.assertEqual(code, 130)
        self.assertEqual(only_object(self, output)["error"], "interrupted")


class GameExitDuringWaitTests(JsonOutputTestCase):
    def finish(self, exit_code, as_json):
        arguments = argparse.Namespace(port=5000, timeout=5.0, json=as_json)
        with mock.patch.object(drive, "call", side_effect=drive.DriverUnreachable("gone")):
            with mock.patch.object(drive, "exit_code_after_game_ended", return_value=exit_code):
                return invoke(
                    lambda: drive.finish_wait(
                        arguments, game_was_reachable=True, sent_ids=[1, 2], exit_handle=object()
                    )
                )

    def test_code_zero_is_ok(self):
        code, output, _ = self.finish(0, False)
        self.assertIsNone(code)
        self.assertEqual(output.strip(), "ok the game exited with code 0")

    def test_other_code_fails_and_names_it(self):
        code, output, _ = self.finish(101, False)
        self.assertEqual(code, drive.EXIT_FAILED)
        self.assertEqual(output.strip(), "FAIL the game exited with code 101")

    def test_unreadable_code_fails_with_the_hint(self):
        code, output, _ = self.finish(None, False)
        self.assertEqual(code, drive.EXIT_FAILED)
        self.assertEqual(output.strip(), "FAIL the game exited before its results were read")

    def test_json_object_has_ended_and_exit_code(self):
        for exit_code, expected_ok in ((0, True), (3, False), (None, False)):
            code, output, _ = self.finish(exit_code, True)
            reply = only_object(self, output)
            self.assertEqual(reply["ended"], "game_exited")
            self.assertEqual(reply["exit_code"], exit_code)
            self.assertEqual(reply["ok"], expected_ok)
            self.assertNotIn("game_exited", reply.keys() - {"ended"})
            self.assertEqual(code, None if expected_ok else drive.EXIT_FAILED)

    def test_wait_without_a_prior_answer_still_raises(self):
        arguments = argparse.Namespace(port=5000, timeout=5.0)
        with mock.patch.object(drive, "call", side_effect=drive.DriverUnreachable("gone")):
            with self.assertRaises(drive.DriverUnreachable):
                drive.finish_wait(arguments)


class GameVerdictFallbackTests(JsonOutputTestCase):
    """When the exit code is unreadable, the game's own verdict line in game.log decides."""

    def finish(self, log_text, as_json, session_port=5000, status_pid=4120, custom_log=False):
        with tempfile.TemporaryDirectory() as folder:
            session_path = Path(folder) / "session.json"
            log_name = "custom.txt" if custom_log else "game.log"
            if session_port is not None:
                drive.write_session(
                    drive.session_record(
                        4120, session_port, None, "g", [], str(Path(folder) / log_name), "c"
                    ),
                    session_path,
                )
                if not custom_log:
                    # An older session file may lack `log`: game.log beside it is the fallback.
                    record = json.loads(session_path.read_text(encoding="utf-8"))
                    del record["log"]
                    session_path.write_text(json.dumps(record), encoding="utf-8")
            if log_text is not None:
                (Path(folder) / log_name).write_text(log_text, encoding="utf-8")
            arguments = argparse.Namespace(
                port=5000, timeout=5.0, json=as_json, session_path=session_path
            )
            with mock.patch.object(drive, "try_status", return_value={"pid": status_pid}):
                session = drive.confirm_session(arguments)
            with mock.patch.object(drive, "call", side_effect=drive.DriverUnreachable("gone")):
                with mock.patch.object(drive, "exit_code_after_game_ended", return_value=None):
                    return invoke(
                        lambda: drive.finish_wait(
                            arguments,
                            game_was_reachable=True,
                            sent_ids=[1],
                            exit_handle=object(),
                            session=session,
                        )
                    )

    def test_session_with_another_pid_gives_no_verdict(self):
        code, output, _ = self.finish("[drive] PASS a.drive\n", False, status_pid=99)
        self.assertEqual(code, drive.EXIT_FAILED)
        self.assertEqual(output.strip(), "FAIL the game exited before its results were read")

    def test_log_field_of_the_session_is_read(self):
        code, output, _ = self.finish("[drive] PASS a.drive\n", False, custom_log=True)
        self.assertIsNone(code)
        self.assertIn('"PASS a.drive"', output)

    def test_pass_verdict_exits_zero(self):
        code, output, _ = self.finish("noise\n[drive] PASS menu_flow.drive\n", False)
        self.assertIsNone(code)
        self.assertEqual(
            output.strip(),
            'ok the game exited; its driver verdict was "PASS menu_flow.drive" '
            "(the process exit code could not be read)",
        )

    def test_fail_verdict_keeps_the_line_number(self):
        code, output, _ = self.finish("[drive] FAIL menu_flow.drive (line 15)\n", False)
        self.assertEqual(code, drive.EXIT_FAILED)
        self.assertEqual(
            output.strip(),
            'FAIL the game exited; its driver verdict was "FAIL menu_flow.drive (line 15)" '
            "(the process exit code could not be read)",
        )

    def test_no_verdict_keeps_the_old_message(self):
        code, output, _ = self.finish("[drive] starting\n", False)
        self.assertEqual(code, drive.EXIT_FAILED)
        self.assertEqual(output.strip(), "FAIL the game exited before its results were read")

    def test_missing_log_keeps_the_old_message(self):
        code, output, _ = self.finish(None, False)
        self.assertEqual(code, drive.EXIT_FAILED)
        self.assertEqual(output.strip(), "FAIL the game exited before its results were read")

    def test_per_command_result_lines_are_ignored(self):
        log = "[drive] PASS a.drive\n[drive]  6 FAIL  click Buy\n[drive]  7 PASS key_tap\n"
        code, output, _ = self.finish(log, False)
        self.assertIsNone(code)
        self.assertIn('"PASS a.drive"', output)

    def test_script_not_run_verdict_is_a_fail(self):
        code, output, _ = self.finish("[drive] FAIL a.drive: script not run\n", False)
        self.assertEqual(code, drive.EXIT_FAILED)
        self.assertIn('"FAIL a.drive: script not run"', output)

    def test_log_of_a_session_with_another_port_is_not_used(self):
        code, output, _ = self.finish("[drive] PASS a.drive\n", False, session_port=6000)
        self.assertEqual(code, drive.EXIT_FAILED)
        self.assertEqual(output.strip(), "FAIL the game exited before its results were read")

    def test_no_session_is_not_used(self):
        code, _, _ = self.finish("[drive] PASS a.drive\n", False, session_port=None)
        self.assertEqual(code, drive.EXIT_FAILED)

    def test_json_has_verdict_and_null_exit_code(self):
        code, output, _ = self.finish("[drive] PASS a.drive\n", True)
        reply = only_object(self, output)
        self.assertIsNone(code)
        self.assertEqual(reply["verdict"], "PASS a.drive")
        self.assertIsNone(reply["exit_code"])
        self.assertTrue(reply["ok"])
        code, output, _ = self.finish("nothing\n", True)
        reply = only_object(self, output)
        self.assertIsNone(reply["verdict"])
        self.assertFalse(reply["ok"])

    def test_run_summary_and_verdict_line_follow_the_verdict(self):
        passed = drive.run_summary(
            "a.drive", [1, 2], [1, 2], None, 5, "game_exited", None, "PASS a.drive"
        )
        self.assertTrue(passed["ok"])
        self.assertEqual(passed["verdict"], "PASS a.drive")
        self.assertEqual(drive.run_exit_code(passed), 0)
        self.assertEqual(
            drive.run_verdict_line(passed, 30),
            'PASS a.drive (the game exited; its driver verdict was "PASS a.drive"; '
            "the process exit code could not be read; 2 of 2 commands had no result read)",
        )
        failed = drive.run_summary(
            "a.drive", [1, 2], [1, 2], None, 5, "game_exited", None, "FAIL a.drive (line 2)"
        )
        self.assertEqual(drive.run_exit_code(failed), drive.EXIT_FAILED)
        self.assertEqual(
            drive.run_verdict_line(failed, 30),
            'FAIL a.drive: the game exited; its driver verdict was "FAIL a.drive (line 2)" '
            "(the process exit code could not be read; 2 of 2 commands had no result read)",
        )


class QuitWithoutSessionTests(JsonOutputTestCase):
    def arguments(self):
        return argparse.Namespace(
            port=5000, session_path=Path("/nonexistent/session.json"), json=True, timeout=1.0
        )

    def test_json_object_when_the_quit_was_sent(self):
        with mock.patch.object(drive, "try_status", return_value={"pid": 1}):
            with mock.patch.object(drive, "send_quit"):
                code, output, _ = invoke(drive.quit_game, self.arguments())
        self.assertIsNone(code)
        reply = only_object(self, output)
        self.assertEqual(
            {key: reply[key] for key in ("ok", "sent", "port", "tracked")},
            {"ok": True, "sent": True, "port": 5000, "tracked": False},
        )
        self.assertIn("elapsed_ms", reply)

    def test_json_object_when_nothing_answers(self):
        with mock.patch.object(drive, "try_status", return_value=None):
            code, output, _ = invoke(drive.quit_game, self.arguments())
        self.assertEqual(code, drive.EXIT_NOT_RUN)
        reply = only_object(self, output)
        self.assertEqual((reply["ok"], reply["error"]), (False, "no_game"))


class ProgramMatchTests(unittest.TestCase):
    game = os.path.abspath(os.path.join("target", "debug", "my_game.exe"))

    def test_same_path_matches(self):
        self.assertTrue(drive.program_matches(self.game, self.game))

    def test_dots_are_folded(self):
        folded = os.path.join(os.path.dirname(self.game), ".", "..", "debug", "my_game.exe")
        self.assertTrue(drive.program_matches(folded, self.game))

    def test_case_is_ignored_on_windows_only(self):
        upper = self.game.upper()
        self.assertTrue(drive.program_matches(upper, self.game, windows=True))
        self.assertFalse(drive.program_matches(upper, self.game, windows=False))

    def test_another_program_does_not_match(self):
        other = os.path.abspath(os.path.join("Editor", "editor.exe"))
        self.assertFalse(drive.program_matches(other, self.game))

    def test_a_missing_path_never_matches(self):
        self.assertFalse(drive.program_matches(None, self.game))
        self.assertFalse(drive.program_matches(self.game, None))
        self.assertFalse(drive.program_matches("", ""))

    def test_relative_exe_is_taken_from_the_session_cwd(self):
        cwd = os.path.abspath("project")
        session = {"exe": os.path.join("target", "game.exe"), "cwd": cwd}
        self.assertEqual(
            drive.session_program(session), os.path.join(cwd, "target", "game.exe")
        )

    def test_session_without_exe_has_no_program(self):
        self.assertIsNone(drive.session_program({"pid": 4120}))


class UnconfirmedKillTests(JsonOutputTestCase):
    """A session pid whose port is silent is killed only when it runs the recorded game."""

    game = os.path.abspath(os.path.join("target", "debug", "my_game.exe"))
    editor = os.path.abspath(os.path.join("Program Files", "Editor", "editor.exe"))

    def session_file(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        path = Path(folder.name) / "session.json"
        record = drive.session_record(4120, 5000, None, self.game, [], "game.log", folder.name)
        drive.write_session(record, path)
        return path

    def quit_arguments(self, path, as_json=False):
        return argparse.Namespace(port=None, session_path=path, json=as_json, timeout=0.1)

    def run_quit(self, program, as_json=False):
        """Runs quit with every process call mocked; returns (code, output, errors, kills, path)."""
        path = self.session_file()
        kills = []
        with mock.patch.object(drive, "is_process_alive", return_value=True), mock.patch.object(
            drive, "try_status", return_value=None
        ), mock.patch.object(drive, "program_of_process", return_value=program), mock.patch.object(
            drive, "open_exit_handle", return_value=None
        ), mock.patch.object(drive, "wait_until_gone", return_value=False), mock.patch.object(
            drive, "send_quit"
        ), mock.patch.object(drive, "kill_process", side_effect=kills.append):
            code, output, errors = invoke(
                drive.quit_game, self.quit_arguments(path, as_json)
            )
        return code, output, errors, kills, path

    def test_another_program_is_not_killed(self):
        code, _, errors, kills, path = self.run_quit(self.editor)
        self.assertEqual(code, drive.EXIT_NOT_RUN)
        self.assertEqual(kills, [])
        self.assertFalse(path.exists())
        self.assertIn(f"not stopped: pid 4120 is running {Path(self.editor).as_posix()}", errors)
        self.assertIn("the session is stale and was removed", errors)

    def test_an_unreadable_program_is_not_killed(self):
        code, _, errors, kills, path = self.run_quit(None)
        self.assertEqual(code, drive.EXIT_NOT_RUN)
        self.assertEqual(kills, [])
        self.assertFalse(path.exists())
        self.assertIn("could not be read, so it was not stopped", errors)

    def test_json_object_names_the_pid_and_both_programs(self):
        code, output, _, _, _ = self.run_quit(self.editor, as_json=True)
        self.assertEqual(code, drive.EXIT_NOT_RUN)
        reply = only_object(self, output)
        self.assertEqual((reply["ok"], reply["error"], reply["pid"]), (False, "stale_session", 4120))
        self.assertEqual((reply["program"], reply["game"]), (self.editor, self.game))
        self.assertIn("elapsed_ms", reply)

    def test_the_recorded_game_is_still_killed_when_it_hangs(self):
        code, _, _, kills, _ = self.run_quit(self.game)
        self.assertEqual(code, drive.EXIT_FAILED)
        self.assertEqual(kills, [4120])

    def test_launch_replace_does_not_kill_another_program(self):
        path = self.session_file()
        arguments = argparse.Namespace(session_path=path, replace=True, json=True)
        kills = []
        with mock.patch.object(drive, "is_process_alive", return_value=True), mock.patch.object(
            drive, "try_status", return_value=None
        ), mock.patch.object(
            drive, "program_of_process", return_value=self.editor
        ), mock.patch.object(drive, "kill_process", side_effect=kills.append):
            with self.assertRaises(drive.NotTheGame) as caught:
                drive.clear_old_session(arguments)
        self.assertEqual(kills, [])
        self.assertEqual(caught.exception.code, "stale_session")
        self.assertFalse(path.exists())
        code, output, _ = invoke(drive.fail_launch, arguments, caught.exception)
        self.assertEqual(code, drive.EXIT_NOT_RUN)
        self.assertEqual(only_object(self, output)["program"], self.editor)

    def test_a_confirmed_game_is_not_checked(self):
        session = {"pid": 4120, "port": 5000}
        reader = mock.Mock(return_value=None)
        kills = []
        with mock.patch.object(drive, "try_status", return_value={"pid": 4120}), mock.patch.object(
            drive, "open_exit_handle", return_value=None
        ), mock.patch.object(drive, "wait_until_gone", return_value=False), mock.patch.object(
            drive, "send_quit"
        ), mock.patch.object(drive, "kill_process", side_effect=kills.append):
            result = drive.stop_game(session, 0.1, Path("/nonexistent/s.json"), reader)
        reader.assert_not_called()
        self.assertEqual((result["killed"], kills), (True, [4120]))


class BadSessionRecordTests(unittest.TestCase):
    def read(self, pid, port):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "session.json"
            path.write_text(json.dumps({"version": 1, "pid": pid, "port": port}))
            errors = io.StringIO()
            with contextlib.redirect_stderr(errors):
                record = drive.read_session(path)
        return record, errors.getvalue()

    def test_pids_of_one_or_less_and_bools_are_refused(self):
        for pid in (-1, 0, 1, True, False, 4.5, "4120"):
            record, errors = self.read(pid, 5000)
            self.assertIsNone(record, repr(pid))
            self.assertIn("not a valid session file", errors)

    def test_ports_outside_1_to_65535_and_bools_are_refused(self):
        for port in (0, -5, 65536, True, None):
            record, _ = self.read(4120, port)
            self.assertIsNone(record, repr(port))

    def test_a_good_record_is_read(self):
        record, errors = self.read(4120, 65535)
        self.assertEqual((record["pid"], record["port"], errors), (4120, 65535, ""))

    def test_process_helpers_never_signal_pid_one_or_less(self):
        with mock.patch.object(drive.os, "kill") as kill, mock.patch.object(
            drive, "_kernel32"
        ) as kernel:
            for pid in (-1, 0, 1, True):
                drive.kill_process(pid)
                self.assertFalse(drive.is_process_alive(pid))
                self.assertIsNone(drive.program_of_process(pid))
        kill.assert_not_called()
        kernel.assert_not_called()


class HttpErrorTests(JsonOutputTestCase):
    send_reply = b'{"jsonrpc":"2.0","id":1,"result":{"queued":1,"ids":[1]}}'

    def http_error(self, code=500, reason="Internal Server Error"):
        return drive.urllib.error.HTTPError(
            "http://127.0.0.1:5000/", code, reason, {}, io.BytesIO(b"internal error")
        )

    def test_an_http_error_is_a_bad_reply_naming_the_status(self):
        for code, reason in ((500, "Internal Server Error"), (404, "Not Found")):
            with mock.patch.object(
                drive.urllib.request, "urlopen", side_effect=self.http_error(code, reason)
            ):
                with self.assertRaises(drive.DriverBadReply) as caught:
                    drive.call_raw(5000, "drive/wait")
            self.assertIn(f"HTTP error {code} ({reason})", str(caught.exception))

    def test_run_exits_2_and_never_says_the_game_exited(self):
        with tempfile.TemporaryDirectory() as folder:
            script = Path(folder) / "a.drive"
            script.write_text("wait_seconds 1\n", encoding="utf-8")
            log = Path(folder) / "game.log"
            log.write_text("[drive] PASS old.drive\n", encoding="utf-8")
            argv = [
                "drive.py", "--port", "5000", "--session", str(Path(folder) / "session.json"),
                "run", str(script),
            ]
            replies = [io.BytesIO(self.send_reply), self.http_error()]
            with mock.patch.object(sys, "argv", argv), mock.patch.object(
                drive.urllib.request, "urlopen", side_effect=replies
            ):
                code, output, errors = invoke(drive.main)
        self.assertEqual(code, drive.EXIT_BRP_ERROR)
        self.assertNotIn("PASS", output)
        self.assertNotIn("the game exited", output + errors)
        self.assertIn("HTTP error 500", errors)


class CounterCheckerTests(unittest.TestCase):
    def check(self, status_body, exit_body):
        import check_failure_counters

        with tempfile.TemporaryDirectory() as folder:
            source = Path(folder) / "src"
            source.mkdir()
            (source / "status.rs").write_text(
                f"pub struct DriverStatus {{\n{status_body}\n}}\n", encoding="utf-8"
            )
            (source / "checks.rs").write_text(
                "pub fn exit_for_failures(status: &DriverStatus) -> AppExit {\n"
                f"{exit_body}\n}}\n",
                encoding="utf-8",
            )
            output = io.StringIO()
            with mock.patch.object(sys, "argv", ["check", folder]):
                with contextlib.redirect_stdout(output):
                    code = check_failure_counters.main()
        return code, output.getvalue()

    def test_a_counter_named_only_in_a_comment_is_missing(self):
        code, output = self.check(
            "    pub new_failed: u64,",
            "    // status.new_failed\n    /* status.new_failed */\n    AppExit::Success",
        )
        self.assertEqual(code, 1)
        self.assertIn("MISSING\tnew_failed", output)

    def test_any_integer_type_and_visibility_counts(self):
        fields = "\n".join(
            [
                "    pub a_failed: u32,",
                "    pub(crate) b_failed: usize,",
                "    c_failed: i64,",
                "    pub d_failed: u64,",
                "    // pub old_failed: u64,",
            ]
        )
        code, output = self.check(fields, "    if status.d_failed > 0 { return; }")
        self.assertEqual(code, 1)
        self.assertTrue(output.startswith("4 failure counters in DriverStatus, 1 read"), output)
        for name in ("a_failed", "b_failed", "c_failed"):
            self.assertIn(f"MISSING\t{name}", output)

    def test_a_slash_pair_inside_a_string_is_not_a_comment(self):
        code, output = self.check(
            "    pub a_failed: u64,",
            '    let url = "http://x"; if status.a_failed > 0 { return; }',
        )
        self.assertEqual(code, 0, output)


class WindowsWaitTests(unittest.TestCase):
    def test_milliseconds_are_clamped_below_infinite(self):
        self.assertEqual(drive.windows_wait_milliseconds(1.5), 1500)
        self.assertEqual(drive.windows_wait_milliseconds(0), 0)
        self.assertEqual(drive.windows_wait_milliseconds(-3), 0)
        for seconds in (4294967.295, 10.0**9, float("inf")):
            self.assertEqual(drive.windows_wait_milliseconds(seconds), 0xFFFFFFFE)

    def test_durations_longer_than_a_day_are_usage_errors(self):
        self.assertEqual(drive.parse_duration("1440m"), 86400.0)
        for text in ("86401", "1441m", "9" * 400):
            with self.assertRaises(argparse.ArgumentTypeError) as caught:
                drive.parse_duration(text)
            self.assertIn("the most is one day", str(caught.exception))

    def test_quit_with_a_huge_timeout_exits_2(self):
        errors = io.StringIO()
        with contextlib.redirect_stderr(errors), self.assertRaises(SystemExit) as caught:
            drive.build_parser().parse_args(["quit", "--timeout", "100000"])
        self.assertEqual(caught.exception.code, 2)
        self.assertIn("too long", errors.getvalue())


class FakeClock:
    """A clock whose sleep moves time forward, so waits never really sleep."""

    def __init__(self):
        self.now = 1000.0

    def monotonic(self):
        return self.now

    def sleep(self, seconds):
        self.now += seconds


class FakeProcess:
    pid = 77

    def poll(self):
        return None


class AnswerLimitTests(unittest.TestCase):
    def wait(self, accepts, status, limit, check_port=True, timeout=60.0):
        clock = FakeClock()
        with (
            mock.patch.object(drive.time, "monotonic", clock.monotonic),
            mock.patch.object(drive.time, "sleep", clock.sleep),
            mock.patch.object(drive, "port_accepts_connections", lambda port: accepts),
            mock.patch.object(drive, "try_status", lambda port: status),
            mock.patch.object(drive, "status_is_ready", lambda status: False),
        ):
            return drive.wait_until_ready(
                FakeProcess(), 5000, timeout, Path("game.log"), check_port, limit
            )

    def test_silent_port_raises_the_retryable_error(self):
        with self.assertRaises(drive.PortNotAnswering) as caught:
            self.wait(True, None, drive.PORT_ANSWER_SECONDS)
        self.assertIsInstance(caught.exception, drive.RetryablePortProblem)
        self.assertIn("accepted a connection but did not answer drive/status in 15 seconds", str(caught.exception))
        self.assertEqual(caught.exception.code, "not_ready")

    def test_other_pid_raises_the_retryable_error(self):
        with self.assertRaises(drive.PortNotAnswering) as caught:
            self.wait(True, {"pid": 5}, drive.PORT_ANSWER_SECONDS)
        self.assertEqual(str(caught.exception), "port 5000 answers with pid 5, not the game's pid 77")

    def test_own_pid_not_ready_never_raises_it(self):
        with self.assertRaises(drive.LaunchError) as caught:
            self.wait(True, {"pid": 77}, drive.PORT_ANSWER_SECONDS, timeout=40.0)
        self.assertNotIsInstance(caught.exception, drive.RetryablePortProblem)
        self.assertIn("not ready after 40 seconds", str(caught.exception))

    def test_check_port_false_never_raises_it(self):
        with self.assertRaises(drive.LaunchError) as caught:
            self.wait(True, None, drive.PORT_ANSWER_SECONDS, check_port=False, timeout=40.0)
        self.assertNotIsInstance(caught.exception, drive.RetryablePortProblem)

    def test_no_limit_means_no_retryable_error(self):
        with self.assertRaises(drive.LaunchError) as caught:
            self.wait(True, None, None, timeout=40.0)
        self.assertNotIsInstance(caught.exception, drive.RetryablePortProblem)

    def test_port_never_opened_is_still_retryable(self):
        self.assertTrue(issubclass(drive.PortNeverOpened, drive.RetryablePortProblem))


class SpawnAndWaitTests(unittest.TestCase):
    def run_helper(self, outcomes, game_port=None):
        """Runs spawn_and_wait with wait_until_ready replaced by the given outcomes."""
        calls = []
        ports = iter([6001, 6002, 6003])

        def fake_wait(process, port, timeout, log, check_port, limit=None):
            calls.append((port, check_port, limit))
            outcome = outcomes[len(calls) - 1]
            if isinstance(outcome, Exception):
                raise outcome
            return outcome

        stopped = []
        with (
            mock.patch.object(drive, "pick_free_port", lambda: next(ports)),
            mock.patch.object(drive, "spawn_game", lambda exe, args, log: FakeProcess()),
            mock.patch.object(drive, "stop_process", stopped.append),
            mock.patch.object(drive, "wait_until_ready", fake_wait),
            contextlib.redirect_stderr(io.StringIO()) as err,
        ):
            try:
                result = drive.spawn_and_wait(
                    Path("g"),
                    None,
                    False,
                    [],
                    Path("game.log"),
                    60.0,
                    game_port,
                    on_retry=lambda message: err.write(message + "\n"),
                )
            except drive.LaunchError as problem:
                return problem, calls, stopped, err.getvalue()
        return result, calls, stopped, err.getvalue()

    def test_retries_once_on_a_new_port_and_uses_the_limit_only_first(self):
        problem = drive.PortNotAnswering("port 6001 is taken")
        result, calls, stopped, err = self.run_helper([problem, 2.5])
        self.assertEqual(result[1:2], (6002,))
        self.assertEqual(result[3], 2.5)
        self.assertEqual(calls, [(6001, True, drive.PORT_ANSWER_SECONDS), (6002, True, None)])
        self.assertEqual(len(stopped), 1)
        self.assertIn("port 6001 is taken; trying once more with a new port", err)

    def test_port_never_opened_retries_too(self):
        result, calls, _stopped, _err = self.run_helper([drive.PortNeverOpened("x"), 1.0])
        self.assertEqual(result[1], 6002)

    def test_gives_up_on_the_second_failure(self):
        outcomes = [drive.PortNotAnswering("one"), drive.PortNotAnswering("two")]
        result, calls, stopped, _err = self.run_helper(outcomes)
        self.assertIsInstance(result, drive.PortNotAnswering)
        self.assertEqual(len(calls), 2)
        self.assertEqual(len(stopped), 2)

    def test_given_port_is_never_retried_or_limited(self):
        result, calls, _stopped, _err = self.run_helper([drive.PortNotAnswering("x")], 7000)
        self.assertIsInstance(result, drive.PortNotAnswering)
        self.assertEqual(calls, [(7000, False, None)])

    def test_other_errors_are_not_retried(self):
        result, calls, stopped, _err = self.run_helper([drive.LaunchError("boom")])
        self.assertEqual(len(calls), 1)
        self.assertEqual(len(stopped), 1)


if __name__ == "__main__":
    unittest.main()
