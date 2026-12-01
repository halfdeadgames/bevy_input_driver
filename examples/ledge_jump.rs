//! The smallest game for the timing bug repro: a player that jumps from the ground onto a ledge.
//!
//! Run the script that drives it from the crate folder:
//!   cargo run --example ledge_jump -- --input-script examples/ledge_jump.drive
//!
//! `load_player` also clears the jump buffer, because that buffer is game state outside the save
//! file, and a jump pressed before the load must not fire on the loaded state.
//!
//! Why the script ends with the player at about [14.0, 3.25]. The simulation runs in `FixedUpdate`
//! at 60 Hz, so one tick lasts 1/60 s; the exact numbers below assume that. The script's
//! `time_fixed_step 16.6667ms` is 1/60 s within rounding, and its `expect` allows 0.5 (the real
//! run ends at x = 14.000023). Gravity is 20 units/s^2 and a jump starts with the velocity
//! (6.0, 13.25) units/s from the saved spot x = 8.0, y = 0.0. Each tick moves the player by the
//! exact constant-acceleration step, so after t seconds:
//!   y = 13.25 * t - 10 * t^2
//!   x = 8.0 + 6.0 * t
//! At t = 1 s (tick 60) y = 13.25 - 10 = 3.25, the top of the ledge, and x = 14.0. The player is
//! falling then (the apex is at t = 0.6625 s, tick 40), and the ledge starts at x = 12.0, so the
//! player is over it. `CONTACT_SKIN` lets the landing count when float rounding leaves y a hair
//! above 3.25. Landing happens on tick 60 of the 120 that `step_frames 120` runs, so the player
//! stands still on the ledge for the rest of the run and an off-by-one tick count cannot move it.

use std::path::Path;

use bevy::prelude::*;
use bevy_input_driver::{DriverAppExt, InputDriverPlugin};
use serde::{Deserialize, Serialize};

const PIXELS_PER_UNIT: f32 = 40.0;
const GRAVITY: f32 = 20.0;
const JUMP_VELOCITY: Vec2 = Vec2::new(6.0, 13.25);
const GROUND_HEIGHT: f32 = 0.0;
const LEDGE_LEFT: f32 = 12.0;
const LEDGE_RIGHT: f32 = 22.0;
const LEDGE_HEIGHT: f32 = 3.25;
const CONTACT_SKIN: f32 = 0.001;
const SPAWN_X: f32 = 2.0;
const PLAYER_SIZE: f32 = 1.0;
const FIXED_HERTZ: f64 = 60.0;

/// The player: where the feet are and how fast they move, in world units.
#[derive(Component, Reflect, Debug, Clone, Copy, PartialEq)]
#[reflect(Component)]
struct Player {
    position: Vec2,
    velocity: Vec2,
    grounded: bool,
}

impl Player {
    fn standing_at(x: f32) -> Self {
        Self {
            position: Vec2::new(x, GROUND_HEIGHT),
            velocity: Vec2::ZERO,
            grounded: true,
        }
    }
}

/// A jump key press read in `Update`, waiting for the next `FixedUpdate` tick to use it. A key
/// tap from the driver arrives while time is paused, and `FixedUpdate` does not run then.
#[derive(Resource, Debug, Default)]
struct JumpBuffer(bool);

/// What the save file holds: the player state as plain numbers, so a person can read and edit it.
#[derive(Serialize, Deserialize, Debug)]
struct PlayerSave {
    x: f32,
    y: f32,
    velocity_x: f32,
    velocity_y: f32,
    grounded: bool,
}

impl From<Player> for PlayerSave {
    fn from(player: Player) -> Self {
        Self {
            x: player.position.x,
            y: player.position.y,
            velocity_x: player.velocity.x,
            velocity_y: player.velocity.y,
            grounded: player.grounded,
        }
    }
}

impl From<PlayerSave> for Player {
    fn from(save: PlayerSave) -> Self {
        Self {
            position: Vec2::new(save.x, save.y),
            velocity: Vec2::new(save.velocity_x, save.velocity_y),
            grounded: save.grounded,
        }
    }
}

fn main() -> AppExit {
    App::new()
        .add_plugins(DefaultPlugins)
        .add_plugins(InputDriverPlugin::default())
        .insert_resource(Time::<Fixed>::from_hz(FIXED_HERTZ))
        .init_resource::<JumpBuffer>()
        .register_type::<Player>()
        .add_save_hooks(save_player, load_player)
        .add_check("player_position", player_position)
        .add_systems(Startup, spawn_scene)
        .add_systems(Update, (buffer_jump, draw_player).chain())
        .add_systems(FixedUpdate, (apply_jump, move_player).chain())
        .run()
}

