//! Keeping the user's real mouse and keyboard out of the game while the driver is in control,
//! and keeping script runs off the user's screen.

use std::path::Path;

use bevy::{
    app::MainScheduleOrder,
    ecs::{
        message::Messages,
        schedule::{ScheduleLabel, SystemCondition},
        system::NonSendMarker,
    },
    input::{
        gamepad::{
            Gamepad, GamepadConnectionEvent, GamepadInput, RawGamepadAxisChangedEvent,
            RawGamepadButtonChangedEvent, RawGamepadEvent, gamepad_connection_system,
            gamepad_event_processing_system,
        },
        gestures::{DoubleTapGesture, PanGesture, PinchGesture, RotationGesture},
        keyboard::KeyboardInput,
        mouse::{MouseButtonInput, MouseMotion, MouseWheel},
        touch::TouchInput,
    },
    log::{info, warn},
    math::IVec2,
    prelude::*,
    window::{
        CursorMoved, CursorOptions, FileDragAndDrop, Ime, PrimaryWindow, WindowEvent,
        WindowPosition,
    },
};

use crate::{
    executor::winit_reports_focus, script_file::script_path_from_arguments, status::DriverStatus,
};

const ON_SCREEN_ARGUMENT: &str = "--drive-on-screen";
const OLD_ON_SCREEN_ARGUMENT: &str = "--on-screen";
const OFF_SCREEN_ARGUMENT: &str = "--drive-off-screen";

// Inside the 16-bit coordinate range Windows accepts for window positions, far from any monitor
// layout, and not Windows' own parking spot for minimized windows, which is (-32000, -32000).
const OFF_SCREEN_POSITION: IVec2 = IVec2::new(-30_000, -30_000);

/// Whether real keyboard and pointer input is blocked.
///
/// Blocking starts when a launch script loads or when the first live command arrives, and lasts
/// until the game exits or a `real_input` command turns it off.
#[derive(Resource, Debug, Default)]
pub struct RealInputBlocking {
    blocked: bool,
    automatic_start_used: bool,
}

impl RealInputBlocking {
    /// True while real input is blocked.
    #[must_use]
    pub fn is_blocked(&self) -> bool {
        self.blocked
    }

    /// Turns blocking on or off, logging when the state changes. An explicit choice also means
    /// the automatic start no longer applies.
    pub fn set_blocked(&mut self, blocked: bool) {
        self.automatic_start_used = true;
        if self.blocked != blocked {
            self.blocked = blocked;
            let state = if blocked { "on" } else { "off" };
            info!("input driver: blocking real input is {state}");
        }
    }

    /// Turns blocking on the first time it is called, and does nothing afterward, so a later
    /// `real_input` command that turned it off stays in force.
    pub fn block_for_first_command(&mut self) {
        if !self.automatic_start_used {
            self.set_blocked(true);
        }
    }
}

// Runs right after `Last`, only while real input is blocked, and moves each typed message store
// aside so that winit's between-frame writes land in an empty one.
#[derive(ScheduleLabel, Debug, Clone, PartialEq, Eq, Hash)]
struct StashInjectedMessages;

// Runs before `First`, so no `First` system (the game's or a plugin's) can read the temporary
// stores. It first records the focus decision, then puts every stash back.
#[derive(ScheduleLabel, Debug, Clone, PartialEq, Eq, Hash)]
struct RestoreStashedMessagesSchedule;

#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
struct RestoreStashedMessagesSystems;

#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
struct RecordFocusDecisionSystems;

// The store of one message type, set aside by `stash_messages` until `restore_messages`.
#[derive(Resource)]
struct MessageStash<T: Message>(Option<Messages<T>>);

impl<T: Message> Default for MessageStash<T> {
    fn default() -> Self {
        Self(None)
    }
}

// Whether real messages of the focus-dependent types are dropped this frame (true) or kept
// because the operating system window is unfocused (false).
#[derive(Resource, Debug, Default)]
struct DropRealFocusDependentMessages(bool);

/// Marks a gamepad entity the driver owns, so blocking real input leaves its `Gamepad` alone.
#[derive(Component, Debug, Default, Clone, Copy)]
pub struct DriverGamepad;

// Holds the removed `Gamepad` itself, because its vendor and product ids cannot be set outside
// bevy_input. Restoring the same value also keeps the device's settings and state.
#[derive(Component)]
struct HiddenRealGamepad(Gamepad);

fn real_input_is_blocked(blocking: Res<RealInputBlocking>) -> bool {
    blocking.is_blocked()
}

/// Whether clearing is needed, given winit's answer for the primary window. With no answer
/// (tests, headless apps) clearing stays on.
fn should_clear_for_focus(operating_system_focus: Option<bool>) -> bool {
    operating_system_focus.unwrap_or(true)
}

// Asks winit instead of `Window::focused` so injected focus messages cannot switch clearing.
// `NonSendMarker` keeps this on the main thread, the only thread whose `WINIT_WINDOWS` is filled.
fn primary_window_has_operating_system_focus(
    primary_window: Query<Entity, With<PrimaryWindow>>,
    _main_thread: NonSendMarker,
) -> bool {
    let focus = primary_window.single().ok().and_then(winit_reports_focus);
    should_clear_for_focus(focus)
}

fn record_focus_decision(
    In(drop_real): In<bool>,
    mut decision: ResMut<DropRealFocusDependentMessages>,
) {
    decision.0 = drop_real;
}

