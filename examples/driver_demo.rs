//! Deterministic test scene for checking the input driver by eye and by screenshot.

use std::{fs, path::PathBuf};

use bevy::{
    input::{
        ButtonState,
        gestures::{DoubleTapGesture, PanGesture, PinchGesture, RotationGesture},
        keyboard::KeyboardInput,
        mouse::MouseWheel,
        touch::Touches,
    },
    prelude::*,
    remote::BrpResult,
    ui::UiGlobalTransform,
    window::{PrimaryWindow, WindowResolution},
};
use bevy_input_driver::{DriverAppExt, DriverDescribe, DriverSeed, InputDriverPlugin};
use serde::Deserialize;
use serde_json::Value;

const DARK_BLUE: Color = Color::srgb(0.05, 0.1, 0.45);
const BRIGHT_GREEN: Color = Color::srgb(0.1, 0.95, 0.2);
const ORANGE: Color = Color::srgb(1.0, 0.5, 0.0);
const TEXT_SIZE: f32 = 18.0;

/// Reflected so a script's `remote` command can set `.is_green` with `world.mutate_components`.
#[derive(Component, Reflect)]
#[reflect(Component)]
struct ToggleButton {
    is_green: bool,
}

/// A clickable cell in one of the panels; reflected so a script can read `.is_green` with the
/// `component` check.
#[derive(Component, Reflect)]
#[reflect(Component)]
struct SlotCell {
    is_green: bool,
}

#[derive(Component)]
struct DraggableSquare {
    top_left: Vec2,
}

#[derive(Component)]
struct TypedTextLine;

#[derive(Component)]
struct StatusTextLine;

#[derive(Resource)]
struct TypedText(String);

impl Default for TypedText {
    fn default() -> Self {
        Self("typed: ".to_owned())
    }
}

/// Reflected so a script's `remote` command can change it with `world.mutate_resources`.
#[derive(Resource, Reflect, Default)]
#[reflect(Resource, Default)]
struct DemoScore {
    points: u32,
}

/// Read by scripts through `add_driver_state`; the P key steps through the variants.
#[derive(States, Debug, Default, Clone, PartialEq, Eq, Hash)]
enum DemoState {
    #[default]
    Idle,
    Running,
    Paused,
}

#[derive(Resource, Default)]
struct InputTotals {
    scroll_y: f32,
    pinch: f32,
    rotation: f32,
    pan: Vec2,
    double_taps: u32,
}

fn main() -> AppExit {
    App::new()
        .add_plugins(DefaultPlugins.set(WindowPlugin {
            primary_window: Some(Window {
                title: "driver demo".to_owned(),
                resolution: WindowResolution::new(800, 600),
                resizable: false,
                ..default()
            }),
            ..default()
        }))
        // Idle unless launched with `--drive-script <path>` or `--drive-port <port>`.
        .add_plugins(InputDriverPlugin::default())
        .add_save_hooks(save_demo_state, load_demo_state)
        .init_state::<DemoState>()
        .add_driver_state::<DemoState>()
        .add_check(
            "button_is_green",
            button_is_green.described("Whether the toggle button is green"),
        )
        .add_check("square_top_left", square_top_left)
        .add_check(
            "demo_score",
            demo_score.described("Score from the DemoScore resource"),
        )
        .add_check("entity_name", entity_name)
        .add_target("entity_center", entity_center)
        .add_remote_method(
            "demo/typed_text",
            typed_text_method.described("Returns the text typed into the demo so far"),
        )
        .add_check(
            "demo_panic",
            demo_panic.described("Panics on purpose, to test crash reports"),
        )
        .insert_resource(ClearColor(Color::srgb(0.15, 0.15, 0.15)))
        .init_resource::<TypedText>()
        .init_resource::<InputTotals>()
        .init_resource::<DemoScore>()
        .register_type::<DemoScore>()
        .register_type::<ToggleButton>()
        .register_type::<SlotCell>()
        .add_systems(
            Startup,
            (
                spawn_camera,
                spawn_toggle_button,
                spawn_draggable_square,
                spawn_slot_panels,
                spawn_hidden_panel,
                spawn_collapsed_panel,
                spawn_typed_text_line,
                spawn_status_text_line,
            ),
        )
        .add_systems(
            Update,
            (
                collect_typed_text,
                step_demo_state,
                quit_on_escape,
                accumulate_scroll,
                accumulate_pinch,
                accumulate_rotation,
                accumulate_pan,
                count_double_taps,
                show_typed_text,
                show_status,
            ),
        )
        .run()
}

