//! Menu flow integration test. Runs with `cargo test --features drive --test menu`.
//! The game binary is built by cargo for us and launched off screen.

use std::time::Duration;

use bevy_input_driver::client::{Check, Command, Driver, DriverError, Key, Launch, Target};

/// Launches the game once per test. Dropping the `Driver` shuts the game down
/// (a polite `drive/quit` first, then a kill after a timeout), even when an assert panics.
fn launch_game(seed: u64) -> Result<Driver, DriverError> {
    Driver::launch(
        Launch::binary(env!("CARGO_BIN_EXE_my_roguelike"))
            .offscreen()
            .seed(seed)
            .fixed_time_step(Duration::from_millis(16))
            // Port 0 asks the OS for a free port, so tests can run in parallel.
            .port(0)
            .startup_timeout(Duration::from_secs(30)),
    )
}

#[test]
fn new_game_reaches_playing_state() -> Result<(), DriverError> {
    let mut driver = launch_game(42)?;

    // Every `send` blocks until the game reports the command finished.
    // An unfinished or failed command returns Err; there is no polling in the test.
    driver.send(Command::WaitForFirstFrame)?;
    driver.send(Command::Click(Target::named("New Game")))?;
    driver.send(Command::Click(Target::named("HeroNameField")))?;
    driver.send(Command::TypeText("Ayla".to_owned()))?;
    driver.send(Command::PressKey(Key::Enter))?;

    // Wait for a condition instead of sleeping; times out with a readable error.
    driver.wait_for(
        Check::new("GameState").equals("Playing"),
        Duration::from_secs(5),
    )?;

    // Typed values come back as typed values.
    let hit_points: i64 = driver.check("player_hp")?.as_i64()?;
    assert_eq!(hit_points, 20, "a new hero should start at full health");

    let hero_name: String = driver.check("hero_name")?.into_string()?;
    assert_eq!(hero_name, "Ayla");

    let screenshot = driver.screenshot()?;
    assert!(
        screenshot.path().exists(),
        "screenshot was reported but not written"
    );
    Ok(())
}

#[test]
fn empty_hero_name_stays_in_menu() -> Result<(), DriverError> {
    let mut driver = launch_game(7)?;
    driver.send(Command::WaitForFirstFrame)?;
    driver.send(Command::Click(Target::named("New Game")))?;
    driver.send(Command::PressKey(Key::Enter))?;

    // Let two frames pass so a wrongly accepted Enter would have changed state.
    driver.send(Command::StepFrames(2))?;

    // `assert_check!` compares against a check and panics with a full message on mismatch.
    bevy_input_driver::assert_check!(driver, "GameState" == "NameEntry");
    Ok(())
}

#[test]
fn drag_volume_slider_changes_setting() -> Result<(), DriverError> {
    let mut driver = launch_game(1)?;
    driver.send(Command::WaitForFirstFrame)?;
    driver.send(Command::Click(Target::named("Options")))?;
    driver.send(Command::Drag {
        from: Target::named("VolumeSlider/Handle"),
        to: Target::named("VolumeSlider/Track").at_fraction(0.25, 0.5),
    })?;

    let volume = driver.check("master_volume")?.as_f64()?;
    assert!(
        (volume - 0.25).abs() < 0.02,
        "volume was {volume}, expected about 0.25"
    );
    Ok(())
}

#[test]
fn unknown_target_reports_which_command_failed() -> Result<(), DriverError> {
    let mut driver = launch_game(3)?;
    driver.send(Command::WaitForFirstFrame)?;

    let error = driver
        .send(Command::Click(Target::named("Nonexistent Button")))
        .expect_err("clicking a missing node must fail");

    // Typed error: match on the kind, no string parsing.
    match &error {
        DriverError::CommandFailed { index, reason, .. } => {
            assert_eq!(*index, 1, "the click is the second command sent");
            assert!(
                reason.contains("Nonexistent Button"),
                "reason was: {reason}"
            );
        }
        other => panic!("expected CommandFailed, got {other:?}"),
    }
    // Display text is plain words for a human reading CI output, for example:
    // command 1 (click "Nonexistent Button") failed: no entity named "Nonexistent Button"
    assert!(error.to_string().contains("no entity named"));
    Ok(())
}

#[test]
fn game_crash_is_reported_not_hung() {
    let mut driver = launch_game(9).expect("the game should launch");
    driver
        .send(Command::WaitForFirstFrame)
        .expect("first frame should draw");

    // Ask the game to exit with a failing code (a debug hook the game registers as a command).
    let result = driver.send(Command::Custom("crash_now".to_owned()));
    let error = result.expect_err("the game exited, so the command cannot finish");
    assert!(
        matches!(error, DriverError::GameExited { exit, .. } if exit.code().is_some_and(|code| code != 0)),
        "expected GameExited with a nonzero code, got {error:?}"
    );
}
