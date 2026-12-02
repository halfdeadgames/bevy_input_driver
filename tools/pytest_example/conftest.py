"""Shared fixture for the sample pytest tests. See test_menu_flow.py for how to run them."""

import os
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from drive_client import Game  # noqa: E402


@pytest.fixture
def game(tmp_path):
    """Launches the menu flow example off screen with seed 42, and always shuts it down.

    The game's log goes to pytest's temp folder for the test. Set the environment variable
    GAME_EXE to test a built game instead of the example.
    """
    log_path = tmp_path / "game.log"
    exe = os.environ.get("GAME_EXE")
    if exe:
        running = Game.launch(exe=exe, seed=42, log_path=log_path)
    else:
        running = Game.launch(example="s1_menu_flow", seed=42, log_path=log_path)
    try:
        yield running
    finally:
        running.close()
