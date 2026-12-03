//! A small menu game: main menu, hero name entry, a playing screen, and an options screen with a
//! volume slider. It is the game behind `tests/menu.rs`, which drives it with the typed client.
//!
//! The binary is called `my_roguelike`. Without the `drive` feature it is a plain game. Run the
//! test from the workspace root:
//!   cargo test -p menu_fixture --features drive --test menu

#[cfg(feature = "drive")]
mod drive;

use bevy::{
    input::keyboard::KeyboardInput,
    prelude::*,
    ui_widgets::{
        Activate, Button, Slider, SliderRange, SliderThumb, SliderValue, TrackClick, ValueChange,
        observe,
    },
};

const TEXT_SIZE: f32 = 32.0;
const STARTING_HIT_POINTS: i64 = 20;
const DEFAULT_VOLUME: f32 = 0.5;
const SLIDER_WIDTH: f32 = 300.0;
const THUMB_WIDTH: f32 = 20.0;
/// How far the thumb moves: the slider width minus the thumb width, as the `Slider` docs ask.
const THUMB_TRAVEL: f32 = SLIDER_WIDTH - THUMB_WIDTH;

/// Which screen the game is on.
#[derive(States, Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GameState {
    /// The main menu.
    #[default]
    Menu,
    /// The screen where the player types the hero's name.
    NameEntry,
    /// The game itself.
    Playing,
    /// The screen with the volume slider.
    Options,
}

/// The hero's health.
#[derive(Resource, Debug)]
pub struct PlayerHitPoints(pub i64);

/// The name the player typed for the hero.
#[derive(Resource, Debug, Default)]
pub struct HeroName(pub String);

/// Master volume from 0.0 to 1.0, changed by the slider.
#[derive(Resource, Debug)]
pub struct Volume(pub f32);

/// Whether the name field has been clicked, so typed text goes into it.
#[derive(Resource, Debug, Default)]
struct NameFieldFocused(bool);

/// The text node that shows the typed name.
#[derive(Component)]
struct NameText;

fn main() -> AppExit {
    let mut app = App::new();
    app.add_plugins(DefaultPlugins)
        .init_state::<GameState>()
        .insert_resource(PlayerHitPoints(STARTING_HIT_POINTS))
        .insert_resource(Volume(DEFAULT_VOLUME))
        .init_resource::<HeroName>()
        .init_resource::<NameFieldFocused>()
        .add_systems(Startup, spawn_camera)
        .add_systems(OnEnter(GameState::Menu), spawn_menu)
        .add_systems(OnEnter(GameState::NameEntry), spawn_name_entry)
        .add_systems(OnEnter(GameState::Playing), spawn_playing_text)
        .add_systems(OnEnter(GameState::Options), spawn_options)
        .add_systems(
            Update,
            (type_hero_name, show_hero_name, confirm_hero_name)
                .chain()
                .run_if(in_state(GameState::NameEntry)),
        )
        .add_systems(
            Update,
            position_thumb.run_if(in_state(GameState::Options)),
        );
    #[cfg(feature = "drive")]
    drive::add_driver(&mut app);
    app.run()
}

fn spawn_camera(mut commands: Commands) {
    commands.spawn(Camera2d);
}

fn centered_column() -> Node {
    Node {
        width: percent(100),
        height: percent(100),
        flex_direction: FlexDirection::Column,
        align_items: AlignItems::Center,
        justify_content: JustifyContent::Center,
        row_gap: px(24),
        ..default()
    }
}

/// A clickable box with a text label, found by its `Name`.
fn button_bundle(label: &'static str) -> impl Bundle {
    (
        Name::new(label),
        Button,
        Node {
            width: px(240),
            height: px(60),
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            ..default()
        },
        BackgroundColor(Color::srgb(0.2, 0.2, 0.5)),
        children![(Text::new(label), TextFont::from_font_size(TEXT_SIZE))],
    )
}

fn spawn_menu(mut commands: Commands) {
    commands.spawn((
        centered_column(),
        DespawnOnExit(GameState::Menu),
        children![
            (button_bundle("New Game"), observe(open_name_entry)),
            (button_bundle("Options"), observe(open_options)),
        ],
    ));
}

fn open_name_entry(_activate: On<Activate>, mut next_state: ResMut<NextState<GameState>>) {
    next_state.set(GameState::NameEntry);
}

fn open_options(_activate: On<Activate>, mut next_state: ResMut<NextState<GameState>>) {
    next_state.set(GameState::Options);
}

fn spawn_name_entry(
    mut commands: Commands,
    mut name: ResMut<HeroName>,
    mut focused: ResMut<NameFieldFocused>,
) {
    // Start empty each time the screen opens, so a second visit does not keep the old name.
    name.0.clear();
    focused.0 = false;
    commands.spawn((
        centered_column(),
        DespawnOnExit(GameState::NameEntry),
        children![
            (
                Text::new("Click the box, type a name, and press Enter"),
                TextFont::from_font_size(TEXT_SIZE),
            ),
            (
                Name::new("HeroNameField"),
                Button,
                observe(focus_name_field),
                Node {
                    width: px(400),
                    height: px(60),
                    align_items: AlignItems::Center,
                    padding: UiRect::horizontal(px(12)),
                    ..default()
                },
                BackgroundColor(Color::srgb(0.25, 0.25, 0.25)),
                children![(NameText, Text::new(""), TextFont::from_font_size(TEXT_SIZE))],
            ),
        ],
    ));
}

