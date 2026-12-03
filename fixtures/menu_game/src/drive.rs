//! The driver hooks of the menu game. Compiled only with the `drive` feature.

use bevy::{prelude::*, remote::BrpResult};
use bevy_input_driver::{DriverAppExt, InputDriverPlugin};
use serde_json::Value;

use crate::{GameState, HeroName, PlayerHitPoints, Volume};

/// The exit code `crash_now` ends the game with.
const CRASH_EXIT_CODE: i32 = 3;

/// Adds the driver plugin, the state check `GameState`, the value checks, and `crash_now`.
pub fn add_driver(app: &mut App) {
    app.add_plugins(InputDriverPlugin::default())
        .add_driver_state::<GameState>()
        .add_check("player_hp", player_hit_points)
        .add_check("hero_name", hero_name)
        .add_check("master_volume", master_volume)
        .add_remote_method("crash_now", crash_now);
}

fn player_hit_points(hit_points: Res<PlayerHitPoints>) -> i64 {
    hit_points.0
}

fn hero_name(name: Res<HeroName>) -> String {
    name.0.clone()
}

fn master_volume(volume: Res<Volume>) -> f32 {
    volume.0
}

/// Ends the process with a failing code before the reply is sent. Writing `AppExit` instead would
/// let the frame finish and the command report success, so a test could not tell a crash from
/// a normal command. The client sees the connection drop and reports `GameExited` with code 3.
fn crash_now(In(_parameters): In<Option<Value>>) -> BrpResult {
    std::process::exit(CRASH_EXIT_CODE)
}