fn absolute_node(left: f32, top: f32, width: f32, height: f32) -> Node {
    Node {
        position_type: PositionType::Absolute,
        left: Val::Px(left),
        top: Val::Px(top),
        width: Val::Px(width),
        height: Val::Px(height),
        ..default()
    }
}

fn spawn_camera(mut commands: Commands) {
    commands.spawn(Camera2d);
}

fn spawn_toggle_button(mut commands: Commands) {
    commands
        .spawn((
            absolute_node(40.0, 40.0, 200.0, 80.0),
            BackgroundColor(DARK_BLUE),
            ToggleButton { is_green: false },
            Name::new("button"),
        ))
        .observe(toggle_button_color);
}

fn toggle_button_color(
    click: On<PointerClick>,
    mut buttons: Query<(&mut ToggleButton, &mut BackgroundColor)>,
) -> Result {
    let (mut button, mut background) = buttons.get_mut(click.event_target())?;
    button.is_green = !button.is_green;
    background.0 = if button.is_green {
        BRIGHT_GREEN
    } else {
        DARK_BLUE
    };
    Ok(())
}

fn spawn_draggable_square(mut commands: Commands) {
    let top_left = Vec2::new(400.0, 250.0);
    commands
        .spawn((
            absolute_node(top_left.x, top_left.y, 100.0, 100.0),
            BackgroundColor(ORANGE),
            DraggableSquare { top_left },
            Name::new("square"),
        ))
        .observe(move_square_with_drag);
}

fn move_square_with_drag(
    drag: On<PointerDrag>,
    mut squares: Query<(&mut DraggableSquare, &mut Node)>,
) -> Result {
    let (mut square, mut node) = squares.get_mut(drag.event_target())?;
    square.top_left += drag.delta;
    node.left = Val::Px(square.top_left.x);
    node.top = Val::Px(square.top_left.y);
    Ok(())
}

/// Two named panels that each hold a child named "Slot 0", so a script has to write
/// "Inventory/Slot 0" or "Shop/Slot 0" to pick one. Both sit in the top right, clear of the
/// button, the square, and the text lines.
fn spawn_slot_panels(mut commands: Commands) {
    for (panel_name, left) in [("Inventory", 300.0), ("Shop", 500.0)] {
        commands
            .spawn((
                absolute_node(left, 40.0, 160.0, 120.0),
                Name::new(panel_name),
            ))
            .with_children(|panel| {
                panel
                    .spawn((
                        Node {
                            width: Val::Px(100.0),
                            height: Val::Px(60.0),
                            margin: UiRect::all(Val::Px(20.0)),
                            ..default()
                        },
                        BackgroundColor(DARK_BLUE),
                        SlotCell { is_green: false },
                        Name::new("Slot 0"),
                    ))
                    .observe(toggle_slot_color);
            });
    }
}

/// A named panel that is never shown, so a script can check `visible(name="Secret Panel")`.
fn spawn_hidden_panel(mut commands: Commands) {
    commands.spawn((
        absolute_node(40.0, 300.0, 100.0, 50.0),
        Visibility::Hidden,
        Name::new("Secret Panel"),
    ));
}

/// A named panel with `Display::None` that holds a named child, so a script can check that both
/// count as not visible.
fn spawn_collapsed_panel(mut commands: Commands) {
    commands
        .spawn((
            Node {
                display: Display::None,
                ..absolute_node(40.0, 360.0, 100.0, 50.0)
            },
            Name::new("Collapsed Panel"),
        ))
        .with_children(|panel| {
            panel.spawn((Node::default(), Name::new("Collapsed Child")));
        });
}