fn focus_name_field(_activate: On<Activate>, mut focused: ResMut<NameFieldFocused>) {
    focused.0 = true;
}

/// Appends typed text to the name while the field is focused. The driver's `TypeText` arrives as
/// ordinary keyboard messages with their `text` set.
fn type_hero_name(
    mut keyboard: MessageReader<KeyboardInput>,
    focused: Res<NameFieldFocused>,
    mut name: ResMut<HeroName>,
) {
    for input in keyboard.read() {
        if !focused.0 || !input.state.is_pressed() {
            continue;
        }
        if input.key_code == KeyCode::Backspace {
            name.0.pop();
        } else if let Some(text) = &input.text {
            name.0
                .extend(text.chars().filter(|character| !character.is_control()));
        }
    }
}

fn show_hero_name(name: Res<HeroName>, mut text: Single<&mut Text, With<NameText>>) {
    text.0.clone_from(&name.0);
}

/// Enter starts the game, but only with a name.
fn confirm_hero_name(
    keys: Res<ButtonInput<KeyCode>>,
    name: Res<HeroName>,
    mut next_state: ResMut<NextState<GameState>>,
) {
    if keys.just_pressed(KeyCode::Enter) && !name.0.is_empty() {
        next_state.set(GameState::Playing);
    }
}

fn spawn_playing_text(mut commands: Commands, name: Res<HeroName>) {
    commands.spawn((
        centered_column(),
        DespawnOnExit(GameState::Playing),
        children![(
            Text::new(format!("{} sets out.", name.0)),
            TextFont::from_font_size(TEXT_SIZE),
        )],
    ));
}

fn spawn_options(mut commands: Commands, volume: Res<Volume>) {
    commands.spawn((
        centered_column(),
        DespawnOnExit(GameState::Options),
        children![
            (Text::new("Volume"), TextFont::from_font_size(TEXT_SIZE)),
            volume_slider(volume.0),
        ],
    ));
}

/// The slider is `SLIDER_WIDTH` wide and its thumb is `THUMB_WIDTH` wide, so Bevy moves the thumb
/// over `THUMB_TRAVEL` pixels, and a drag of d pixels changes the value by d / `THUMB_TRAVEL`.
/// The thumb's center sits `THUMB_WIDTH / 2` right of the slider's left edge at value 0 and
/// moves `THUMB_TRAVEL` pixels by value 1. The `Track` node covers exactly that path: it starts
/// `THUMB_WIDTH / 2` in and is `THUMB_TRAVEL` wide. So x% across the `Track` is the thumb center
/// at value x/100, and dragging the thumb there sets the volume to x/100. The `Track` is spawned
/// before the thumb so the thumb stays on top and receives the press.
fn volume_slider(volume: f32) -> impl Bundle {
    (
        Name::new("VolumeSlider"),
        Slider {
            track_click: TrackClick::Snap,
            ..default()
        },
        SliderRange::new(0.0, 1.0),
        SliderValue(volume),
        observe(change_volume),
        Node {
            width: px(SLIDER_WIDTH),
            height: px(16),
            ..default()
        },
        BackgroundColor(Color::srgb(0.25, 0.25, 0.25)),
        children![
            (
                Name::new("Track"),
                Node {
                    position_type: PositionType::Absolute,
                    left: px(THUMB_WIDTH / 2.0),
                    width: px(THUMB_TRAVEL),
                    height: px(16),
                    ..default()
                },
                BackgroundColor(Color::srgb(0.4, 0.4, 0.4)),
            ),
            (
                Name::new("Handle"),
                SliderThumb,
                Node {
                    position_type: PositionType::Absolute,
                    left: px(volume * THUMB_TRAVEL),
                    top: px(-8),
                    width: px(THUMB_WIDTH),
                    height: px(32),
                    ..default()
                },
                BackgroundColor(Color::WHITE),
            ),
        ],
    )
}

/// The slider only proposes a value; the game decides to accept it.
fn change_volume(change: On<ValueChange<f32>>, mut volume: ResMut<Volume>, mut commands: Commands) {
    volume.0 = change.value;
    commands
        .entity(change.source)
        .insert(SliderValue(change.value));
}

/// Moves each thumb to match its slider value, using the reduced travel.
fn position_thumb(
    sliders: Query<(&SliderValue, &SliderRange, &Children), Changed<SliderValue>>,
    mut thumbs: Query<&mut Node, With<SliderThumb>>,
) {
    for (value, range, children) in &sliders {
        for child in children {
            if let Ok(mut node) = thumbs.get_mut(*child) {
                node.left = px(range.thumb_position(value.0) * THUMB_TRAVEL);
            }
        }
    }
}
