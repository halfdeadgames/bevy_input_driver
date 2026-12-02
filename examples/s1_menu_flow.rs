//! The smallest game for the menu flow regression test: main menu, hero name entry, playing.
//!
//! Run the script that drives it from the crate folder:
//!   cargo run --example s1_menu_flow -- --drive-script examples/s1_menu_flow.drive

use bevy::{
    input::keyboard::KeyboardInput,
    prelude::*,
    ui_widgets::{Activate, Button},
};
use bevy_input_driver::{DriverAppExt, InputDriverPlugin};

const TEXT_SIZE: f32 = 32.0;

/// Which screen the game is on.
#[derive(States, Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
enum GameState {
    #[default]
    MainMenu,
    NameEntry,
    Playing,
}

/// The name the player typed for the hero.
#[derive(Resource, Debug, Default)]
struct HeroName(String);

/// The node that shows the name while it is typed.
#[derive(Component)]
struct NameField;

fn main() -> AppExit {
    App::new()
        .add_plugins(DefaultPlugins)
        .add_plugins(InputDriverPlugin::default())
        .init_state::<GameState>()
        .init_resource::<HeroName>()
        .add_driver_state::<GameState>()
        .add_check("hero_name", hero_name)
        .add_systems(Startup, spawn_camera)
        .add_systems(OnEnter(GameState::MainMenu), spawn_main_menu)
        .add_systems(OnEnter(GameState::NameEntry), spawn_name_field)
        .add_systems(OnEnter(GameState::Playing), spawn_playing_text)
        .add_systems(
            Update,
            (type_hero_name, show_hero_name, confirm_hero_name)
                .chain()
                .run_if(in_state(GameState::NameEntry)),
        )
        .run()
}

fn hero_name(name: Res<HeroName>) -> String {
    name.0.clone()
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
        ..default()
    }
}

fn spawn_main_menu(mut commands: Commands) {
    commands
        .spawn((centered_column(), DespawnOnExit(GameState::MainMenu)))
        .with_children(|parent| {
            parent
                .spawn((
                    Button,
                    Node {
                        padding: UiRect::all(px(16)),
                        ..default()
                    },
                    BackgroundColor(Color::srgb(0.2, 0.2, 0.5)),
                    Name::new("New Game"),
                ))
                .observe(start_name_entry)
                .with_child((Text::new("New Game"), TextFont::from_font_size(TEXT_SIZE)));
        });
}

fn start_name_entry(_activate: On<Activate>, mut next_state: ResMut<NextState<GameState>>) {
    next_state.set(GameState::NameEntry);
}

fn spawn_name_field(mut commands: Commands, mut name: ResMut<HeroName>) {
    // Start empty each time the screen opens, so a second visit does not keep the old name.
    name.0.clear();
    commands.spawn((
        centered_column(),
        DespawnOnExit(GameState::NameEntry),
        children![(
            Text::new(""),
            TextFont::from_font_size(TEXT_SIZE),
            NameField,
            Name::new("Enter your hero's name"),
        )],
    ));
}

fn type_hero_name(mut keyboard: MessageReader<KeyboardInput>, mut name: ResMut<HeroName>) {
    for input in keyboard.read() {
        if !input.state.is_pressed() {
            continue;
        }
        if let Some(text) = &input.text {
            name.0
                .extend(text.chars().filter(|character| !character.is_control()));
        }
    }
}

fn show_hero_name(name: Res<HeroName>, mut field: Single<&mut Text, With<NameField>>) {
    field.0.clone_from(&name.0);
}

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