fn toggle_slot_color(
    click: On<PointerClick>,
    mut slots: Query<(&mut SlotCell, &mut BackgroundColor)>,
) -> Result {
    let (mut slot, mut background) = slots.get_mut(click.event_target())?;
    slot.is_green = !slot.is_green;
    background.0 = if slot.is_green {
        BRIGHT_GREEN
    } else {
        DARK_BLUE
    };
    Ok(())
}

fn spawn_text_line(commands: &mut Commands, top: f32, marker: impl Component) {
    commands.spawn((
        Text::new(""),
        TextFont::from_font_size(TEXT_SIZE),
        Node {
            position_type: PositionType::Absolute,
            left: Val::Px(40.0),
            top: Val::Px(top),
            ..default()
        },
        marker,
    ));
}

fn spawn_typed_text_line(mut commands: Commands) {
    spawn_text_line(&mut commands, 500.0, TypedTextLine);
}

fn spawn_status_text_line(mut commands: Commands) {
    spawn_text_line(&mut commands, 540.0, StatusTextLine);
}

fn collect_typed_text(mut keyboard: MessageReader<KeyboardInput>, mut typed: ResMut<TypedText>) {
    for input in keyboard.read() {
        if input.state == ButtonState::Pressed
            && let Some(text) = &input.text
        {
            typed.0.push_str(text.as_str());
        }
    }
}

fn step_demo_state(
    keys: Res<ButtonInput<KeyCode>>,
    state: Res<State<DemoState>>,
    mut next_state: ResMut<NextState<DemoState>>,
) {
    if keys.just_pressed(KeyCode::KeyP) {
        next_state.set(match state.get() {
            DemoState::Idle | DemoState::Paused => DemoState::Running,
            DemoState::Running => DemoState::Paused,
        });
    }
}

/// Escape quits like in a normal game; `scripts/demo_game_exits_fail.drive` uses it.
fn quit_on_escape(keys: Res<ButtonInput<KeyCode>>, mut exits: MessageWriter<AppExit>) {
    if keys.just_pressed(KeyCode::Escape) {
        exits.write(AppExit::Success);
    }
}

fn accumulate_scroll(mut wheel: MessageReader<MouseWheel>, mut totals: ResMut<InputTotals>) {
    totals.scroll_y += wheel.read().map(|event| event.y).sum::<f32>();
}

fn accumulate_pinch(mut pinch: MessageReader<PinchGesture>, mut totals: ResMut<InputTotals>) {
    totals.pinch += pinch.read().map(|event| event.0).sum::<f32>();
}

fn accumulate_rotation(
    mut rotation: MessageReader<RotationGesture>,
    mut totals: ResMut<InputTotals>,
) {
    totals.rotation += rotation.read().map(|event| event.0).sum::<f32>();
}

fn accumulate_pan(mut pan: MessageReader<PanGesture>, mut totals: ResMut<InputTotals>) {
    totals.pan += pan.read().map(|event| event.0).sum::<Vec2>();
}

fn count_double_taps(mut taps: MessageReader<DoubleTapGesture>, mut totals: ResMut<InputTotals>) {
    totals.double_taps += u32::try_from(taps.read().count()).unwrap_or(u32::MAX);
}

fn show_typed_text(typed: Res<TypedText>, mut line: Single<&mut Text, With<TypedTextLine>>) {
    line.0.clone_from(&typed.0);
}

fn show_status(
    keys: Res<ButtonInput<KeyCode>>,
    totals: Res<InputTotals>,
    touches: Res<Touches>,
    window: Single<&Window, With<PrimaryWindow>>,
    seed: Res<DriverSeed>,
    virtual_time: Res<Time<Virtual>>,
    mut line: Single<&mut Text, With<StatusTextLine>>,
) {
    let held = keys
        .get_pressed()
        .map(|key| format!("{key:?}"))
        .collect::<Vec<_>>()
        .join(",");
    line.0 = format!(
        "held: [{held}] scroll_y: {} pinch: {} rotation: {} pan: {} double_taps: {} touches: {} cursor: {:?} seed: {:?} paused: {} virtual_elapsed: {:.2}",
        totals.scroll_y,
        totals.pinch,
        totals.rotation,
        totals.pan,
        totals.double_taps,
        touches.iter().count(),
        window.cursor_position(),
        seed.0,
        virtual_time.is_paused(),
        virtual_time.elapsed_secs(),
    );
}