// `Messages` cannot drop single messages, so real input is separated from injected input by
// where it is written. Real messages (winit) are written between frames, injected ones in
// `First`, after the buffer swap. While input is blocked, `stash_messages` runs right after `Last` and moves each
// typed message store aside, so winit writes the real messages into an empty store. Before the
// next frame's `First` (and so before the buffer swap), the `RestoreStashedMessagesSchedule`
// calls `restore_messages`, which puts the stored messages back and drops what winit wrote. Injected messages therefore keep Bevy's normal two-frame life, and a
// reader that did not run in the injection frame, such as a `FixedUpdate` system, still sees
// them. The restored store keeps its message count, so reader cursors stay valid.
//
// Restoring is not gated on blocking, so turning blocking off never strands a stash.
//
// Real keyboard input only arrives while the operating system window has focus, so while the
// window is unfocused the focus-dependent types keep what winit wrote; the driver cannot tell
// that apart from real input being absent. Ime and file drag messages do not depend on keyboard
// focus, so their real messages are always dropped. `WindowEvent` also carries non-input events
// (resize, close request, focus, and so on), so `restore_window_events` filters it with
// `should_drop_real_window_event` instead of dropping the whole store.
//
// A game system that writes these message types after `Last` while blocked loses its messages.
fn stash_messages<T: Message>(
    mut messages: ResMut<Messages<T>>,
    mut stash: ResMut<MessageStash<T>>,
) {
    if stash.0.is_none() {
        stash.0 = Some(std::mem::take(&mut *messages));
    }
}

// Does nothing when nothing was stashed, which is normal whenever input was not blocked.
fn restore_messages<T: Message>(
    drop_real: bool,
    messages: &mut Messages<T>,
    stash: &mut MessageStash<T>,
) {
    restore_messages_keeping(|_| !drop_real, messages, stash);
}

// Writes the kept real messages after the restored ones, since they were written later.
fn restore_messages_keeping<T: Message>(
    keep_real: impl Fn(&T) -> bool,
    messages: &mut Messages<T>,
    stash: &mut MessageStash<T>,
) {
    let Some(stashed) = stash.0.take() else {
        return;
    };
    let mut real = std::mem::replace(messages, stashed);
    // The real messages were never read, so writing them again duplicates nothing.
    messages.write_batch(real.drain().filter(|message| keep_real(message)));
}

// Real input variants are dropped; every other variant is kept, so variants added by new Bevy
// versions are kept too.
fn should_drop_real_window_event(event: &WindowEvent, drop_focus_dependent: bool) -> bool {
    match event {
        WindowEvent::Ime(_) | WindowEvent::FileDragAndDrop(_) => true,
        WindowEvent::KeyboardInput(_)
        | WindowEvent::MouseButtonInput(_)
        | WindowEvent::MouseWheel(_)
        | WindowEvent::CursorMoved(_)
        | WindowEvent::MouseMotion(_)
        | WindowEvent::TouchInput(_)
        | WindowEvent::PinchGesture(_)
        | WindowEvent::RotationGesture(_)
        | WindowEvent::PanGesture(_)
        | WindowEvent::DoubleTapGesture(_) => drop_focus_dependent,
        _ => false,
    }
}

fn restore_window_events(
    decision: Res<DropRealFocusDependentMessages>,
    mut messages: ResMut<Messages<WindowEvent>>,
    mut stash: ResMut<MessageStash<WindowEvent>>,
) {
    restore_messages_keeping(
        |event| !should_drop_real_window_event(event, decision.0),
        &mut messages,
        &mut stash,
    );
}

fn restore_focus_dependent_messages<T: Message>(
    decision: Res<DropRealFocusDependentMessages>,
    mut messages: ResMut<Messages<T>>,
    mut stash: ResMut<MessageStash<T>>,
) {
    restore_messages(decision.0, &mut messages, &mut stash);
}

fn restore_focus_independent_messages<T: Message>(
    mut messages: ResMut<Messages<T>>,
    mut stash: ResMut<MessageStash<T>>,
) {
    restore_messages(true, &mut messages, &mut stash);
}

fn stash_while_blocked<T: Message>(app: &mut App) {
    app.init_resource::<MessageStash<T>>().add_systems(
        StashInjectedMessages,
        stash_messages::<T>.run_if(real_input_is_blocked),
    );
}

fn stash_focus_dependent<T: Message>(app: &mut App) {
    stash_while_blocked::<T>(app);
    app.add_systems(
        RestoreStashedMessagesSchedule,
        restore_focus_dependent_messages::<T>
            .in_set(RestoreStashedMessagesSystems)
            .after(RecordFocusDecisionSystems),
    );
}

fn stash_focus_independent<T: Message>(app: &mut App) {
    stash_while_blocked::<T>(app);
    app.add_systems(
        RestoreStashedMessagesSchedule,
        restore_focus_independent_messages::<T>.in_set(RestoreStashedMessagesSystems),
    );
}

// The game's own `CursorOptions::hit_test`, kept on the window while the driver holds it false.
#[derive(Component, Debug, Clone, Copy)]
struct GameHitTest(bool);

