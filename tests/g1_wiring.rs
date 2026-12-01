//! Proves the grid game wiring compiles and registers as a game would write it: plain save
//! functions, short registration names, and no annotations.

use std::{fs, io, path::Path};

use bevy::prelude::*;
use bevy_input_driver::{
    DriverAppExt, DriverChecks, DriverStateHandlers, DriverTargets, InputDriverPlugin,
    state_handlers::{StateOperation, StateOperationError, run_state_operation},
};

// Stand-ins for the functions a save-state crate exports.
fn save_to_path(world: &mut World, path: &Path) -> Result<(), io::Error> {
    let player_count = world.query::<&Player>().iter(world).count();
    fs::write(path, player_count.to_string())
}

fn load_from_path(_world: &mut World, path: &Path) -> Result<(), io::Error> {
    fs::read_to_string(path).map(|_text| ())
}

pub struct DrivePlugin;

impl Plugin for DrivePlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(InputDriverPlugin::default())
            .add_check("player_hp", player_hp)
            .add_target("cell", cell_to_window)
            .add_save_hooks(save_to_path, load_from_path);
    }
}

fn player_hp(player: Single<&Health, With<Player>>) -> u32 {
    player.current
}

fn cell_to_window(
    In(cell): In<Cell>,
    view: Res<GridView>,
    camera: Single<(&Camera, &GlobalTransform), With<Camera2d>>,
) -> Result<Vec2> {
    let (camera, camera_transform) = *camera;
    let world_position = view.cell_center(cell);
    Ok(camera.world_to_viewport(camera_transform, world_position.extend(0.0))?)
}

#[derive(Debug, Clone, Copy, serde::Deserialize)]
struct Cell {
    column: u32,
    row: u32,
}

#[derive(Resource)]
struct GridView {
    origin: Vec2,
    tile_size: f32,
}

impl GridView {
    fn cell_center(&self, cell: Cell) -> Vec2 {
        self.origin + Vec2::new(cell.column as f32, cell.row as f32 + 0.5) * self.tile_size
    }
}

#[derive(Component, Reflect)]
struct Health {
    current: u32,
    maximum: u32,
}

#[derive(Component)]
struct Player;

fn game_app() -> App {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, DrivePlugin));
    app
}

#[test]
fn the_grid_game_wiring_registers_and_runs_one_update() {
    let mut app = game_app();
    app.insert_resource(GridView {
        origin: Vec2::ZERO,
        tile_size: 16.0,
    });
    app.world_mut().spawn((
        Player,
        Health {
            current: 3,
            maximum: 5,
        },
    ));
    app.update();

    let world = app.world_mut();
    assert!(world.resource::<DriverChecks>().get("player_hp").is_some());
    assert!(world.resource::<DriverTargets>().get("cell").is_some());
    let handlers = world.resource::<DriverStateHandlers>();
    assert!(handlers.save.is_some());
    assert!(handlers.load.is_some());
    let health = world.query::<&Health>().single(world);
    assert!(health.is_ok_and(|health| health.current <= health.maximum));
}

#[test]
fn a_plain_function_hook_error_reaches_the_status_text() {
    let mut app = game_app();
    app.update();
    let missing = std::env::temp_dir().join("bevy_input_driver_g1_missing_directory/slot.txt");
    let outcome = run_state_operation(
        app.world_mut(),
        StateOperation::Load,
        &missing.to_string_lossy(),
    );
    assert!(matches!(
        outcome,
        Err(StateOperationError::HandlerFailed(message)) if !message.is_empty()
    ));
}