fn button_is_green(button: Single<&ToggleButton>) -> bool {
    button.is_green
}

fn square_top_left(square: Single<&DraggableSquare>) -> [f32; 2] {
    [square.top_left.x, square.top_left.y]
}

fn demo_score(score: Res<DemoScore>) -> u32 {
    score.points
}

fn logical_center(transform: &UiGlobalTransform, computed: &ComputedNode) -> Vec2 {
    transform.translation * computed.inverse_scale_factor()
}

/// The `{"entity": <id>}` arguments of the entity check and target.
#[derive(Deserialize)]
struct EntityArguments {
    entity: u64,
}

fn entity_from_arguments(arguments: &EntityArguments) -> Result<Entity> {
    let bits = arguments.entity;
    Ok(Entity::try_from_bits(bits).ok_or_else(|| format!("{bits} is not a valid entity ID"))?)
}

/// Check `entity_name` with `{"entity": <id>}`: the entity's `Name` as a string.
fn entity_name(In(arguments): In<EntityArguments>, names: Query<&Name>) -> Result<String> {
    let entity = entity_from_arguments(&arguments)?;
    let name = names
        .get(entity)
        .map_err(|_| format!("entity {entity} has no Name"))?;
    Ok(name.as_str().to_owned())
}

/// Target `{"target":"entity_center","entity":<id>}`: the logical center of that UI node.
fn entity_center(
    In(arguments): In<EntityArguments>,
    nodes: Query<(&UiGlobalTransform, &ComputedNode)>,
) -> Result<Vec2> {
    let entity = entity_from_arguments(&arguments)?;
    let (transform, computed) = nodes
        .get(entity)
        .map_err(|_| format!("entity {entity} is not a UI node"))?;
    Ok(logical_center(transform, computed))
}

fn typed_text_method(In(_parameters): In<Option<Value>>, typed: Res<TypedText>) -> BrpResult {
    Ok(Value::String(typed.0.clone()))
}

/// Exists to test crash reports: reading it panics, so the game ends with exit code 101 while a
/// script command is running.
fn demo_panic() -> bool {
    panic!("demo_panic was read on purpose");
}

fn save_demo_state(
    In(path): In<PathBuf>,
    square: Single<&DraggableSquare>,
    button: Single<&ToggleButton>,
) -> Result<(), String> {
    let text = format!(
        "{} {} {}\n",
        square.top_left.x, square.top_left.y, button.is_green
    );
    fs::write(&path, text).map_err(|problem| format!("cannot write {}: {problem}", path.display()))
}

fn parse_demo_state(text: &str) -> Result<(Vec2, bool), String> {
    let fields: Vec<&str> = text.split_whitespace().collect();
    let [x, y, is_green] = fields.as_slice() else {
        return Err(format!("expected 3 fields, found {}", fields.len()));
    };
    let parse_coordinate = |field: &str| {
        field
            .parse::<f32>()
            .map_err(|problem| format!("bad coordinate {field:?}: {problem}"))
    };
    let is_green = is_green
        .parse::<bool>()
        .map_err(|problem| format!("bad toggle {is_green:?}: {problem}"))?;
    Ok((
        Vec2::new(parse_coordinate(x)?, parse_coordinate(y)?),
        is_green,
    ))
}

fn load_demo_state(
    In(path): In<PathBuf>,
    mut square: Single<(&mut DraggableSquare, &mut Node)>,
    mut button: Single<(&mut ToggleButton, &mut BackgroundColor)>,
) -> Result<(), String> {
    let text = fs::read_to_string(&path)
        .map_err(|problem| format!("cannot read {}: {problem}", path.display()))?;
    let (top_left, is_green) = parse_demo_state(&text)?;
    let (square_state, square_node) = &mut *square;
    square_state.top_left = top_left;
    square_node.left = Val::Px(top_left.x);
    square_node.top = Val::Px(top_left.y);
    let (button_state, button_background) = &mut *button;
    button_state.is_green = is_green;
    button_background.0 = if is_green { BRIGHT_GREEN } else { DARK_BLUE };
    Ok(())
}
