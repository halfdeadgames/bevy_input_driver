//! A small UI-heavy game for the menu regression test: a Start button and a volume slider, then a
//! playing screen. Scripts find every node by its `Name`, so the game registers no targets: its only driver code
//! is the plugin and one state check.
//!
//! Run the script that drives it from the crate folder:
//!   cargo run --example ui_menu -- --drive-script examples/ui_menu.drive

use bevy::{
    prelude::*,
    ui_widgets::{
        Activate, Button, Slider, SliderRange, SliderThumb, SliderValue, TrackClick, ValueChange,
        observe,
    },
    window::WindowResolution,
};
use bevy_input_driver::{DriverAppExt, InputDriverPlugin};

const TEXT_SIZE: f32 = 32.0;
const DEFAULT_VOLUME: f32 = 0.5;
const TRACK_WIDTH: f32 = 300.0;
const THUMB_WIDTH: f32 = 20.0;
/// How far the thumb can move: the track width minus the thumb width, as the `Slider` docs ask.
const THUMB_TRAVEL: f32 = TRACK_WIDTH - THUMB_WIDTH;

/// Which screen the game is on.
#[derive(States, Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
enum GameState {
    #[default]
    Menu,
    Playing,
}

/// Master volume from 0.0 to 1.0, changed by the slider.
#[derive(Resource, Reflect, Debug, Clone, Copy)]
#[reflect(Resource)]
struct Volume(f32);

impl Default for Volume {
    fn default() -> Self {
        Self(DEFAULT_VOLUME)
    }
}

fn main() -> AppExit {
    App::new()
        .add_plugins(DefaultPlugins.set(WindowPlugin {
            primary_window: Some(Window {
                title: "UI menu".into(),
                resolution: WindowResolution::new(800, 600),
                resizable: false,
                ..default()
            }),
            ..default()
        }))
        .add_plugins(InputDriverPlugin::default())
        .init_state::<GameState>()
        .init_resource::<Volume>()
        .register_type::<Volume>()
        .add_driver_state::<GameState>()
        .add_systems(Startup, spawn_camera)
        .add_systems(OnEnter(GameState::Menu), spawn_menu)
        .add_systems(OnEnter(GameState::Playing), spawn_playing_text)
        .add_systems(Update, position_thumb)
        .run()
}

fn spawn_camera(mut commands: Commands) {
    commands.spawn(Camera2d);
}

fn spawn_menu(mut commands: Commands) {
    commands.spawn((
        Name::new("Menu Root"),
        DespawnOnExit(GameState::Menu),
        Node {
            width: percent(100),
            height: percent(100),
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            row_gap: px(24),
            ..default()
        },
        children![
            (
                Name::new("Start"),
                Button,
                observe(start_game),
                Node {
                    width: px(200),
                    height: px(60),
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::Center,
                    ..default()
                },
                BackgroundColor(Color::srgb(0.2, 0.5, 0.2)),
                children![(Text::new("Start"), TextFont::from_font_size(TEXT_SIZE))],
            ),
            (
                Name::new("Volume Slider"),
                Slider {
                    track_click: TrackClick::Snap,
                    ..default()
                },
                SliderRange::new(0.0, 1.0),
                SliderValue(DEFAULT_VOLUME),
                observe(change_volume),
                Node {
                    width: px(TRACK_WIDTH),
                    height: px(16),
                    ..default()
                },
                BackgroundColor(Color::srgb(0.25, 0.25, 0.25)),
                children![(
                    Name::new("Volume Handle"),
                    SliderThumb,
                    Node {
                        position_type: PositionType::Absolute,
                        width: px(THUMB_WIDTH),
                        height: px(32),
                        top: px(-8),
                        ..default()
                    },
                    BackgroundColor(Color::WHITE),
                )],
            ),
        ],
    ));
}

fn start_game(_activate: On<Activate>, mut next_state: ResMut<NextState<GameState>>) {
    next_state.set(GameState::Playing);
}

/// The slider only proposes a value; the game decides to accept it.
fn change_volume(change: On<ValueChange<f32>>, mut volume: ResMut<Volume>, mut commands: Commands) {
    volume.0 = change.value;
    commands
        .entity(change.source)
        .insert(SliderValue(change.value));
}

/// Moves each thumb to match its slider value, using the reduced travel from the `Slider` docs.
fn position_thumb(
    sliders: Query<(&SliderValue, &SliderRange, &Children), Changed<SliderValue>>,
    mut thumbs: Query<&mut Node, With<SliderThumb>>,
) {
    for (value, range, children) in &sliders {
        // Other children of a slider, such as a fill or a label, are not thumbs and stay put.
        for child in children {
            if let Ok(mut node) = thumbs.get_mut(*child) {
                node.left = px(range.thumb_position(value.0) * THUMB_TRAVEL);
            }
        }
    }
}

fn spawn_playing_text(mut commands: Commands) {
    commands.spawn((
        Name::new("Playing Root"),
        DespawnOnExit(GameState::Playing),
        Node {
            width: percent(100),
            height: percent(100),
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            ..default()
        },
        children![(Text::new("Playing"), TextFont::from_font_size(TEXT_SIZE))],
    ));
}
