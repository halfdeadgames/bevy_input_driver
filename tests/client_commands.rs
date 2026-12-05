//! Every command the typed Rust client can build must parse with the game's own parser.
//!
//! Run with `cargo test -p bevy_input_driver --features client`.

#![cfg(feature = "client")]

use std::time::Duration;

use bevy_input_driver::client::{Check, Command, Key, Target};
use bevy_input_driver::remote::parse_send_parameters;

fn assert_parses(command: &Command) {
    let json = bevy_input_driver::client::__private::command_json(command);
    let parsed = parse_send_parameters(Some(json.clone()))
        .map_err(|problem| format!("{command} as {json} did not parse: {problem:?}"));
    match parsed {
        Ok(commands) => assert_eq!(commands.len(), 1, "{command} as {json}"),
        Err(message) => panic!("{message}"),
    }
}

#[test]
fn every_command_variant_parses() {
    let commands = [
        Command::WaitForFirstFrame,
        Command::Click(Target::named("New Game")),
        Command::Click(Target::named("Start").at_fraction(0.9, 0.5)),
        Command::Click(Target::text("Options")),
        Command::Click(Target::pixel(10.0, 20.5)),
        Command::Click(Target::kind("entity_center").with("name", "Rock")),
        Command::Drag {
            from: Target::named("Volume Handle"),
            to: Target::named("Volume Slider").at_fraction(0.25, 0.5),
        },
        Command::Drag {
            from: Target::pixel(1.0, 2.0),
            to: Target::pixel(30.0, 40.0),
        },
        Command::TypeText("Ayla".to_owned()),
        Command::PressKey(Key::Enter),
        Command::HoldKey(Key::ShiftLeft),
        Command::ReleaseKey(Key::ShiftLeft),
        Command::StepFrames(2),
        Command::Read("player_hp".to_owned()),
        Command::Screenshot {
            path: "shot.png".to_owned(),
            region: None,
        },
        Command::Screenshot {
            path: "shot.png".to_owned(),
            region: Some(Target::text("Options")),
        },
        Command::Screenshot {
            path: "shot.png".to_owned(),
            region: Some(Target::named("Panel")),
        },
        Command::Screenshot {
            path: "shot.png".to_owned(),
            region: Some(Target::pixel(5.0, 6.0)),
        },
        Command::WaitUntil {
            check: Check::new("state").equals("Playing"),
            timeout: Duration::from_secs(5),
        },
        Command::WaitUntil {
            check: Check::new("hp").not_equals(0),
            timeout: Duration::from_millis(1500),
        },
        Command::WaitUntil {
            check: Check::new("hp").less_than(5),
            timeout: Duration::from_secs(1),
        },
        Command::WaitUntil {
            check: Check::new("hp").greater_than(1.5),
            timeout: Duration::from_secs(1),
        },
        Command::WaitUntil {
            check: Check::new("hp"),
            timeout: Duration::from_secs(1),
        },
        Command::WaitUntil {
            check: Check::new("resource").with_arguments(serde_json::json!({"type": "Volume"})),
            timeout: Duration::from_secs(1),
        },
        Command::TimeFixedStep(Duration::from_millis(16)),
        Command::Quit,
        Command::Custom("demo/typed_text".to_owned()),
        Command::line("key_tap Escape"),
    ];
    for command in &commands {
        assert_parses(command);
    }
}

#[test]
fn every_window_command_variant_parses() {
    let commands = [
        Command::WindowMinimize,
        Command::WindowRestore,
        Command::Focus(true),
        Command::Focus(false),
        Command::Resize {
            width: 800,
            height: 600,
        },
    ];
    for command in &commands {
        assert_parses(command);
    }
}

#[test]
fn the_key_list_is_every_unit_variant_of_key_code() {
    use std::collections::BTreeSet;

    use bevy::input::keyboard::KeyCode;
    use bevy::reflect::{Typed, enums::VariantInfo};

    let game: BTreeSet<String> = KeyCode::type_info()
        .as_enum()
        .expect("KeyCode is an enum")
        .iter()
        .filter_map(|variant| match variant {
            VariantInfo::Unit(unit) => Some(unit.name().to_owned()),
            _ => None,
        })
        .collect();
    let client: BTreeSet<String> = Key::ALL.iter().map(|key| key.name().to_owned()).collect();
    let missing: Vec<_> = game.difference(&client).collect();
    let extra: Vec<_> = client.difference(&game).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "missing from Key: {missing:?}; not a KeyCode: {extra:?}"
    );
}

#[derive(serde::Serialize)]
enum GameState {
    Playing,
}

#[test]
fn value_builders_keep_their_json_and_take_any_serialize_value() {
    let json = |command: &Command| bevy_input_driver::client::__private::command_json(command);
    let wait = |check: Check| Command::WaitUntil {
        check,
        timeout: Duration::from_secs(5),
    };
    let expected = |check: serde_json::Value| {
        let mut object = serde_json::json!({"command": "wait_until", "timeout_seconds": 5.0});
        object
            .as_object_mut()
            .expect("an object")
            .extend(check.as_object().expect("an object").clone());
        object
    };
    assert_eq!(
        json(&wait(Check::new("state").equals("Playing"))),
        expected(serde_json::json!({"check": "state", "equals": "Playing"}))
    );
    assert_eq!(
        json(&wait(Check::new("hp").equals(20))),
        expected(serde_json::json!({"check": "hp", "equals": 20}))
    );
    assert_eq!(
        json(&wait(
            Check::new("hp").with_arguments(serde_json::json!({"row": 3}))
        )),
        expected(serde_json::json!({"check": "hp", "arguments": {"row": 3}}))
    );
    assert_eq!(
        json(&wait(Check::new("state").equals(GameState::Playing))),
        expected(serde_json::json!({"check": "state", "equals": "Playing"}))
    );
}

#[test]
fn every_key_parses() {
    for key in Key::ALL {
        assert_parses(&Command::PressKey(*key));
        assert_parses(&Command::HoldKey(*key));
        assert_parses(&Command::ReleaseKey(*key));
    }
}