// `CursorOptions::hit_test` is false so the operating system sends real pointer events to the
// window below. Writing only on a difference keeps `Changed<CursorOptions>` quiet otherwise.
fn apply_cursor_hit_test(
    blocking: Res<RealInputBlocking>,
    mut commands: Commands,
    mut windows: Query<(Entity, &mut CursorOptions, Option<&GameHitTest>), With<PrimaryWindow>>,
) {
    for (window, mut options, remembered) in &mut windows {
        if blocking.is_blocked() {
            if remembered.is_none() {
                commands
                    .entity(window)
                    .insert(GameHitTest(options.hit_test));
            }
            if options.hit_test {
                options.hit_test = false;
            }
        } else if let Some(game_value) = remembered {
            if options.hit_test != game_value.0 {
                options.hit_test = game_value.0;
            }
            commands.entity(window).remove::<GameHitTest>();
        }
    }
}

type NewPrimaryWindowCursor = (
    With<PrimaryWindow>,
    With<CursorOptions>,
    Or<(Added<PrimaryWindow>, Added<CursorOptions>)>,
);

fn primary_window_appeared(windows: Query<(), NewPrimaryWindowCursor>) -> bool {
    !windows.is_empty()
}

// bevy_gilrs writes real gamepad events in `PreUpdate` whatever the window focus, and bevy_input
// ignores events for entities without `Gamepad`. Hiding runs between connection handling and
// event processing, so a pad that connects while blocked is hidden the same frame. Exclusive
// access applies the change immediately, so no sync point is needed.
type RealGamepadFilter = (With<Gamepad>, Without<DriverGamepad>);

fn hide_real_gamepads_while_blocked(
    world: &mut World,
    mut real_gamepads: Local<QueryState<Entity, RealGamepadFilter>>,
) {
    let entities: Vec<Entity> = real_gamepads.iter(world).collect();
    for entity in &entities {
        let mut entity_mut = world.entity_mut(*entity);
        if let Some(gamepad) = entity_mut.take::<Gamepad>() {
            entity_mut.insert(HiddenRealGamepad(gamepad));
        }
    }
    if !entities.is_empty() {
        info!("input driver: hid {} real gamepad(s)", entities.len());
    }
}

// The device may have been moved while hidden, and the stored `Gamepad` still holds the values
// from before, so every nonzero input is zeroed. The device reports fresh values on its next
// change.
fn zero_events_for_held_inputs(entity: Entity, gamepad: &Gamepad) -> Vec<RawGamepadEvent> {
    gamepad
        .get_analog_axes()
        .filter(|input| {
            gamepad
                .get_unclamped(**input)
                .is_some_and(|value| value != 0.0)
        })
        .map(|input| match input {
            GamepadInput::Button(button) => {
                RawGamepadEvent::Button(RawGamepadButtonChangedEvent::new(entity, *button, 0.0))
            }
            GamepadInput::Axis(axis) => {
                RawGamepadEvent::Axis(RawGamepadAxisChangedEvent::new(entity, *axis, 0.0))
            }
        })
        .collect()
}

fn restore_gamepad(world: &mut World, entity: Entity) -> Vec<RawGamepadEvent> {
    let mut entity_mut = world.entity_mut(entity);
    let Some(HiddenRealGamepad(gamepad)) = entity_mut.take::<HiddenRealGamepad>() else {
        return Vec::new();
    };
    let events = zero_events_for_held_inputs(entity, &gamepad);
    entity_mut.insert(gamepad);
    events
}

fn restore_real_gamepads_when_unblocked(
    world: &mut World,
    mut hidden_gamepads: Local<QueryState<Entity, With<HiddenRealGamepad>>>,
) {
    let entities: Vec<Entity> = hidden_gamepads.iter(world).collect();
    for entity in &entities {
        let events = restore_gamepad(world, *entity);
        let mut messages = world.resource_mut::<Messages<RawGamepadEvent>>();
        for event in events {
            messages.write(event);
        }
    }
    if !entities.is_empty() {
        info!("input driver: restored {} real gamepad(s)", entities.len());
    }
}

// A device that disconnected while hidden must not come back.
fn forget_disconnected_hidden_gamepads(
    mut connection_events: MessageReader<GamepadConnectionEvent>,
    mut commands: Commands,
) {
    for event in connection_events.read() {
        if event.disconnected() {
            commands
                .entity(event.gamepad)
                .try_remove::<HiddenRealGamepad>();
        }
    }
}

fn copy_blocking_into_status(blocking: Res<RealInputBlocking>, mut status: ResMut<DriverStatus>) {
    status.real_input_blocked = blocking.is_blocked();
}

/// Decides whether the primary window should start off every monitor.
///
/// True when the plugin allows it, a script path is given or the arguments contain
/// `--drive-off-screen`, and the arguments do not contain `--drive-on-screen` (or its older
/// spelling `--on-screen`). On screen wins when both flags are given.
#[must_use]
pub fn should_place_off_screen(
    enabled: bool,
    has_script: bool,
    arguments: impl IntoIterator<Item = String>,
) -> bool {
    let (off_screen, on_screen) = screen_flags(arguments);
    enabled && (has_script || off_screen) && !on_screen
}

// Returns (`--drive-off-screen` given, `--drive-on-screen` given).
fn screen_flags(arguments: impl IntoIterator<Item = String>) -> (bool, bool) {
    arguments
        .into_iter()
        .fold((false, false), |(off_screen, on_screen), argument| {
            (
                off_screen || argument == OFF_SCREEN_ARGUMENT,
                on_screen || argument == ON_SCREEN_ARGUMENT || argument == OLD_ON_SCREEN_ARGUMENT,
            )
        })
}

