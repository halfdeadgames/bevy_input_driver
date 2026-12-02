# Sample pytest tests for examples/s1_menu_flow.rs, written with tools/drive_client.py.
#
# Run from the crate folder:
#   pip install pytest        (pytest 8 or newer)
#   python -m pytest tools/pytest_example
# The first run builds the example with cargo, so it takes a while. Set GAME_EXE to a built game
# to skip the build.

import pytest

from drive_client import DriveError


def test_menu_flow(game):
    game.send('click "New Game"')
    game.send("wait_until exists(name=\"Enter your hero's name\") == true timeout_seconds=5s")
    game.send('type_text "Aria"', "key_tap Enter")
    game.send("wait_until GameState == Playing timeout_seconds=5s")
    assert game.read("GameState") == "Playing"
    assert game.read("hero_name") == "Aria"
    assert game.close() == 0


def test_a_misspelled_target_suggests_the_right_one(game):
    with pytest.raises(DriveError) as caught:
        game.send('click "Nwe Game"')
    message = str(caught.value)
    assert 'click "Nwe Game"' in message
    assert 'did you mean "New Game"?' in message


def test_list_names_the_registered_checks(game):
    names = {entry["name"] for entry in game.list("checks")["checks"]}
    assert {"hero_name", "GameState"} <= names