fn player_position(player: Single<&Player>) -> Vec2 {
    player.position
}

fn save_player(world: &mut World, path: &Path) -> Result<(), String> {
    let mut players = world.query::<&Player>();
    let player = *players
        .single(world)
        .map_err(|problem| problem.to_string())?;
    let text = serde_json::to_string_pretty(&PlayerSave::from(player))
        .map_err(|problem| problem.to_string())?;
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)
            .map_err(|problem| format!("cannot create {}: {problem}", folder.display()))?;
    }
    std::fs::write(path, text)
        .map_err(|problem| format!("cannot write {}: {problem}", path.display()))
}

fn load_player(world: &mut World, path: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(path)
        .map_err(|problem| format!("cannot read {}: {problem}", path.display()))?;
    let save: PlayerSave = serde_json::from_str(&text)
        .map_err(|problem| format!("cannot parse {}: {problem}", path.display()))?;
    let mut players = world.query::<&mut Player>();
    let mut player = players
        .single_mut(world)
        .map_err(|problem| problem.to_string())?;
    *player = Player::from(save);
    // A jump pressed before the load must not fire on the loaded state.
    let mut buffer = world
        .get_resource_mut::<JumpBuffer>()
        .ok_or_else(|| "the JumpBuffer resource is missing".to_owned())?;
    buffer.0 = false;
    Ok(())
}

fn scenery_sprite(left: f32, right: f32, top: f32, bottom: f32, color: Color) -> impl Bundle {
    let size = Vec2::new(right - left, top - bottom) * PIXELS_PER_UNIT;
    let center = Vec2::new(left + right, top + bottom) * 0.5 * PIXELS_PER_UNIT;
    (
        Sprite::from_color(color, size),
        Transform::from_translation(center.extend(0.0)),
    )
}

fn spawn_scene(mut commands: Commands) {
    // The camera looks at the middle of the ground and the ledge.
    commands.spawn((
        Camera2d,
        Transform::from_xyz(11.0 * PIXELS_PER_UNIT, 4.0 * PIXELS_PER_UNIT, 0.0),
    ));
    commands.spawn(scenery_sprite(
        -10.0,
        LEDGE_LEFT,
        GROUND_HEIGHT,
        GROUND_HEIGHT - 2.0,
        Color::srgb(0.25, 0.5, 0.25),
    ));
    commands.spawn(scenery_sprite(
        LEDGE_LEFT,
        LEDGE_RIGHT,
        LEDGE_HEIGHT,
        GROUND_HEIGHT - 2.0,
        Color::srgb(0.45, 0.35, 0.2),
    ));
    commands.spawn((
        Player::standing_at(SPAWN_X),
        Sprite::from_color(
            Color::srgb(0.9, 0.3, 0.3),
            Vec2::splat(PLAYER_SIZE * PIXELS_PER_UNIT),
        ),
    ));
}

fn buffer_jump(keys: Res<ButtonInput<KeyCode>>, mut buffer: ResMut<JumpBuffer>) {
    if keys.just_pressed(KeyCode::Space) {
        buffer.0 = true;
    }
}

fn draw_player(player: Single<(&Player, &mut Transform)>) {
    let (player, mut transform) = player.into_inner();
    // The sprite is centered, but the player's position is at the feet.
    let center = player.position + Vec2::new(0.0, PLAYER_SIZE * 0.5);
    transform.translation = (center * PIXELS_PER_UNIT).extend(1.0);
}

fn apply_jump(mut buffer: ResMut<JumpBuffer>, mut player: Single<&mut Player>) {
    if !std::mem::take(&mut buffer.0) {
        return;
    }
    if player.grounded {
        player.velocity = JUMP_VELOCITY;
        player.grounded = false;
    }
}

fn surface_height(x: f32) -> f32 {
    if (LEDGE_LEFT..=LEDGE_RIGHT).contains(&x) {
        LEDGE_HEIGHT
    } else {
        GROUND_HEIGHT
    }
}

fn move_player(time: Res<Time>, mut player: Single<&mut Player>) {
    if player.grounded {
        return;
    }
    let step = time.delta_secs();
    let velocity = player.velocity;
    player.position += velocity * step + Vec2::new(0.0, -0.5 * GRAVITY * step * step);
    player.velocity.y -= GRAVITY * step;

    let surface = surface_height(player.position.x);
    if player.velocity.y <= 0.0 && player.position.y <= surface + CONTACT_SKIN {
        player.position.y = surface;
        player.velocity = Vec2::ZERO;
        player.grounded = true;
    }
}