/// Moves the primary window far off every monitor and marks it unfocused. Returns false when
/// there is no primary window, as in a headless app.
///
/// Call it before the operating system window exists so the window never flashes on screen.
/// The window is not minimized, because a minimized window has a 0 by 0 surface.
pub fn place_primary_window_off_screen(world: &mut World) -> bool {
    let mut primary_windows = world.query_filtered::<&mut Window, With<PrimaryWindow>>();
    let Ok(mut window) = primary_windows.single_mut(world) else {
        return false;
    };
    window.position = WindowPosition::At(OFF_SCREEN_POSITION);
    window.focused = false;
    true
}

/// Applies the off-screen start for script runs, as decided by [`should_place_off_screen`].
pub fn place_window_off_screen_for_scripts(
    world: &mut World,
    enabled: bool,
    plugin_script_path: Option<&Path>,
) {
    // A malformed `--drive-script` is recorded as an error at startup, so here it counts as none.
    let argument_script = script_path_from_arguments(std::env::args().skip(1))
        .ok()
        .flatten();
    let has_script = argument_script.is_some() || plugin_script_path.is_some();
    if enabled && screen_flags(std::env::args().skip(1)) == (true, true) {
        warn!(
            "input driver: both {OFF_SCREEN_ARGUMENT} and {ON_SCREEN_ARGUMENT} were given; \
             the window stays on screen"
        );
    }
    if should_place_off_screen(enabled, has_script, std::env::args().skip(1))
        && place_primary_window_off_screen(world)
    {
        info!(
            "input driver: primary window placed off-screen at {OFF_SCREEN_POSITION} and \
             unfocused; pass {ON_SCREEN_ARGUMENT} to keep it on screen"
        );
    }
}

// A bare `App::empty()` has no `MainScheduleOrder` and runs no main schedule, so there is nothing
// to stash then. Building the plugin twice must not list the schedule twice.
fn add_message_stashing(app: &mut App) {
    if let Some(mut order) = app.world_mut().get_resource_mut::<MainScheduleOrder>() {
        if !order.labels.contains(&StashInjectedMessages.intern()) {
            order.insert_after(Last, StashInjectedMessages);
        }
        if !order
            .labels
            .contains(&RestoreStashedMessagesSchedule.intern())
        {
            order.insert_before(First, RestoreStashedMessagesSchedule);
        }
    }
    stash_focus_dependent::<KeyboardInput>(app);
    stash_focus_dependent::<MouseButtonInput>(app);
    stash_focus_dependent::<MouseWheel>(app);
    stash_focus_dependent::<CursorMoved>(app);
    stash_focus_dependent::<MouseMotion>(app);
    stash_focus_dependent::<TouchInput>(app);
    stash_focus_dependent::<PinchGesture>(app);
    stash_focus_dependent::<RotationGesture>(app);
    stash_focus_dependent::<PanGesture>(app);
    stash_focus_dependent::<DoubleTapGesture>(app);
    stash_focus_independent::<Ime>(app);
    stash_focus_independent::<FileDragAndDrop>(app);
    stash_while_blocked::<WindowEvent>(app);
    app.add_systems(
        RestoreStashedMessagesSchedule,
        restore_window_events
            .in_set(RestoreStashedMessagesSystems)
            .after(RecordFocusDecisionSystems),
    );
}

/// Registers the blocking state, the message stashing, and the pointer pass-through.
pub struct DriverRealInputPlugin;

