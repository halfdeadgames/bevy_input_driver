"""Tests for the status text and the entities table of tools/drive.py. No game is started. Run: python -I -m unittest discover -s tools -p test_drive_status.py"""

import io
import sys
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import drive  # noqa: E402


def sample_status() -> dict:
    return {
        "frame_count": 212,
        "idle": True,
        "queue_length": 0,
        "waiting": None,
        "seed": 7,
        "paused": False,
        "speed": 1.0,
        "fixed_step_milliseconds": None,
        "window_size": [1280, 720],
        "window_minimized": False,
        "window_os_focused": None,
        "render_ready": True,
        "pipelines_pending": 0,
        "script_loaded": None,
        "errors": [],
        "checks_failed": 0,
        "targets_failed": 0,
    }


class StatusTextTests(unittest.TestCase):
    def test_a_healthy_status_matches_the_documented_text(self):
        lines = drive.format_status_lines(
            sample_status(), [{"name": "GameState", "current": "MainMenu", "values": None}]
        )
        self.assertEqual(
            lines,
            [
                "frame       212",
                "window      1280x720 minimized=false",
                "time        paused=false speed=1.0 fixed_step=none",
                "seed        7",
                "queue       idle (0 queued)",
                "ready       yes",
                "states      GameState=MainMenu",
                "failures    none",
            ],
        )

    def test_the_states_line_is_left_out_when_states_could_not_be_read(self):
        lines = drive.format_status_lines(sample_status(), None)
        self.assertFalse(any(line.startswith("states") for line in lines))

    def test_a_state_without_a_value_shows_none(self):
        lines = drive.format_status_lines(
            sample_status(), [{"name": "Mode", "current": None, "values": None}]
        )
        self.assertIn("states      Mode=none", lines)

    def test_focus_fixed_step_and_a_missing_seed_are_shown(self):
        status = sample_status()
        status.update(window_os_focused=True, fixed_step_milliseconds=16.6, seed=None)
        status["paused"] = True
        lines = drive.format_status_lines(status, [])
        self.assertIn("window      1280x720 minimized=false focused=true", lines)
        self.assertIn("time        paused=true speed=1.0 fixed_step=16.6ms", lines)
        self.assertIn("seed        none", lines)

    def test_a_busy_queue_shows_the_script_and_the_wait(self):
        status = sample_status()
        status.update(
            idle=False,
            queue_length=3,
            script_loaded="scripts/demo.drive",
            waiting={
                "command": "wait_until",
                "text": "wait_until GameState == Playing",
                "seconds_left": 3.24,
            },
            render_ready=False,
            pipelines_pending=2,
        )
        lines = drive.format_status_lines(status, [])
        self.assertIn("queue       busy (3 queued) script=scripts/demo.drive", lines)
        self.assertIn("waiting     wait_until GameState == Playing (3.2s left)", lines)
        self.assertIn("ready       no (2 pipelines pending)", lines)

    def test_only_failure_counters_above_zero_and_the_errors_are_shown(self):
        status = sample_status()
        status.update(checks_failed=2, errors=["expect score: expected 6, got 5", "second"])
        lines = drive.format_status_lines(status, [])
        self.assertIn("failures    checks_failed=2", lines)
        self.assertIn("errors      expect score: expected 6, got 5", lines)
        self.assertIn("            second", lines)
        self.assertNotIn("failures    none", lines)
        self.assertFalse(any("targets_failed" in line for line in lines))

    def test_skipped_commands_count_as_failures(self):
        status = sample_status()
        status["commands_skipped"] = 3
        lines = drive.format_status_lines(status, [])
        self.assertIn("failures    commands_skipped=3", lines)
        self.assertNotIn("failures    none", lines)

    def test_optional_lines_appear_only_when_they_have_something_to_say(self):
        quiet = drive.format_status_lines(sample_status(), [])
        for key in ("pipelines", "input", "screenshots"):
            self.assertFalse(any(line.startswith(key) for line in quiet), key)
        status = sample_status()
        status.update(
            failed_pipelines=[{"label": "ui_pipeline", "shader_paths": [], "error": "bad\nmore"}],
            real_input_blocked=True,
            screenshots_saved=[
                {"path": "a.png", "image_size": [4, 3], "region": None, "clipped": False},
                {
                    "path": "b.png",
                    "image_size": [2, 2],
                    "region": [0.0, 0.0, 2.0, 2.0],
                    "clipped": True,
                },
            ],
            screenshots_saved_count=2,
            pending_screenshots=["c.png"],
        )
        lines = drive.format_status_lines(status, [])
        self.assertIn("pipelines   failed ui_pipeline: bad", lines)
        self.assertIn("input       real input blocked", lines)
        self.assertIn("screenshots 2 saved, 1 pending", lines)

    def test_the_saved_screenshot_count_can_exceed_the_listed_records(self):
        status = sample_status()
        status.update(
            screenshots_saved=[{"path": "a.png", "image_size": [1, 1], "region": None, "clipped": False}],
            screenshots_saved_count=75,
        )
        lines = drive.format_status_lines(status, [])
        self.assertIn("screenshots 75 saved, 0 pending", lines)

    def test_read_states_returns_none_quietly_when_nothing_answers(self):
        errors = io.StringIO()
        with redirect_stderr(errors):
            self.assertIsNone(drive.read_states(1, timeout=0.2))
        self.assertEqual(errors.getvalue(), "")

    def test_a_minimized_window_without_a_size_is_shown(self):
        status = sample_status()
        status.update(window_size=None, window_minimized=True)
        lines = drive.format_status_lines(status, [])
        self.assertIn("window      none minimized=true", lines)

    def test_print_status_text_prints_every_line(self):
        output = io.StringIO()
        with redirect_stdout(output):
            drive.print_status_text(sample_status(), None)
        self.assertEqual(output.getvalue().splitlines()[0], "frame       212")

    def test_status_takes_a_json_flag(self):
        parser = drive.build_parser()
        self.assertTrue(parser.parse_args(["status", "--json"]).json)
        self.assertFalse(parser.parse_args(["status"]).json)


class EntitiesTableTests(unittest.TestCase):
    def test_the_entities_table_has_a_components_column(self):
        reply = {
            "named_entities": [
                {
                    "name": "PlayButton",
                    "entity": 4,
                    "parent": None,
                    "disabled": False,
                    "components": ["Button", "Node"],
                    "components_omitted": 2,
                },
                {"name": "Title", "entity": 5, "parent": None, "disabled": False, "components": []},
            ],
            "named_entities_omitted": 0,
        }
        output = io.StringIO()
        with redirect_stdout(output):
            drive.print_list_section("entities", reply)
        lines = output.getvalue().splitlines()
        self.assertTrue(lines[0].split()[-1] == "COMPONENTS", lines[0])
        self.assertTrue(lines[1].endswith("Button, Node, +2 more"), lines[1])
        self.assertTrue(lines[2].endswith("-"), lines[2])


if __name__ == "__main__":
    unittest.main()