impl Plugin for DriverRealInputPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<RealInputBlocking>()
            .init_resource::<DriverStatus>()
            .add_message::<KeyboardInput>()
            .add_message::<MouseButtonInput>()
            .add_message::<MouseWheel>()
            .add_message::<CursorMoved>()
            .add_message::<MouseMotion>()
            .add_message::<TouchInput>()
            .add_message::<PinchGesture>()
            .add_message::<RotationGesture>()
            .add_message::<PanGesture>()
            .add_message::<DoubleTapGesture>()
            .add_message::<Ime>()
            .add_message::<FileDragAndDrop>()
            .add_message::<WindowEvent>()
            .add_message::<GamepadConnectionEvent>()
            .add_message::<RawGamepadEvent>()
            .init_resource::<DropRealFocusDependentMessages>()
            .add_systems(
                RestoreStashedMessagesSchedule,
                primary_window_has_operating_system_focus
                    .pipe(record_focus_decision)
                    .in_set(RecordFocusDecisionSystems),
            )
            .add_systems(
                PreUpdate,
                (
                    forget_disconnected_hidden_gamepads,
                    hide_real_gamepads_while_blocked
                        .run_if(real_input_is_blocked)
                        .after(forget_disconnected_hidden_gamepads)
                        .after(gamepad_connection_system)
                        .before(gamepad_event_processing_system),
                    restore_real_gamepads_when_unblocked
                        .run_if(not(real_input_is_blocked))
                        .after(forget_disconnected_hidden_gamepads)
                        .before(gamepad_event_processing_system),
                    copy_blocking_into_status,
                    apply_cursor_hit_test.run_if(
                        resource_changed::<RealInputBlocking>.or_eager(primary_window_appeared),
                    ),
                ),
            );
        add_message_stashing(app);
    }

    // Other plugins insert schedules after `Last` too (bevy_remote adds `RemoteLast`), and
    // whichever plugin builds later lands first. Moving the stash schedule to the very end once
    // every plugin is built keeps those schedules' readers from seeing emptied stores. The restore
    // schedule moves to the very front for the mirror reason: nothing may run before it and read
    // a temporary store. The inserts in `build` stay for apps that never run `cleanup`.
    fn cleanup(&self, app: &mut App) {
        if let Some(mut order) = app.world_mut().get_resource_mut::<MainScheduleOrder>() {
            let stash = StashInjectedMessages.intern();
            let restore = RestoreStashedMessagesSchedule.intern();
            order
                .labels
                .retain(|existing| *existing != stash && *existing != restore);
            order.labels.push(stash);
            order.labels.insert(0, restore);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::input::{
        ButtonState,
        gamepad::{
            GamepadButton, GamepadButtonStateChangedEvent, GamepadConnection,
            RawGamepadButtonChangedEvent, RawGamepadEvent,
        },
        keyboard::{Key, KeyCode},
    };
    use bevy::window::WindowResized;

    fn app_with_real_input() -> App {
        let mut app = App::new();
        app.add_plugins(DriverRealInputPlugin);
        app
    }

    fn write_keyboard_and_motion(app: &mut App) {
        app.world_mut().write_message(KeyboardInput {
            key_code: KeyCode::KeyA,
            logical_key: Key::Character("a".into()),
            state: ButtonState::Pressed,
            text: None,
            repeat: false,
            window: Entity::PLACEHOLDER,
        });
        app.world_mut()
            .write_message(MouseMotion { delta: Vec2::X });
    }

    #[test]
    fn real_messages_between_updates_are_dropped_only_while_blocked() {
        let mut app = app_with_real_input();
        app.init_resource::<SeenLengths>()
            .add_systems(Update, record_lengths);
        write_keyboard_and_motion(&mut app);
        app.update();
        app.world_mut()
            .resource_mut::<RealInputBlocking>()
            .set_blocked(true);
        app.update();
        write_keyboard_and_motion(&mut app);
        app.update();
        let seen = app.world().resource::<SeenLengths>();
        assert_eq!(seen.keyboard, vec![1, 0, 0]);
        assert_eq!(seen.motion, vec![1, 0, 0]);
    }

    fn keyboard_message() -> KeyboardInput {
        KeyboardInput {
            key_code: KeyCode::KeyA,
            logical_key: Key::Character("a".into()),
            state: ButtonState::Pressed,
            text: None,
            repeat: false,
            window: Entity::PLACEHOLDER,
        }
    }

    // Lengths of the stores as an `Update` system sees them, one entry per frame. The stores
    // are stashed after `Last`, so a read between updates would always see an empty one.
    #[derive(Resource, Default)]
    struct SeenLengths {
        keyboard: Vec<usize>,
        ime: Vec<usize>,
        motion: Vec<usize>,
    }

    fn inject_once(
        mut keyboard: MessageWriter<KeyboardInput>,
        mut ime: MessageWriter<Ime>,
        mut done: Local<bool>,
    ) {
        if !*done {
            *done = true;
            keyboard.write(keyboard_message());
            ime.write(Ime::Disabled {
                window: Entity::PLACEHOLDER,
            });
        }
    }

    fn record_lengths(
        keyboard: Res<Messages<KeyboardInput>>,
        ime: Res<Messages<Ime>>,
        motion: Res<Messages<MouseMotion>>,
        mut seen: ResMut<SeenLengths>,
    ) {
        seen.motion.push(motion.len());
        seen.keyboard.push(keyboard.len());
        seen.ime.push(ime.len());
    }

    fn blocked_app_with_injection() -> App {
        let mut app = app_with_real_input();
        app.init_resource::<SeenLengths>()
            .add_systems(
                First,
                inject_once.after(bevy::ecs::message::MessageUpdateSystems),
            )
            .add_systems(Update, record_lengths);
        app.world_mut()
            .resource_mut::<RealInputBlocking>()
            .set_blocked(true);
        app
    }

    #[test]
    fn injected_messages_survive_into_the_next_frame_while_blocked() {
        let mut app = blocked_app_with_injection();
        app.update();
        app.update();
        let seen = app.world().resource::<SeenLengths>();
        assert_eq!(seen.keyboard, vec![1, 1]);
        assert_eq!(seen.ime, vec![1, 1]);
    }

    #[test]
    fn injected_messages_live_exactly_two_updates_while_blocked() {
        let mut app = blocked_app_with_injection();
        for _ in 0..4 {
            app.update();
        }
        let seen = app.world().resource::<SeenLengths>();
        assert_eq!(seen.keyboard, vec![1, 1, 0, 0]);
        assert_eq!(seen.ime, vec![1, 1, 0, 0]);
    }

    #[test]
    fn real_messages_written_between_updates_are_dropped_while_blocked() {
        let mut app = blocked_app_with_injection();
        app.update();
        app.world_mut().write_message(keyboard_message());
        app.world_mut().write_message(Ime::Disabled {
            window: Entity::PLACEHOLDER,
        });
        app.update();
        let seen = app.world().resource::<SeenLengths>();
        assert_eq!(seen.keyboard, vec![1, 1]);
        assert_eq!(seen.ime, vec![1, 1]);
    }

    #[test]
    fn turning_blocking_off_restores_the_stash() {
        let mut app = blocked_app_with_injection();
        app.update();
        app.world_mut()
            .resource_mut::<RealInputBlocking>()
            .set_blocked(false);
        app.update();
        let seen = app.world().resource::<SeenLengths>();
        assert_eq!(seen.keyboard, vec![1, 1]);
        assert!(
            app.world()
                .resource::<MessageStash<KeyboardInput>>()
                .0
                .is_none()
        );
        assert_eq!(app.world().resource::<Messages<KeyboardInput>>().len(), 1);
    }

    // Counts of `WindowEvent` kinds as an `Update` system sees them, one entry per frame.
    #[derive(Resource, Default)]
    struct SeenWindowEvents {
        keyboard: Vec<usize>,
        resized: Vec<usize>,
    }

    fn record_window_events(
        window_events: Res<Messages<WindowEvent>>,
        mut seen: ResMut<SeenWindowEvents>,
    ) {
        let count = |wanted: fn(&WindowEvent) -> bool| {
            window_events
                .get_cursor()
                .read(&window_events)
                .filter(|event| wanted(event))
                .count()
        };
        seen.keyboard.push(count(|event| {
            matches!(event, WindowEvent::KeyboardInput(_))
        }));
        seen.resized.push(count(|event| {
            matches!(event, WindowEvent::WindowResized(_))
        }));
    }

    fn real_keyboard_window_event() -> WindowEvent {
        WindowEvent::KeyboardInput(keyboard_message())
    }

    fn real_resize_window_event() -> WindowEvent {
        WindowEvent::WindowResized(WindowResized {
            window: Entity::PLACEHOLDER,
            width: 10.0,
            height: 10.0,
        })
    }

    fn inject_window_event_once(
        mut window_events: MessageWriter<WindowEvent>,
        mut done: Local<bool>,
    ) {
        if !*done {
            *done = true;
            window_events.write(real_keyboard_window_event());
        }
    }

    fn window_event_app(blocked: bool) -> App {
        let mut app = app_with_real_input();
        app.init_resource::<SeenWindowEvents>()
            .add_systems(Update, record_window_events);
        app.world_mut()
            .resource_mut::<RealInputBlocking>()
            .set_blocked(blocked);
        app
    }

    #[test]
    fn blocked_real_window_input_is_dropped_but_other_window_events_survive() {
        let mut app = window_event_app(true);
        app.update();
        app.world_mut().write_message(real_keyboard_window_event());
        app.world_mut().write_message(real_resize_window_event());
        app.update();
        let seen = app.world().resource::<SeenWindowEvents>();
        assert_eq!(seen.keyboard, vec![0, 0]);
        assert_eq!(seen.resized, vec![0, 1]);
    }

    #[test]
    fn injected_window_events_survive_into_the_next_frame_while_blocked() {
        let mut app = window_event_app(true);
        app.add_systems(
            First,
            inject_window_event_once.after(bevy::ecs::message::MessageUpdateSystems),
        );
        app.update();
        app.update();
        let seen = app.world().resource::<SeenWindowEvents>();
        assert_eq!(seen.keyboard, vec![1, 1]);
    }

    #[test]
    fn real_window_input_is_untouched_while_not_blocked() {
        let mut app = window_event_app(false);
        app.world_mut().write_message(real_keyboard_window_event());
        app.world_mut().write_message(real_resize_window_event());
        app.update();
        let seen = app.world().resource::<SeenWindowEvents>();
        assert_eq!(seen.keyboard, vec![1]);
        assert_eq!(seen.resized, vec![1]);
    }

    #[test]
    fn unfocused_restore_keeps_real_window_input() {
        let mut messages = Messages::<WindowEvent>::default();
        messages.write(real_keyboard_window_event());
        messages.write(real_resize_window_event());
        let mut stash = MessageStash(Some(Messages::<WindowEvent>::default()));
        restore_messages_keeping(
            |event| !should_drop_real_window_event(event, false),
            &mut messages,
            &mut stash,
        );
        assert_eq!(messages.len(), 2);
    }

    #[test]
    fn window_event_classification_follows_the_decided_rules() {
        let ime = WindowEvent::Ime(Ime::Disabled {
            window: Entity::PLACEHOLDER,
        });
        let file_drop = WindowEvent::FileDragAndDrop(FileDragAndDrop::HoveredFileCanceled {
            window: Entity::PLACEHOLDER,
        });
        for drop_focus_dependent in [true, false] {
            assert!(should_drop_real_window_event(&ime, drop_focus_dependent));
            assert!(should_drop_real_window_event(
                &file_drop,
                drop_focus_dependent
            ));
            assert!(!should_drop_real_window_event(
                &real_resize_window_event(),
                drop_focus_dependent
            ));
        }
        let keyboard = real_keyboard_window_event();
        assert!(should_drop_real_window_event(&keyboard, true));
        assert!(!should_drop_real_window_event(&keyboard, false));
    }

    #[derive(ScheduleLabel, Debug, Clone, PartialEq, Eq, Hash)]
    struct LaterPluginSchedule;

    #[test]
    fn the_stash_schedule_runs_last_and_the_restore_first_after_cleanup() {
        let mut app = App::new();
        app.init_schedule(LaterPluginSchedule);
        app.world_mut()
            .resource_mut::<MainScheduleOrder>()
            .insert_after(Last, LaterPluginSchedule);
        app.add_plugins(DriverRealInputPlugin);
        let stash = StashInjectedMessages.intern();
        let restore = RestoreStashedMessagesSchedule.intern();
        let later = LaterPluginSchedule.intern();
        let position = |app: &App, label| {
            app.world()
                .resource::<MainScheduleOrder>()
                .labels
                .iter()
                .position(|existing| *existing == label)
        };
        // Built after the other plugin's schedule, the stash lands first after `Last`.
        assert_eq!(
            position(&app, stash),
            position(&app, later).map(|at| at - 1)
        );

        app.finish();
        app.cleanup();
        let order = app.world().resource::<MainScheduleOrder>();
        assert_eq!(order.labels.last(), Some(&stash));
        assert_eq!(order.labels.first(), Some(&restore));
        for label in [stash, restore] {
            let count = order
                .labels
                .iter()
                .filter(|existing| **existing == label)
                .count();
            assert_eq!(count, 1);
        }
    }

    fn motion_store(count: usize) -> Messages<MouseMotion> {
        let mut store = Messages::<MouseMotion>::default();
        for _ in 0..count {
            store.write(MouseMotion { delta: Vec2::X });
        }
        store
    }

    #[test]
    fn unfocused_restore_keeps_real_messages_exactly_once() {
        let mut messages = motion_store(2);
        let mut stash = MessageStash(Some(motion_store(1)));
        restore_messages(false, &mut messages, &mut stash);
        assert_eq!(messages.len(), 3);
        assert!(stash.0.is_none());
    }

    #[test]
    fn focused_restore_drops_real_messages() {
        let mut messages = motion_store(2);
        let mut stash = MessageStash(Some(motion_store(1)));
        restore_messages(true, &mut messages, &mut stash);
        assert_eq!(messages.len(), 1);
    }

    #[test]
    fn restoring_without_a_stash_changes_nothing() {
        let mut messages = motion_store(2);
        let mut stash = MessageStash::<MouseMotion>::default();
        restore_messages(true, &mut messages, &mut stash);
        assert_eq!(messages.len(), 2);
    }

    #[test]
    fn clearing_follows_the_operating_system_focus() {
        assert!(should_clear_for_focus(None));
        assert!(should_clear_for_focus(Some(true)));
        assert!(!should_clear_for_focus(Some(false)));
    }

    fn app_with_gamepad_input() -> App {
        let mut app = App::new();
        app.add_plugins((bevy::input::InputPlugin, DriverRealInputPlugin));
        app
    }

    fn connect_gamepad(app: &mut App) -> Entity {
        let entity = app.world_mut().spawn_empty().id();
        app.world_mut().write_message(GamepadConnectionEvent::new(
            entity,
            GamepadConnection::Connected {
                name: "test pad".into(),
                vendor_id: Some(1),
                product_id: Some(2),
            },
        ));
        app.update();
        entity
    }

    fn press_south(app: &mut App, entity: Entity) {
        app.world_mut()
            .write_message(RawGamepadEvent::Button(RawGamepadButtonChangedEvent::new(
                entity,
                GamepadButton::South,
                1.0,
            )));
    }

    fn state_change_count(app: &App) -> usize {
        app.world()
            .resource::<Messages<GamepadButtonStateChangedEvent>>()
            .len()
    }

    #[test]
    fn real_gamepads_are_hidden_while_blocked_and_restored_after() {
        let mut app = app_with_gamepad_input();
        let entity = connect_gamepad(&mut app);
        assert!(app.world().get::<Gamepad>(entity).is_some());

        app.world_mut()
            .resource_mut::<RealInputBlocking>()
            .set_blocked(true);
        press_south(&mut app, entity);
        app.update();
        assert!(app.world().get::<Gamepad>(entity).is_none());
        assert_eq!(state_change_count(&app), 0);

        app.world_mut()
            .resource_mut::<RealInputBlocking>()
            .set_blocked(false);
        app.update();
        let restored = app.world().get::<Gamepad>(entity);
        assert_eq!(
            restored.map(|gamepad| (gamepad.vendor_id(), gamepad.product_id())),
            Some((Some(1), Some(2)))
        );
    }

    #[test]
    fn a_button_held_while_hiding_reads_released_after_restore() {
        let mut app = app_with_gamepad_input();
        let entity = connect_gamepad(&mut app);
        press_south(&mut app, entity);
        app.update();
        let pressed = |app: &App| {
            app.world()
                .get::<Gamepad>(entity)
                .map(|gamepad| gamepad.pressed(GamepadButton::South))
        };
        assert_eq!(pressed(&app), Some(true));

        app.world_mut()
            .resource_mut::<RealInputBlocking>()
            .set_blocked(true);
        app.update();
        assert!(app.world().get::<Gamepad>(entity).is_none());

        app.world_mut()
            .resource_mut::<RealInputBlocking>()
            .set_blocked(false);
        app.update();
        assert_eq!(pressed(&app), Some(false));
    }

    #[test]
    fn a_gamepad_that_disconnects_while_hidden_is_not_restored() {
        let mut app = app_with_gamepad_input();
        let entity = connect_gamepad(&mut app);
        app.world_mut()
            .resource_mut::<RealInputBlocking>()
            .set_blocked(true);
        app.update();
        app.world_mut().write_message(GamepadConnectionEvent::new(
            entity,
            GamepadConnection::Disconnected,
        ));
        app.update();
        app.world_mut()
            .resource_mut::<RealInputBlocking>()
            .set_blocked(false);
        app.update();
        assert!(app.world().get::<Gamepad>(entity).is_none());
    }

    #[test]
    fn driver_gamepads_keep_their_gamepad_while_blocked() {
        let mut app = app_with_gamepad_input();
        let entity = app
            .world_mut()
            .spawn((Gamepad::default(), DriverGamepad))
            .id();
        app.world_mut()
            .resource_mut::<RealInputBlocking>()
            .set_blocked(true);
        press_south(&mut app, entity);
        app.update();
        assert!(app.world().get::<Gamepad>(entity).is_some());
        assert_eq!(state_change_count(&app), 1);
    }

    fn hit_test_of(app: &App, window: Entity) -> Option<bool> {
        app.world()
            .get::<CursorOptions>(window)
            .map(|options| options.hit_test)
    }

    #[test]
    fn hit_test_follows_the_blocked_state_and_is_not_rewritten_while_steady() {
        let mut app = app_with_real_input();
        let window = app
            .world_mut()
            .spawn((Window::default(), PrimaryWindow))
            .id();
        app.update();
        assert_eq!(hit_test_of(&app, window), Some(true));

        app.world_mut()
            .resource_mut::<RealInputBlocking>()
            .set_blocked(true);
        app.update();
        assert_eq!(hit_test_of(&app, window), Some(false));

        if let Some(mut options) = app.world_mut().get_mut::<CursorOptions>(window) {
            options.hit_test = true;
        }
        app.update();
        assert_eq!(
            hit_test_of(&app, window),
            Some(true),
            "a steady state must not be written again"
        );

        app.world_mut()
            .resource_mut::<RealInputBlocking>()
            .set_blocked(false);
        app.update();
        assert_eq!(hit_test_of(&app, window), Some(true));
    }

    #[test]
    fn a_game_set_hit_test_false_survives_block_and_unblock() {
        let mut app = app_with_real_input();
        let window = app
            .world_mut()
            .spawn((Window::default(), PrimaryWindow))
            .id();
        if let Some(mut options) = app.world_mut().get_mut::<CursorOptions>(window) {
            options.hit_test = false;
        }
        app.update();
        app.world_mut()
            .resource_mut::<RealInputBlocking>()
            .set_blocked(true);
        app.update();
        assert_eq!(hit_test_of(&app, window), Some(false));
        app.world_mut()
            .resource_mut::<RealInputBlocking>()
            .set_blocked(false);
        app.update();
        assert_eq!(hit_test_of(&app, window), Some(false));
    }

    #[test]
    fn a_window_that_spawns_while_blocked_gets_hit_test_false() {
        let mut app = app_with_real_input();
        app.world_mut()
            .resource_mut::<RealInputBlocking>()
            .set_blocked(true);
        app.update();
        let window = app
            .world_mut()
            .spawn((Window::default(), PrimaryWindow))
            .id();
        app.update();
        assert_eq!(hit_test_of(&app, window), Some(false));
        app.world_mut()
            .resource_mut::<RealInputBlocking>()
            .set_blocked(false);
        app.update();
        assert_eq!(hit_test_of(&app, window), Some(true));
    }

    #[test]
    fn status_reports_the_blocked_state() {
        let mut app = app_with_real_input();
        app.world_mut()
            .resource_mut::<RealInputBlocking>()
            .set_blocked(true);
        app.update();
        assert!(app.world().resource::<DriverStatus>().real_input_blocked);
    }

    #[test]
    fn the_automatic_start_applies_once() {
        let mut blocking = RealInputBlocking::default();
        blocking.block_for_first_command();
        assert!(blocking.is_blocked());
        blocking.set_blocked(false);
        blocking.block_for_first_command();
        assert!(!blocking.is_blocked());
    }

    #[test]
    fn an_explicit_choice_beats_the_automatic_start() {
        let mut blocking = RealInputBlocking::default();
        blocking.set_blocked(false);
        blocking.block_for_first_command();
        assert!(!blocking.is_blocked());
    }

    fn arguments(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn off_screen_needs_a_script_and_no_on_screen_argument() {
        assert!(should_place_off_screen(true, true, arguments(&[])));
        assert!(should_place_off_screen(
            true,
            true,
            arguments(&["--drive-script", "a.jsonl"])
        ));
        assert!(!should_place_off_screen(true, false, arguments(&[])));
        assert!(!should_place_off_screen(false, true, arguments(&[])));
        assert!(!should_place_off_screen(
            true,
            true,
            arguments(&["--drive-on-screen", "--drive-script", "a.jsonl"])
        ));
        assert!(!should_place_off_screen(
            true,
            true,
            arguments(&["--on-screen", "--input-script", "a.jsonl"])
        ));
    }

    #[test]
    fn the_off_screen_flag_places_a_live_run_off_screen() {
        assert!(should_place_off_screen(
            true,
            false,
            arguments(&["--drive-off-screen"])
        ));
        assert!(should_place_off_screen(
            true,
            false,
            arguments(&["--drive-port", "15702", "--drive-off-screen"])
        ));
        assert!(!should_place_off_screen(
            false,
            false,
            arguments(&["--drive-off-screen"])
        ));
    }

    #[test]
    fn on_screen_beats_the_off_screen_flag() {
        assert!(!should_place_off_screen(
            true,
            false,
            arguments(&["--drive-off-screen", "--drive-on-screen"])
        ));
        assert_eq!(
            screen_flags(arguments(&["--drive-on-screen", "--drive-off-screen"])),
            (true, true)
        );
    }

    #[test]
    fn placing_off_screen_moves_and_unfocuses_the_primary_window() {
        let mut world = World::new();
        assert!(!place_primary_window_off_screen(&mut world));
        let window = world.spawn((Window::default(), PrimaryWindow)).id();
        assert!(place_primary_window_off_screen(&mut world));
        let placed = world
            .get::<Window>(window)
            .map(|window| (window.position, window.focused));
        assert_eq!(
            placed,
            Some((WindowPosition::At(OFF_SCREEN_POSITION), false))
        );
    }
}
