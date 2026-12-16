//! Command types and parsing.

use std::fmt;

use bevy::{
    input::{
        gamepad::{GamepadAxis, GamepadButton},
        keyboard::KeyCode,
        mouse::MouseButton,
    },
    math::Vec2,
};
use serde::{Deserialize, de::Error as _};
use serde_json::{Map, Value};

use crate::{
    comparison::{Comparison, ComparisonKeys},
    gamepad_injection::{GamepadSlot, deserialize_gamepad_axis, deserialize_gamepad_button},
    remote::RESERVED_PREFIX,
    render_readiness::SETTLED_RENDER_FRAMES,
    suggest,
    targets::NAME_TARGET,
    time_control::{MAXIMUM_FIXED_STEP_MILLISECONDS, MAXIMUM_SPEED_FACTOR},
};

/// A position in logical pixels in the primary window, origin top left.
pub type LogicalPoint = [f32; 2];

/// A position the game names instead of the script spelling it in pixels, such as
/// `{"target":"cell","column":3,"row":5}`.
///
/// The game turns it into a pixel position with a system registered through
/// `add_target`, right before the command runs.
///
/// A bare JSON string such as `"New Game"` is shorthand for the built-in `name` target,
/// `{"target":"name","name":"New Game"}`: the entity with that `Name`.
#[derive(Debug, Clone, PartialEq)]
pub struct DriverTarget {
    /// Name the game registered its target system under.
    pub target: String,
    /// Every other key of the object, handed to the target system as a JSON object. The key
    /// `target` is reserved for the name, so a target system never receives an argument by that
    /// name.
    pub arguments: Map<String, Value>,
}

#[derive(Deserialize)]
struct DriverTargetObject {
    target: String,
    #[serde(flatten)]
    arguments: Map<String, Value>,
}

impl<'de> Deserialize<'de> for DriverTarget {
    fn deserialize<DeserializerType>(
        deserializer: DeserializerType,
    ) -> Result<Self, DeserializerType::Error>
    where
        DeserializerType: serde::Deserializer<'de>,
    {
        match Value::deserialize(deserializer)? {
            Value::String(entity_name) => {
                let mut arguments = Map::new();
                arguments.insert("name".to_owned(), Value::String(entity_name));
                Ok(Self {
                    target: NAME_TARGET.to_owned(),
                    arguments,
                })
            }
            value => serde_json::from_value::<DriverTargetObject>(value)
                .map(|object| Self {
                    target: object.target,
                    arguments: object.arguments,
                })
                .map_err(DeserializerType::Error::custom),
        }
    }
}

/// One end of a `drag` or `touch_drag`: a pixel position or a game-defined target.
#[derive(Debug, Clone, PartialEq)]
pub enum PointerPosition {
    /// Logical pixels, written as `[x, y]`.
    Pixels(LogicalPoint),
    /// A position the game's target system computes when the command starts.
    Target(DriverTarget),
}

impl PointerPosition {
    /// The pixel position, or none while it is still a target.
    #[must_use]
    pub fn pixels(&self) -> Option<Vec2> {
        match self {
            Self::Pixels(point) => Some(Vec2::from(*point)),
            Self::Target(_) => None,
        }
    }
}

impl<'de> Deserialize<'de> for PointerPosition {
    fn deserialize<DeserializerType>(
        deserializer: DeserializerType,
    ) -> Result<Self, DeserializerType::Error>
    where
        DeserializerType: serde::Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        match value {
            Value::Array(_) => serde_json::from_value(value)
                .map(Self::Pixels)
                .map_err(DeserializerType::Error::custom),
            Value::Object(_) | Value::String(_) => serde_json::from_value(value)
                .map(Self::Target)
                .map_err(DeserializerType::Error::custom),
            _ => Err(DeserializerType::Error::custom(
                "a position must be [x, y], an entity name string, or an object with a \
                 \"target\" key",
            )),
        }
    }
}

/// The part of the window a `screenshot` keeps: pixels or something that has a rectangle.
#[derive(Debug, Clone, PartialEq)]
pub enum RegionSource {
    /// `[x, y, width, height]` in logical pixels, origin top left.
    Pixels([f32; 4]),
    /// A UI node by `Name` (a bare string or `{"target":"name","name":"..."}`), or a game target.
    /// Only a UI node has a rectangle; anything else fails when the command runs.
    Target(DriverTarget),
}

impl<'de> Deserialize<'de> for RegionSource {
    fn deserialize<DeserializerType>(
        deserializer: DeserializerType,
    ) -> Result<Self, DeserializerType::Error>
    where
        DeserializerType: serde::Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        match value {
            Value::Array(_) => serde_json::from_value(value)
                .map(Self::Pixels)
                .map_err(|_| {
                    DeserializerType::Error::custom(
                        "a region given as numbers must be [x, y, width, height]",
                    )
                }),
            Value::Object(_) | Value::String(_) => serde_json::from_value(value)
                .map(Self::Target)
                .map_err(DeserializerType::Error::custom),
            _ => Err(DeserializerType::Error::custom(
                "a region must be [x, y, width, height], a UI node's Name string, or an object \
                 with a \"target\" key",
            )),
        }
    }
}

const DEFAULT_TAP_HOLD_FRAMES: u32 = 1;
const DEFAULT_DRAG_FRAMES: u32 = 10;
/// Largest frame count one command may use.
pub const MAXIMUM_COMMAND_FRAMES: u32 = 100_000;
/// Seconds `wait_until_drawn` waits when the command gives no `timeout_seconds`.
pub const DEFAULT_DRAWN_TIMEOUT_SECONDS: f32 = 60.0;
/// Largest `timeout_seconds` a `wait_until_drawn` command may use.
pub const MAXIMUM_DRAWN_TIMEOUT_SECONDS: f32 = 3600.0;
/// Seconds `wait_until` waits when the command gives no `timeout_seconds`.
pub const DEFAULT_WAIT_UNTIL_TIMEOUT_SECONDS: f32 = 10.0;
/// Largest `timeout_seconds` a `wait_until` command may use.
pub const MAXIMUM_WAIT_UNTIL_TIMEOUT_SECONDS: f32 = 3600.0;
/// Largest `settle_frames` a `wait_until_drawn` command may use.
pub const MAXIMUM_DRAWN_SETTLE_FRAMES: u32 = 600;
/// Largest `width` or `height`, in logical pixels, a `resize` command may use.
pub const MAXIMUM_WINDOW_SIZE: f32 = 8192.0;

fn default_hold_frames() -> u32 {
    DEFAULT_TAP_HOLD_FRAMES
}

fn default_drag_frames() -> u32 {
    DEFAULT_DRAG_FRAMES
}

fn default_drawn_timeout_seconds() -> f32 {
    DEFAULT_DRAWN_TIMEOUT_SECONDS
}

fn default_wait_until_timeout_seconds() -> f32 {
    DEFAULT_WAIT_UNTIL_TIMEOUT_SECONDS
}

fn default_drawn_settle_frames() -> u32 {
    SETTLED_RENDER_FRAMES
}

fn default_mouse_button() -> MouseButton {
    MouseButton::Left
}

/// Unit of a `scroll` command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrollUnit {
    /// Wheel notches.
    #[default]
    Line,
    /// Pixels, as a trackpad reports.
    Pixel,
}

/// Phase of a `touch` command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TouchCommandPhase {
    /// A finger touched the screen.
    Started,
    /// A finger moved.
    Moved,
    /// A finger lifted.
    Ended,
    /// The touch was interrupted.
    Canceled,
}

/// What a failed command does to the commands queued after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureMode {
    /// Drop every queued command that is not marked `always`, then run the rest.
    #[default]
    Stop,
    /// Keep running the queue, so one run reports every failure.
    Continue,
    /// Keep running after a failed `expect` or `read`, which is recorded as usual. Any other
    /// failed command stops the queue exactly like `stop`.
    ContinueExpects,
}

/// The JSON key that marks a command as running even after a failure.
const ALWAYS_KEY: &str = "always";

/// The commands a `same_frame` group may hold, as the error message lists them.
const SAME_FRAME_STEP_NAMES: &str =
    "mouse_move, mouse_down, mouse_up, touch, key_down, key_up, and scroll";

/// One input or control command, as written in JSON.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum DriverCommand {
    /// Press a key and keep it held.
    KeyDown {
        /// Physical key, by `KeyCode` name such as `KeyA` or `Space`.
        key: KeyCode,
        /// Text the key produces, if any.
        #[serde(default)]
        text: Option<String>,
    },
    /// Release a key.
    KeyUp {
        /// Physical key.
        key: KeyCode,
    },
    /// Press a key, hold it for some frames, then release it.
    KeyTap {
        /// Physical key.
        key: KeyCode,
        /// Text the key produces, if any.
        #[serde(default)]
        text: Option<String>,
        /// Frames the key stays down. Must be at least 1.
        #[serde(default = "default_hold_frames")]
        hold_frames: u32,
    },
    /// Type each character as a key press, one key down and one key up per frame.
    TypeText {
        /// Characters to type.
        text: String,
    },
    /// Move the cursor, to `at` or to `x` and `y`. Exactly one of the two forms is required.
    MouseMove {
        /// Logical x. Requires `y`.
        #[serde(default)]
        x: Option<f32>,
        /// Logical y. Requires `x`.
        #[serde(default)]
        y: Option<f32>,
        /// Game-defined target to move to, instead of `x` and `y`.
        #[serde(default)]
        at: Option<DriverTarget>,
    },
    /// Press a mouse button.
    MouseDown {
        /// Button, `Left` by default.
        #[serde(default = "default_mouse_button")]
        button: MouseButton,
    },
    /// Release a mouse button.
    MouseUp {
        /// Button, `Left` by default.
        #[serde(default = "default_mouse_button")]
        button: MouseButton,
    },
    /// Press and release a mouse button, moving first when `at`, or `x` and `y`, are given.
    Click {
        /// Button, `Left` by default.
        #[serde(default = "default_mouse_button")]
        button: MouseButton,
        /// Logical x to move to first. Requires `y`.
        #[serde(default)]
        x: Option<f32>,
        /// Logical y to move to first. Requires `x`.
        #[serde(default)]
        y: Option<f32>,
        /// Game-defined target to move to first, instead of `x` and `y`.
        #[serde(default)]
        at: Option<DriverTarget>,
    },
    /// Press at `from`, move in evenly spaced steps to `to` (or `from` plus `by`), and release.
    Drag {
        /// Start position, `[x, y]` or a game-defined target.
        from: PointerPosition,
        /// End position, `[x, y]` or a game-defined target. Give exactly one of `to` and `by`;
        /// parsing refuses both or neither, and a command built in Rust fails when queued.
        #[serde(default)]
        to: Option<PointerPosition>,
        /// Offset `[dx, dy]` in plain logical pixels (may be negative) from the start position to
        /// the end position. It is never a target.
        #[serde(default)]
        by: Option<LogicalPoint>,
        /// Button, `Left` by default.
        #[serde(default = "default_mouse_button")]
        button: MouseButton,
        /// Number of moves from `from` to `to`. Must be at least 1.
        #[serde(default = "default_drag_frames")]
        frames: u32,
    },
    /// Scroll the wheel.
    Scroll {
        /// Horizontal amount.
        #[serde(default)]
        x: f32,
        /// Vertical amount.
        #[serde(default)]
        y: f32,
        /// Unit of the amounts.
        #[serde(default)]
        unit: ScrollUnit,
    },
    /// Send one touch event.
    Touch {
        /// Touch phase.
        phase: TouchCommandPhase,
        /// Logical x. Requires `y`.
        #[serde(default)]
        x: Option<f32>,
        /// Logical y. Requires `x`.
        #[serde(default)]
        y: Option<f32>,
        /// Game-defined target to touch, instead of `x` and `y`.
        #[serde(default)]
        at: Option<DriverTarget>,
        /// Finger identifier. A `started` phase on a finger that is already held fails.
        #[serde(default)]
        id: u64,
    },
    /// Touch down at `from`, move in evenly spaced steps to `to` (or `from` plus `by`), and lift.
    TouchDrag {
        /// Start position, `[x, y]` or a game-defined target.
        from: PointerPosition,
        /// End position, `[x, y]` or a game-defined target. Give exactly one of `to` and `by`;
        /// parsing refuses both or neither, and a command built in Rust fails when queued.
        #[serde(default)]
        to: Option<PointerPosition>,
        /// Offset `[dx, dy]` in plain logical pixels (may be negative) from the start position to
        /// the end position. It is never a target.
        #[serde(default)]
        by: Option<LogicalPoint>,
        /// Finger identifier. Without one, the drag uses finger 0, or the lowest finger that is
        /// not held when the drag starts running when finger 0 is held. A drag that names a held
        /// finger fails.
        #[serde(default)]
        id: Option<u64>,
        /// Number of moves from `from` to `to`. Must be at least 1.
        #[serde(default = "default_drag_frames")]
        frames: u32,
    },
    /// Send several input steps in one frame, so the game sees them in the same update. Use it for
    /// input that must not be spread over frames, such as a cursor move and a button release that
    /// picking has to read together.
    ///
    /// Only single-frame input is allowed inside: `mouse_move`, `mouse_down`, `mouse_up`,
    /// `touch`, `key_down`, `key_up`, and `scroll`. Each step takes the same fields as when it is
    /// written alone, targets included; every target resolves before any step is sent. At least
    /// one step is required. A press and a release of the same button or key in one group are
    /// invisible to `pressed()`; only systems that read `just_pressed`, `just_released`, or the
    /// raw input messages see them. A step that fails while applying, or whose target does not
    /// resolve, fails the command with `same_frame step N: ...` and drops the later steps.
    /// Example:
    /// `{"command":"same_frame","steps":[{"command":"mouse_move","x":400,"y":300},{"command":"mouse_up"}]}`.
    SameFrame {
        /// The steps, sent in order within one frame.
        steps: Vec<DriverCommand>,
    },
    /// Two-finger pinch gesture.
    Pinch {
        /// Pinch amount.
        delta: f32,
    },
    /// Two-finger rotation gesture.
    Rotate {
        /// Rotation amount.
        delta: f32,
    },
    /// Pan gesture.
    Pan {
        /// Horizontal amount.
        x: f32,
        /// Vertical amount.
        y: f32,
    },
    /// Double tap gesture.
    DoubleTap {},
    /// Connect a fake gamepad in a slot.
    GamepadConnect {
        /// Slot number the other gamepad commands use.
        gamepad: GamepadSlot,
    },
    /// Disconnect the fake gamepad in a slot.
    GamepadDisconnect {
        /// Slot number.
        gamepad: GamepadSlot,
    },
    /// Set a fake gamepad button's value.
    #[serde(rename = "gamepad_button")]
    GamepadSetButton {
        /// Slot number.
        gamepad: GamepadSlot,
        /// Button by snake_case name, such as `south` or `d_pad_up`.
        #[serde(deserialize_with = "deserialize_gamepad_button")]
        button: GamepadButton,
        /// From 0.0 (released) to 1.0 (pressed).
        value: f32,
    },
    /// Set a fake gamepad axis position.
    #[serde(rename = "gamepad_axis")]
    GamepadSetAxis {
        /// Slot number.
        gamepad: GamepadSlot,
        /// Axis by snake_case name, such as `left_stick_x`.
        #[serde(deserialize_with = "deserialize_gamepad_axis")]
        axis: GamepadAxis,
        /// From -1.0 to 1.0.
        value: f32,
    },
    /// Wait for a number of frames.
    WaitFrames {
        /// Frames to wait.
        frames: u32,
    },
    /// Wait for wall-clock seconds, measured with `std::time::Instant` from the moment the wait
    /// starts. Pausing virtual time or `time_fixed_step` does not change its length.
    WaitSeconds {
        /// Seconds to wait.
        seconds: f32,
    },
    /// Wait until the render pipelines in use have compiled and a frame using them was drawn,
    /// or until `timeout_seconds` of wall-clock time have passed.
    WaitUntilDrawn {
        /// Wall-clock seconds before giving up and recording an error. Above 0 and at most 3600.
        #[serde(default = "default_drawn_timeout_seconds")]
        timeout_seconds: f32,
        /// Render frames in a row with nothing compiling that count as drawn. From 1 to 600;
        /// default 3. A game that keeps making new pipelines may never have 3 such frames in a
        /// row, so a script for it can ask for fewer.
        #[serde(default = "default_drawn_settle_frames")]
        settle_frames: u32,
    },
    /// Capture the primary window to a PNG file, relative to the working directory.
    Screenshot {
        /// Output path.
        path: String,
        /// Keep only this part of the window: `[x, y, width, height]` in logical pixels, or a UI
        /// node by `Name`. Default: the whole window. A node's rectangle is read when the command
        /// runs, not when the capture completes, and only the window edge clips it (a parent
        /// node's clipping and scroll containers are ignored).
        #[serde(default)]
        region: Option<RegionSource>,
        /// Logical pixels added on every side of `region` before it is clipped to the window.
        /// A number of at least 0; default 0.
        #[serde(default)]
        padding: f32,
    },
    /// Ask Bevy to minimize the primary window. Only requests the change; use `wait_frames` and
    /// read `window_minimized` in `drive/status` to see it happen.
    WindowMinimize {},
    /// Ask Bevy to restore the primary window from minimized. Only requests the change; use
    /// `wait_frames` and read `window_minimized` in `drive/status` to see it happen.
    WindowRestore {},
    /// Tell the game the primary window gained or lost focus, by writing `WindowFocused`.
    ///
    /// `Window::focused` is deliberately left unchanged: `bevy_winit` compares a changed
    /// `Window` with its cache and calls the real operating system `focus_window()` when
    /// `focused` becomes true, which would let the user's real keyboard into the game.
    Focus {
        /// True when the window gained focus, false when it lost it.
        focused: bool,
    },
    /// Really resize the primary window, so winit resizes the operating system window and the
    /// game gets genuine `WindowResized` events.
    Resize {
        /// Logical width. Finite, above 0, and at most 8192.
        width: f32,
        /// Logical height. Finite, above 0, and at most 8192.
        height: f32,
    },
    /// Report a file hovering over the primary window.
    FileHover {
        /// Path handed to the game unchanged. It need not exist. Must not be empty.
        path: String,
    },
    /// Report a file dropped on the primary window.
    FileDrop {
        /// Path handed to the game unchanged. It need not exist. Must not be empty.
        path: String,
    },
    /// Report that a hovering file left the primary window without being dropped.
    FileHoverCancel {},
    /// Report that the input method editor was enabled.
    ImeEnable {},
    /// Report composing text from the input method editor.
    ImePreedit {
        /// The text being composed.
        text: String,
        /// Cursor start and end as byte offsets into `text`, on character boundaries, with start
        /// at most end. Absent or `null` hides the cursor.
        #[serde(default)]
        cursor: Option<[usize; 2]>,
    },
    /// Report text the input method editor wants inserted.
    ImeCommit {
        /// The text to insert.
        text: String,
    },
    /// Report that the input method editor was disabled.
    ImeDisable {},
    /// Put text on the real operating system clipboard. The first one of a run first saves the
    /// user's text so `clipboard_restore` or exiting can put it back.
    ClipboardSet {
        /// The text to place.
        text: String,
    },
    /// Put the user's saved clipboard text back and forget it.
    ClipboardRestore {},
    /// Block or allow real keyboard and pointer input while the driver is in control.
    RealInput {
        /// True to block real input, false to let it through.
        blocked: bool,
    },
    /// Release every key and button the driver holds.
    ReleaseAll {},
    /// Exit the app: `AppExit::Success` (code 0), or `AppExit::error()` (code 1) when any command
    /// failed. A launch script that does not end with `quit` gets one when it loads, so `quit` is
    /// optional there.
    Quit {},
    /// Choose what a failure does from this command on, until another `on_failure` changes it.
    OnFailure {
        /// `stop` (the default mode) drops the queued commands that are not marked `always` after
        /// a failure; `continue` keeps running them.
        action: FailureMode,
    },
    /// Set `DriverSeed` to this value.
    SetSeed {
        /// The new seed.
        seed: u64,
    },
    /// Pause `Time<Virtual>`.
    TimePause {},
    /// Unpause `Time<Virtual>`.
    TimeResume {},
    /// Set the relative speed of `Time<Virtual>`.
    TimeSpeed {
        /// Speed multiplier. Must be finite and above 0.
        factor: f32,
    },
    /// Make every frame advance time by exactly this many milliseconds.
    TimeFixedStep {
        /// Milliseconds per frame. Must be finite and above 0.
        milliseconds: f64,
    },
    /// Return to automatic real-time updates and speed 1.0, without unpausing.
    TimeReal {},
    /// From a paused state, unpause, run exactly this many frames, and pause again.
    StepFrames {
        /// Frames to run. Must be at least 1.
        frames: u32,
    },
    /// Run the registered save hook with this path.
    SaveState {
        /// File path handed to the hook.
        path: String,
    },
    /// Run the registered load hook with this path.
    LoadState {
        /// File path handed to the hook.
        path: String,
    },
    /// Run a check the game registered with `add_check` in the frame after everything
    /// before it, and record whether it passed in `drive/status`.
    ///
    /// At most one comparison key may be given; with none, a returned null or false fails and any other value passes. Examples:
    /// `{"command":"expect","check":"player_hp","at_least":3}`,
    /// `{"command":"expect","check":"player_pos","equals":[14,3.25],"within":0.5}`,
    /// `{"command":"expect","check":"enemy_count","not_equals":0}`, and
    /// `{"command":"expect","check":"last_message","contains":"Bought"}`.
    Expect {
        /// Name the check was registered under.
        check: String,
        /// Input handed to the check; `null` when absent.
        #[serde(default)]
        arguments: Option<Value>,
        /// Value the check must return. Numbers compare by numeric value, everything else
        /// exactly. An explicit `null` expects null.
        #[serde(default, deserialize_with = "deserialize_present_value")]
        equals: Option<Value>,
        /// Value the check must not return, compared like `equals`. An explicit `null` is
        /// allowed.
        #[serde(default, deserialize_with = "deserialize_present_value")]
        not_equals: Option<Value>,
        /// The check must return text that contains this text, or a list with an item equal to
        /// this value (compared like `equals`). Text matches case-sensitively.
        #[serde(default, deserialize_with = "deserialize_present_value")]
        contains: Option<Value>,
        /// The check must return a number below this one.
        #[serde(default, deserialize_with = "deserialize_present_number")]
        less_than: Option<f64>,
        /// The check must return a number at or below this one.
        #[serde(default, deserialize_with = "deserialize_present_number")]
        at_most: Option<f64>,
        /// The check must return a number above this one.
        #[serde(default, deserialize_with = "deserialize_present_number")]
        greater_than: Option<f64>,
        /// The check must return a number at or above this one.
        #[serde(default, deserialize_with = "deserialize_present_number")]
        at_least: Option<f64>,
        /// With `equals`: the largest straight-line distance from it that still passes, for one
        /// number or a list of numbers. Finite and at least 0. Not valid without `equals`.
        #[serde(default, deserialize_with = "deserialize_present_number")]
        within: Option<f64>,
    },
    /// Wait until a check passes, running it once per frame, or until `timeout_seconds` of
    /// wall-clock time have passed. The check can be any registered check: one added with
    /// `add_check`, the `GameState` check `add_driver_state` registers, or a built-in
    /// resource or component check. Takes the same `arguments` and comparison keys as `expect`;
    /// with no comparison key, the wait ends once the check returns an Ok value other than null
    /// or false.
    /// An unknown check name fails at once; any other error keeps retrying until the timeout. A
    /// timeout records one failed check result and the script goes on.
    ///
    /// Examples: `{"command":"wait_until","check":"GameState","equals":"Playing","timeout_seconds":5}`
    /// and `{"command":"wait_until","check":"resource","arguments":{"type":"Volume","path":".0"},"at_least":0.5}`.
    WaitUntil {
        /// Name the check was registered under.
        check: String,
        /// Input handed to the check; `null` when absent.
        #[serde(default)]
        arguments: Option<Value>,
        /// Value the check must return, as for `expect`.
        #[serde(default, deserialize_with = "deserialize_present_value")]
        equals: Option<Value>,
        /// Value the check must not return, as for `expect`.
        #[serde(default, deserialize_with = "deserialize_present_value")]
        not_equals: Option<Value>,
        /// Text or list item the check must contain, as for `expect`.
        #[serde(default, deserialize_with = "deserialize_present_value")]
        contains: Option<Value>,
        /// The check must return a number below this one.
        #[serde(default, deserialize_with = "deserialize_present_number")]
        less_than: Option<f64>,
        /// The check must return a number at or below this one.
        #[serde(default, deserialize_with = "deserialize_present_number")]
        at_most: Option<f64>,
        /// The check must return a number above this one.
        #[serde(default, deserialize_with = "deserialize_present_number")]
        greater_than: Option<f64>,
        /// The check must return a number at or above this one.
        #[serde(default, deserialize_with = "deserialize_present_number")]
        at_least: Option<f64>,
        /// With `equals`: the largest distance from it that still passes, as for `expect`.
        #[serde(default, deserialize_with = "deserialize_present_number")]
        within: Option<f64>,
        /// Wall-clock seconds before giving up and recording a failed check. Above 0 and at most
        /// 3600; default 10.
        #[serde(default = "default_wait_until_timeout_seconds")]
        timeout_seconds: f32,
    },
    /// Write a note to the log and to the `notes` list of `drive/status`, in the frame after
    /// everything before it.
    ///
    /// A name in braces, such as `{player_position}`, is replaced by the value of the check with
    /// that name, read when the command runs. Only checks that take no arguments can be named.
    /// `{{` and `}}` write a literal brace. A name that no check has fails the command; a check
    /// that returns an error is written inline as `{name: error: <message>}` and the command
    /// still passes. Reading a check here never counts as an `expect`.
    ///
    /// Example: `{"command":"log","text":"player ended at {player_position}"}`.
    Log {
        /// The note, with check names in braces.
        text: String,
    },
    /// Run a check once, in the frame after everything before it, and record its value in the
    /// `value` of the command's entry in `results` and in the log. The command never passes or
    /// fails a check: it adds nothing to `checks` and never counts in `checks_failed`.
    ///
    /// Takes the same `check` and `arguments` as `expect`, with no comparison key. A name that no
    /// check has fails the command and counts in `reads_failed`; a check that exists but returns
    /// an error leaves the command Ok with no `value` and the problem in `message`.
    ///
    /// Example: `{"command":"read","check":"resource","arguments":{"type":"Score","path":".points"}}`.
    Read {
        /// Name the check was registered under.
        check: String,
        /// Input handed to the check; `null` when absent.
        #[serde(default)]
        arguments: Option<Value>,
    },
    /// Call a Bevy Remote Protocol method in the running game, as the HTTP transport would, in
    /// the frame after everything before it. Failures land in `errors` and count in
    /// `remote_calls_failed` of `drive/status`.
    Remote {
        /// Method name, such as `world.mutate_resources`. Must not be empty or start with
        /// `drive/`.
        method: String,
        /// Parameters handed to the method. Absent or `null` means none, as over HTTP.
        #[serde(default, rename = "params")]
        parameters: Option<Value>,
    },
}

// Plain `Option<Value>` turns a present `null` into `None`; a present field must stay `Some`.
fn deserialize_present_value<'de, DeserializerType>(
    deserializer: DeserializerType,
) -> Result<Option<Value>, DeserializerType::Error>
where
    DeserializerType: serde::Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

// A present `null` or non-number must be an error, not silently the same as an absent key.
fn deserialize_present_number<'de, DeserializerType>(
    deserializer: DeserializerType,
) -> Result<Option<f64>, DeserializerType::Error>
where
    DeserializerType: serde::Deserializer<'de>,
{
    f64::deserialize(deserializer).map(Some)
}

/// Why a command could not be parsed.
#[derive(Debug)]
pub enum CommandParseError {
    /// The JSON was malformed or did not match any command.
    Json(serde_json::Error),
    /// The JSON matched a command but its values are not usable.
    Invalid(String),
    /// A command gave both an `at` target and `x` or `y`.
    ConflictingPosition {
        /// Name of the command.
        command: &'static str,
    },
}

impl fmt::Display for CommandParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(source) => write!(formatter, "{source}"),
            Self::Invalid(problem) => write!(formatter, "{problem}"),
            Self::ConflictingPosition { command } => write!(
                formatter,
                "{command} takes either `at` or x and y, not both"
            ),
        }
    }
}

impl std::error::Error for CommandParseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Json(source) => Some(source),
            Self::Invalid(_) | Self::ConflictingPosition { .. } => None,
        }
    }
}

fn window_size_problem(width: f32, height: f32) -> Option<String> {
    let usable = |size: f32| size > 0.0 && size <= MAXIMUM_WINDOW_SIZE;
    (!usable(width) || !usable(height)).then(|| {
        format!(
            "resize width and height must be finite numbers above 0 and at most \
             {MAXIMUM_WINDOW_SIZE}, got {width} by {height}"
        )
    })
}

fn screenshot_region_problem(
    path: &str,
    region: Option<&RegionSource>,
    padding: f32,
) -> Option<String> {
    if !padding.is_finite() || padding < 0.0 {
        return Some(format!(
            "screenshot {path}: padding must be a finite number of at least 0, got {padding}"
        ));
    }
    let Some(RegionSource::Pixels([x, y, width, height])) = region else {
        return None;
    };
    if ![x, y, width, height]
        .iter()
        .all(|number| number.is_finite())
    {
        return Some(format!(
            "screenshot {path}: region numbers must be finite, got [{x}, {y}, {width}, {height}]"
        ));
    }
    (*width <= 0.0 || *height <= 0.0).then(|| {
        format!(
            "screenshot {path}: region width and height must be above 0, got [{x}, {y}, {width}, \
             {height}]"
        )
    })
}

/// The names a command refers to that the game must have registered.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ReferencedNames {
    /// Check names, from `expect`, `wait_until`, and `log` placeholders.
    pub checks: Vec<String>,
    /// Target kinds (the `target` key), from every position or region the command names.
    pub targets: Vec<String>,
}

/// One piece of a `log` text: plain text, or the name of a check to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LogPiece {
    /// Text written as it is, with `{{` and `}}` already turned into single braces.
    Literal(String),
    /// The name of a check whose value replaces the braces.
    Placeholder(String),
}

/// Splits a `log` text into literal text and check names.
///
/// # Errors
///
/// Returns a message when a `{` is never closed, a `}` stands alone, or the braces hold something
/// other than one check name.
pub(crate) fn parse_log_template(text: &str) -> Result<Vec<LogPiece>, String> {
    let mut pieces = Vec::new();
    let mut literal = String::new();
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '{' if characters.peek() == Some(&'{') => {
                characters.next();
                literal.push('{');
            }
            '}' if characters.peek() == Some(&'}') => {
                characters.next();
                literal.push('}');
            }
            '}' => {
                return Err(
                    "log: a lone \"}\" has no matching \"{\"; write \"}}\" for a literal brace"
                        .to_owned(),
                );
            }
            '{' => {
                let mut name = String::new();
                loop {
                    match characters.next() {
                        Some('}') => break,
                        Some(inner) => name.push(inner),
                        None => {
                            return Err(format!(
                                "log: \"{{{name}\" is never closed; write \"{{{{\" for a literal \
                                 brace"
                            ));
                        }
                    }
                }
                if name.is_empty()
                    || name
                        .chars()
                        .any(|inner| inner.is_whitespace() || "{(),".contains(inner))
                {
                    return Err(format!(
                        "log: braces hold one check name and nothing else, got \"{{{name}}}\""
                    ));
                }
                if !literal.is_empty() {
                    pieces.push(LogPiece::Literal(std::mem::take(&mut literal)));
                }
                pieces.push(LogPiece::Placeholder(name));
            }
            other => literal.push(other),
        }
    }
    if !literal.is_empty() {
        pieces.push(LogPiece::Literal(literal));
    }
    Ok(pieces)
}

fn remote_method_problem(method: &str) -> Option<String> {
    if method.trim().is_empty() {
        return Some("remote method must not be empty".to_owned());
    }
    method.starts_with(RESERVED_PREFIX).then(|| {
        format!(
            "remote: method \"{method}\" is reserved for the driver and cannot be called from a \
             command"
        )
    })
}

fn preedit_cursor_problem(text: &str, [start, end]: [usize; 2]) -> Option<String> {
    if start > end || end > text.len() {
        return Some(format!(
            "ime_preedit cursor must satisfy start <= end <= {} (the text's length in bytes), \
             got [{start}, {end}]",
            text.len()
        ));
    }
    (!text.is_char_boundary(start) || !text.is_char_boundary(end))
        .then(|| "ime_preedit cursor offsets must fall on character boundaries".to_owned())
}

fn optional_coordinates(x: Option<f32>, y: Option<f32>) -> Vec<(&'static str, Vec<f32>)> {
    vec![
        ("x", x.into_iter().collect()),
        ("y", y.into_iter().collect()),
    ]
}

fn drag_fields(
    from: &PointerPosition,
    to: Option<&PointerPosition>,
    by: Option<LogicalPoint>,
) -> Vec<(&'static str, Vec<f32>)> {
    let pixels = |position: Option<&PointerPosition>| match position {
        Some(PointerPosition::Pixels(point)) => point.to_vec(),
        _ => Vec::new(),
    };
    vec![
        ("from", pixels(Some(from))),
        ("to", pixels(to)),
        ("by", by.map(|point| point.to_vec()).unwrap_or_default()),
    ]
}

// What `command` needs to say where it points: `at`, or both `x` and `y`. `optional` commands
// may also give neither.
fn pointer_position_problem(
    command: &'static str,
    x: Option<f32>,
    y: Option<f32>,
    has_target: bool,
    optional: bool,
) -> Option<CommandParseError> {
    match (x, y, has_target) {
        (Some(_), Some(_), false) | (None, None, true) => None,
        (None, None, false) if optional => None,
        (_, _, true) => Some(CommandParseError::ConflictingPosition { command }),
        _ if optional => Some(CommandParseError::Invalid(format!(
            "{command} needs `at`, both x and y, or neither"
        ))),
        _ => Some(CommandParseError::Invalid(format!(
            "{command} needs `at`, or both x and y"
        ))),
    }
}

fn resolve_pointer<ErrorType>(
    at: Option<DriverTarget>,
    x: Option<f32>,
    y: Option<f32>,
    resolve: &mut impl FnMut(&DriverTarget) -> Result<Vec2, ErrorType>,
) -> Result<(Option<f32>, Option<f32>), ErrorType> {
    match at {
        Some(target) => {
            let position = resolve(&target)?;
            Ok((Some(position.x), Some(position.y)))
        }
        None => Ok((x, y)),
    }
}

fn resolve_end<ErrorType>(
    end: PointerPosition,
    resolve: &mut impl FnMut(&DriverTarget) -> Result<Vec2, ErrorType>,
) -> Result<PointerPosition, ErrorType> {
    match end {
        PointerPosition::Target(target) => {
            resolve(&target).map(|position| PointerPosition::Pixels(position.to_array()))
        }
        pixels @ PointerPosition::Pixels(_) => Ok(pixels),
    }
}

impl DriverCommand {
    /// True when the command still names a game-defined target instead of pixels.
    #[must_use]
    pub fn has_targets(&self) -> bool {
        match self {
            Self::MouseMove { at, .. } | Self::Click { at, .. } | Self::Touch { at, .. } => {
                at.is_some()
            }
            Self::Drag { from, to, .. } | Self::TouchDrag { from, to, .. } => {
                matches!(from, PointerPosition::Target(_))
                    || matches!(to, Some(PointerPosition::Target(_)))
            }
            Self::Screenshot { region, .. } => matches!(region, Some(RegionSource::Target(_))),
            Self::SameFrame { steps } => steps.iter().any(Self::has_targets),
            _ => false,
        }
    }

    /// True for the commands a `same_frame` group may hold: the ones that send one input in one
    /// frame.
    fn is_single_frame_input(&self) -> bool {
        matches!(
            self,
            Self::KeyDown { .. }
                | Self::KeyUp { .. }
                | Self::MouseMove { .. }
                | Self::MouseDown { .. }
                | Self::MouseUp { .. }
                | Self::Scroll { .. }
                | Self::Touch { .. }
        )
    }

    // Names the commands a `same_frame` group is most likely to be given by mistake.
    fn same_frame_step_name(&self) -> &'static str {
        match self {
            Self::SameFrame { .. } => "same_frame",
            Self::KeyTap { .. } => "key_tap",
            Self::TypeText { .. } => "type_text",
            Self::Click { .. } => "click",
            Self::Drag { .. } => "drag",
            Self::TouchDrag { .. } => "touch_drag",
            Self::Screenshot { .. } => "screenshot",
            Self::WaitFrames { .. } => "wait_frames",
            Self::WaitSeconds { .. } => "wait_seconds",
            Self::WaitUntilDrawn { .. } => "wait_until_drawn",
            Self::WaitUntil { .. } => "wait_until",
            Self::Expect { .. } => "expect",
            Self::SetSeed { .. } => "set_seed",
            Self::SaveState { .. } => "save_state",
            Self::LoadState { .. } => "load_state",
            Self::TimePause {} => "time_pause",
            Self::TimeResume {} => "time_resume",
            Self::TimeSpeed { .. } => "time_speed",
            Self::TimeFixedStep { .. } => "time_fixed_step",
            Self::TimeReal {} => "time_real",
            Self::StepFrames { .. } => "step_frames",
            _ => "a command that is not single-frame input",
        }
    }

    /// Why a `same_frame` group cannot run: it has no steps, or holds a step that is not
    /// single-frame input. Parsing refuses these; a command built in Rust skips parsing, so
    /// expanding checks again.
    pub(crate) fn same_frame_problem(&self) -> Option<String> {
        let Self::SameFrame { steps } = self else {
            return None;
        };
        if steps.is_empty() {
            return Some("same_frame needs at least one step in \"steps\"".to_owned());
        }
        steps
            .iter()
            .enumerate()
            .find(|(_, step)| !step.is_single_frame_input())
            .map(|(index, step)| {
                format!(
                    "same_frame step {} is {}, which cannot share one frame; a group may hold \
                     only {SAME_FRAME_STEP_NAMES}",
                    index + 1,
                    step.same_frame_step_name()
                )
            })
    }

    // The value rules of each step, such as a missing `y`, read as if the step stood alone.
    fn same_frame_step_value_problem(&self) -> Option<String> {
        let Self::SameFrame { steps } = self else {
            return None;
        };
        steps.iter().enumerate().find_map(|(index, step)| {
            step.clone()
                .validate()
                .err()
                .map(|problem| format!("same_frame step {}: {problem}", index + 1))
        })
    }

    /// The check names and target kinds the command refers to, in reading order. A `log` text
    /// that does not parse adds nothing here, because the command reports that itself when it
    /// runs.
    pub(crate) fn referenced_names(&self) -> ReferencedNames {
        let mut names = ReferencedNames::default();
        if let Self::SameFrame { steps } = self {
            for step in steps {
                let nested = step.referenced_names();
                names.targets.extend(nested.targets);
                names.checks.extend(nested.checks);
            }
            return names;
        }
        let mut add_target = |target: &DriverTarget| names.targets.push(target.target.clone());
        match self {
            Self::MouseMove { at, .. } | Self::Click { at, .. } | Self::Touch { at, .. } => {
                at.iter().for_each(&mut add_target);
            }
            Self::Drag { from, to, .. } | Self::TouchDrag { from, to, .. } => {
                for position in std::iter::once(from).chain(to.as_ref()) {
                    if let PointerPosition::Target(target) = position {
                        add_target(target);
                    }
                }
            }
            Self::Screenshot {
                region: Some(RegionSource::Target(target)),
                ..
            } => add_target(target),
            Self::Expect { check, .. }
            | Self::WaitUntil { check, .. }
            | Self::Read { check, .. } => {
                names.checks.push(check.clone());
            }
            Self::Log { text } => {
                for piece in parse_log_template(text).unwrap_or_default() {
                    if let LogPiece::Placeholder(name) = piece {
                        names.checks.push(name);
                    }
                }
            }
            _ => {}
        }
        names
    }

    /// True for the commands that wait (`wait_frames`, `wait_seconds`, `wait_until_drawn`, and
    /// `wait_until`), whose console line shows how long they took.
    pub(crate) fn is_wait(&self) -> bool {
        matches!(
            self,
            Self::WaitFrames { .. }
                | Self::WaitSeconds { .. }
                | Self::WaitUntilDrawn { .. }
                | Self::WaitUntil { .. }
        )
    }

    /// The command's name as written in scripts, for messages.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::MouseMove { .. } => "mouse_move",
            Self::Click { .. } => "click",
            Self::Drag { .. } => "drag",
            Self::Touch { .. } => "touch",
            Self::TouchDrag { .. } => "touch_drag",
            Self::SameFrame { .. } => "same_frame",
            Self::Screenshot { .. } => "screenshot",
            _ => "command",
        }
    }

    /// Replaces every target with the pixel position `resolve` returns for it, in reading order
    /// (`from` before `to`), and stops at the first error.
    ///
    /// # Errors
    ///
    /// Returns the first error `resolve` returns.
    pub fn resolve_targets<ErrorType>(
        self,
        mut resolve: impl FnMut(&DriverTarget) -> Result<Vec2, ErrorType>,
    ) -> Result<Self, ErrorType> {
        self.resolve_targets_dynamic(&mut resolve)
    }

    // A `same_frame` group resolves its steps through this same function. Taking a trait object
    // keeps that recursion from instantiating a new generic type at every level.
    fn resolve_targets_dynamic<ErrorType>(
        self,
        mut resolve: &mut dyn FnMut(&DriverTarget) -> Result<Vec2, ErrorType>,
    ) -> Result<Self, ErrorType> {
        Ok(match self {
            Self::MouseMove { x, y, at } => {
                let (x, y) = resolve_pointer(at, x, y, &mut resolve)?;
                Self::MouseMove { x, y, at: None }
            }
            Self::Click { button, x, y, at } => {
                let (x, y) = resolve_pointer(at, x, y, &mut resolve)?;
                Self::Click {
                    button,
                    x,
                    y,
                    at: None,
                }
            }
            Self::Touch {
                phase,
                x,
                y,
                at,
                id,
            } => {
                let (x, y) = resolve_pointer(at, x, y, &mut resolve)?;
                Self::Touch {
                    phase,
                    x,
                    y,
                    at: None,
                    id,
                }
            }
            Self::Drag {
                from,
                to,
                by,
                button,
                frames,
            } => Self::Drag {
                from: resolve_end(from, &mut resolve)?,
                to: to.map(|end| resolve_end(end, &mut resolve)).transpose()?,
                by,
                button,
                frames,
            },
            Self::TouchDrag {
                from,
                to,
                by,
                id,
                frames,
            } => Self::TouchDrag {
                from: resolve_end(from, &mut resolve)?,
                to: to.map(|end| resolve_end(end, &mut resolve)).transpose()?,
                by,
                id,
                frames,
            },
            Self::SameFrame { steps } => Self::SameFrame {
                steps: steps
                    .into_iter()
                    .map(|step| step.resolve_targets_dynamic(&mut *resolve))
                    .collect::<Result<_, _>>()?,
            },
            other => other,
        })
    }

    fn position_problem(&self) -> Option<CommandParseError> {
        match self {
            Self::MouseMove { x, y, at } => {
                pointer_position_problem("mouse_move", *x, *y, at.is_some(), false)
            }
            Self::Touch { x, y, at, .. } => {
                pointer_position_problem("touch", *x, *y, at.is_some(), false)
            }
            Self::Click { x, y, at, .. } => {
                pointer_position_problem("click", *x, *y, at.is_some(), true)
            }
            _ => None,
        }
    }

    // A value too large for f32 parses as infinity, which no pointer or gesture can use.
    fn finite_number_problem(&self) -> Option<String> {
        let (command, fields): (&str, Vec<(&str, Vec<f32>)>) = match self {
            Self::MouseMove { x, y, .. } => ("mouse_move", optional_coordinates(*x, *y)),
            Self::Click { x, y, .. } => ("click", optional_coordinates(*x, *y)),
            Self::Touch { x, y, .. } => ("touch", optional_coordinates(*x, *y)),
            Self::Scroll { x, y, .. } => ("scroll", vec![("x", vec![*x]), ("y", vec![*y])]),
            Self::Pan { x, y } => ("pan", vec![("x", vec![*x]), ("y", vec![*y])]),
            Self::Pinch { delta } => ("pinch", vec![("delta", vec![*delta])]),
            Self::Rotate { delta } => ("rotate", vec![("delta", vec![*delta])]),
            Self::Drag { from, to, by, .. } => ("drag", drag_fields(from, to.as_ref(), *by)),
            Self::TouchDrag { from, to, by, .. } => {
                ("touch_drag", drag_fields(from, to.as_ref(), *by))
            }
            _ => return None,
        };
        fields
            .into_iter()
            .find(|(_, values)| values.iter().any(|value| !value.is_finite()))
            .map(|(field, _)| format!("{command} {field} must be a finite number"))
    }

    fn validate(self) -> Result<Self, CommandParseError> {
        if let Some(problem) = self.frame_cap_problem() {
            return Err(CommandParseError::Invalid(problem));
        }
        if let Some(problem) = self.position_problem() {
            return Err(problem);
        }
        if let Some(problem) = self.finite_number_problem() {
            return Err(CommandParseError::Invalid(problem));
        }
        if let Some(problem) = self.argument_problem() {
            return Err(CommandParseError::Invalid(problem));
        }
        let problem = match &self {
            Self::KeyTap { hold_frames: 0, .. } => Some("key_tap hold_frames must be at least 1"),
            Self::Drag { frames: 0, .. } | Self::TouchDrag { frames: 0, .. } => {
                Some("drag frames must be at least 1")
            }
            Self::WaitSeconds { seconds }
                if !(0.0..=MAXIMUM_WAIT_UNTIL_TIMEOUT_SECONDS).contains(seconds) =>
            {
                Some("wait_seconds seconds must be a finite number from 0 to 3600")
            }
            Self::WaitUntilDrawn {
                timeout_seconds, ..
            } if !(*timeout_seconds > 0.0 && *timeout_seconds <= MAXIMUM_DRAWN_TIMEOUT_SECONDS) => {
                Some("wait_until_drawn timeout_seconds must be above 0 and at most 3600")
            }
            Self::WaitUntilDrawn { settle_frames, .. }
                if !(1..=MAXIMUM_DRAWN_SETTLE_FRAMES).contains(settle_frames) =>
            {
                Some("wait_until_drawn settle_frames must be from 1 to 600")
            }
            Self::WaitUntil {
                timeout_seconds, ..
            } if !(*timeout_seconds > 0.0
                && *timeout_seconds <= MAXIMUM_WAIT_UNTIL_TIMEOUT_SECONDS) =>
            {
                Some("wait_until timeout_seconds must be above 0 and at most 3600")
            }
            Self::TimeSpeed { factor }
                if !factor.is_finite() || *factor <= 0.0 || *factor > MAXIMUM_SPEED_FACTOR =>
            {
                Some("time_speed factor must be a finite number above 0 and at most 1000")
            }
            Self::TimeFixedStep { milliseconds }
                if !milliseconds.is_finite()
                    || *milliseconds <= 0.0
                    || *milliseconds > MAXIMUM_FIXED_STEP_MILLISECONDS =>
            {
                Some(
                    "time_fixed_step milliseconds must be a finite number above 0 and at most 10000",
                )
            }
            Self::StepFrames { frames: 0 } => Some("step_frames frames must be at least 1"),
            Self::GamepadSetButton { value, .. } if !(0.0..=1.0).contains(value) => {
                Some("gamepad_button value must be a number from 0.0 to 1.0")
            }
            Self::GamepadSetAxis { value, .. } if !(-1.0..=1.0).contains(value) => {
                Some("gamepad_axis value must be a number from -1.0 to 1.0")
            }
            _ => None,
        };
        match problem {
            Some(message) => Err(CommandParseError::Invalid(message.to_owned())),
            None => Ok(self),
        }
    }

    /// The comparison an `expect` or `wait_until` command asks for: none when it gives no
    /// comparison key, and none for every other command.
    ///
    /// # Errors
    ///
    /// Returns the message of [`ComparisonKeys::comparison`] when the keys conflict or `within`
    /// is unusable. Parsing already rejects these, so only a hand-built command can fail here.
    pub fn expect_comparison(&self) -> Result<Option<Comparison>, String> {
        match self {
            Self::Expect {
                equals,
                not_equals,
                contains,
                less_than,
                at_most,
                greater_than,
                at_least,
                within,
                ..
            }
            | Self::WaitUntil {
                equals,
                not_equals,
                contains,
                less_than,
                at_most,
                greater_than,
                at_least,
                within,
                ..
            } => ComparisonKeys {
                equals: equals.clone(),
                not_equals: not_equals.clone(),
                contains: contains.clone(),
                less_than: *less_than,
                at_most: *at_most,
                greater_than: *greater_than,
                at_least: *at_least,
                within: *within,
            }
            .comparison(),
            _ => Ok(None),
        }
    }

    fn argument_problem(&self) -> Option<String> {
        match self {
            Self::Resize { width, height } => window_size_problem(*width, *height),
            Self::FileHover { path } | Self::FileDrop { path } if path.is_empty() => {
                Some("file_hover and file_drop path must not be empty".to_owned())
            }
            Self::ImePreedit {
                text,
                cursor: Some(cursor),
            } => preedit_cursor_problem(text, *cursor),
            Self::Remote { method, .. } => remote_method_problem(method),
            Self::Screenshot {
                path,
                region,
                padding,
            } => screenshot_region_problem(path, region.as_ref(), *padding),
            Self::Expect { .. } | Self::WaitUntil { .. } => self.expect_comparison().err(),
            Self::Drag { .. } | Self::TouchDrag { .. } => self.drag_end_problem(),
            Self::SameFrame { .. } => self
                .same_frame_problem()
                .or_else(|| self.same_frame_step_value_problem()),
            Self::Log { text } => parse_log_template(text).err(),
            _ => None,
        }
    }

    /// Why a `drag` or `touch_drag` has no usable end point: it gives both `to` and `by`, or
    /// neither. Parsing refuses these; a command built in Rust skips parsing, so queueing checks
    /// again.
    pub(crate) fn drag_end_problem(&self) -> Option<String> {
        let (Self::Drag { to, by, .. } | Self::TouchDrag { to, by, .. }) = self else {
            return None;
        };
        let name = self.name();
        match (to.is_some(), by.is_some()) {
            (true, true) => Some(format!("{name} has both \"to\" and \"by\"; remove one")),
            (false, false) => Some(format!(
                "{name} needs a \"to\" ([x, y] or a target) or a \"by\" ([dx, dy])"
            )),
            _ => None,
        }
    }

    // A frame count expands into that many queued steps, so an unbounded one could exhaust memory.
    fn frame_cap_problem(&self) -> Option<String> {
        let (name, frames) = match self {
            Self::KeyTap { hold_frames, .. } => ("key_tap hold_frames", *hold_frames),
            Self::Drag { frames, .. } => ("drag frames", *frames),
            Self::TouchDrag { frames, .. } => ("touch_drag frames", *frames),
            Self::StepFrames { frames } => ("step_frames frames", *frames),
            Self::WaitFrames { frames } => ("wait_frames frames", *frames),
            _ => return None,
        };
        (frames > MAXIMUM_COMMAND_FRAMES)
            .then(|| format!("{name} must be at most {MAXIMUM_COMMAND_FRAMES}, got {frames}"))
    }
}

/// Parses one command from JSON text.
///
/// # Errors
///
/// Returns [`CommandParseError`] for malformed JSON, an unknown `command`, an unknown field, a
/// missing field, or an unusable value.
pub fn parse_command_text(text: &str) -> Result<DriverCommand, CommandParseError> {
    serde_json::from_str::<DriverCommand>(text)
        .map_err(|source| {
            explain_failure(serde_json::from_str::<Value>(text).ok().as_ref(), source)
        })?
        .validate()
}

// An unknown key, button, axis, phase, or unit name gets a short message with a suggestion in
// place of serde's list of every name. Any other failure keeps serde's message.
fn explain_failure(command_value: Option<&Value>, source: serde_json::Error) -> CommandParseError {
    command_value
        .and_then(suggest::json_name_problem)
        .map_or(CommandParseError::Json(source), CommandParseError::Invalid)
}

/// Parses one command from an already decoded JSON value.
///
/// # Errors
///
/// Returns [`CommandParseError`] under the same conditions as [`parse_command_text`].
pub fn parse_command_value(value: Value) -> Result<DriverCommand, CommandParseError> {
    DriverCommand::deserialize(&value)
        .map_err(|source| explain_failure(Some(&value), source))?
        .validate()
}

/// A parsed command and whether it was marked `always`.
///
/// `always` is not part of [`DriverCommand`]: it belongs to the line or item that holds the
/// command.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ParsedCommand {
    /// The command.
    pub command: DriverCommand,
    /// True when the command still runs after a failure that stops the queue.
    pub always: bool,
}

/// Parses one command from JSON text, accepting the top-level key `"always": true`.
///
/// # Errors
///
/// Returns [`CommandParseError`] under the same conditions as [`parse_command_text`], and when
/// `always` is not `true` or `false`.
pub(crate) fn parse_marked_command_text(text: &str) -> Result<ParsedCommand, CommandParseError> {
    match serde_json::from_str::<Value>(text) {
        Ok(value) if value.get(ALWAYS_KEY).is_some() => parse_marked_command_value(value),
        // Malformed JSON and unmarked commands keep the error messages of `parse_command_text`.
        _ => parse_command_text(text).map(|command| ParsedCommand {
            command,
            always: false,
        }),
    }
}

/// Parses one command from a decoded JSON value, accepting the top-level key `"always": true`.
///
/// # Errors
///
/// Returns [`CommandParseError`] under the same conditions as [`parse_command_value`], and when
/// `always` is not `true` or `false`.
pub(crate) fn parse_marked_command_value(
    mut value: Value,
) -> Result<ParsedCommand, CommandParseError> {
    let always = match value
        .as_object_mut()
        .and_then(|fields| fields.remove(ALWAYS_KEY))
    {
        None => false,
        Some(Value::Bool(flag)) => flag,
        Some(other) => {
            return Err(CommandParseError::Invalid(format!(
                "always must be true or false, got {other}"
            )));
        }
    };
    parse_command_value(value).map(|command| ParsedCommand { command, always })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> DriverCommand {
        parse_command_text(text).expect("command should parse")
    }

    fn literal(text: &str) -> LogPiece {
        LogPiece::Literal(text.to_owned())
    }

    fn placeholder(name: &str) -> LogPiece {
        LogPiece::Placeholder(name.to_owned())
    }

    #[test]
    fn a_log_text_without_braces_is_one_literal() {
        assert_eq!(parse_log_template("hello"), Ok(vec![literal("hello")]));
        assert_eq!(parse_log_template(""), Ok(vec![]));
    }

    #[test]
    fn a_log_text_splits_around_each_placeholder() {
        assert_eq!(
            parse_log_template("at {position}"),
            Ok(vec![literal("at "), placeholder("position")])
        );
        assert_eq!(
            parse_log_template("{a} and {b}!"),
            Ok(vec![
                placeholder("a"),
                literal(" and "),
                placeholder("b"),
                literal("!")
            ])
        );
    }

    #[test]
    fn doubled_braces_write_single_literal_braces() {
        assert_eq!(
            parse_log_template("literal {{braces}} {name}"),
            Ok(vec![literal("literal {braces} "), placeholder("name")])
        );
    }

    #[test]
    fn an_unclosed_or_stray_brace_is_a_parse_error() {
        for text in ["oops {name", "oops name}", "{", "}"] {
            let problem = parse_log_template(text).expect_err(text);
            assert!(problem.starts_with("log: "), "{problem}");
        }
        assert!(parse_command_text(r#"{"command":"log","text":"{open"}"#).is_err());
    }

    #[test]
    fn braces_hold_one_check_name_and_nothing_else() {
        for text in ["{}", "{a b}", "{count(kind=Sword)}", "{a, b}"] {
            assert!(parse_log_template(text).is_err(), "{text}");
        }
    }

    #[test]
    fn parses_a_log_command() {
        assert_eq!(
            parse(r#"{"command":"log","text":"hp {player_hp}"}"#),
            DriverCommand::Log {
                text: "hp {player_hp}".to_owned()
            }
        );
        assert!(parse_command_text(r#"{"command":"log"}"#).is_err());
    }

    #[test]
    fn parses_a_read_command() {
        assert_eq!(
            parse(r#"{"command":"read","check":"GameState"}"#),
            DriverCommand::Read {
                check: "GameState".to_owned(),
                arguments: None
            }
        );
        assert_eq!(
            parse(r#"{"command":"read","check":"resource","arguments":{"type":"Score"}}"#),
            DriverCommand::Read {
                check: "resource".to_owned(),
                arguments: Some(serde_json::json!({"type": "Score"}))
            }
        );
        assert!(parse_command_text(r#"{"command":"read"}"#).is_err());
        assert!(parse_command_text(r#"{"command":"read","check":"a","equals":1}"#).is_err());
        let names = parse(r#"{"command":"read","check":"GameState"}"#).referenced_names();
        assert_eq!(names.checks, vec!["GameState".to_owned()]);
    }

    fn problem(text: &str) -> String {
        parse_command_text(text)
            .expect_err("the command should not parse")
            .to_string()
    }

    #[test]
    fn an_unknown_enum_name_gets_a_short_message_with_a_suggestion() {
        assert_eq!(
            problem(r#"{"command":"key_tap","key":"I"}"#),
            "key_tap field \"key\": unknown key \"I\"; did you mean \"KeyI\"?"
        );
        assert_eq!(
            problem(r#"{"command":"mouse_down","button":"Lft"}"#),
            "mouse_down field \"button\": unknown mouse button \"Lft\"; did you mean \"Left\"?"
        );
        assert_eq!(
            problem(r#"{"command":"gamepad_button","gamepad":0,"button":"DPadUp","value":1}"#),
            "gamepad_button field \"button\": unknown gamepad button \"DPadUp\"; did you mean \
             \"d_pad_up\"?"
        );
        assert_eq!(
            problem(r#"{"command":"gamepad_axis","gamepad":0,"axis":"LeftStickX","value":1}"#),
            "gamepad_axis field \"axis\": unknown gamepad axis \"LeftStickX\"; did you mean \
             \"left_stick_x\"?"
        );
        assert_eq!(
            problem(r#"{"command":"touch","phase":"Started","x":1,"y":2}"#),
            "touch field \"phase\": unknown touch phase \"Started\"; did you mean \"started\"?"
        );
        assert_eq!(
            problem(r#"{"command":"scroll","unit":"pixels"}"#),
            "scroll field \"unit\": unknown scroll unit \"pixels\"; did you mean \"pixel\"?"
        );
        assert_eq!(
            problem(r#"{"command":"key_up","key":"Zzzzzz"}"#),
            "key_up field \"key\": unknown key \"Zzzzzz\"; see KeyCode in the Bevy docs for the \
             names"
        );
    }

    #[test]
    fn an_unknown_enum_name_in_a_decoded_value_gets_the_same_message() {
        let error = parse_command_value(serde_json::json!({"command": "key_down", "key": "up"}))
            .expect_err("the key should be unknown")
            .to_string();
        assert_eq!(
            error,
            "key_down field \"key\": unknown key \"up\"; did you mean \"ArrowUp\"?"
        );
    }

    #[test]
    fn other_failures_keep_serdes_message() {
        assert!(matches!(
            parse_command_text(r#"{"command":"key_tap"}"#),
            Err(CommandParseError::Json(_))
        ));
    }

    #[test]
    fn parses_keyboard_commands_with_defaults() {
        assert_eq!(
            parse(r#"{"command":"key_down","key":"KeyA"}"#),
            DriverCommand::KeyDown {
                key: KeyCode::KeyA,
                text: None
            }
        );
        assert_eq!(
            parse(r#"{"command":"key_up","key":"Space"}"#),
            DriverCommand::KeyUp {
                key: KeyCode::Space
            }
        );
        assert_eq!(
            parse(r#"{"command":"key_tap","key":"Enter"}"#),
            DriverCommand::KeyTap {
                key: KeyCode::Enter,
                text: None,
                hold_frames: 1
            }
        );
        assert_eq!(
            parse(r#"{"command":"key_tap","key":"KeyB","text":"b","hold_frames":3}"#),
            DriverCommand::KeyTap {
                key: KeyCode::KeyB,
                text: Some("b".to_owned()),
                hold_frames: 3
            }
        );
        assert_eq!(
            parse(r#"{"command":"type_text","text":"hi"}"#),
            DriverCommand::TypeText {
                text: "hi".to_owned()
            }
        );
    }

    #[test]
    fn parses_mouse_commands_with_defaults() {
        assert_eq!(
            parse(r#"{"command":"mouse_move","x":1.5,"y":2}"#),
            DriverCommand::MouseMove {
                x: Some(1.5),
                y: Some(2.0),
                at: None
            }
        );
        assert_eq!(
            parse(r#"{"command":"mouse_down"}"#),
            DriverCommand::MouseDown {
                button: MouseButton::Left
            }
        );
        assert_eq!(
            parse(r#"{"command":"mouse_up","button":"Right"}"#),
            DriverCommand::MouseUp {
                button: MouseButton::Right
            }
        );
        assert_eq!(
            parse(r#"{"command":"click","x":10,"y":20,"button":"Middle"}"#),
            DriverCommand::Click {
                button: MouseButton::Middle,
                x: Some(10.0),
                y: Some(20.0),
                at: None
            }
        );
        assert_eq!(
            parse(r#"{"command":"drag","from":[1,2],"to":[3,4]}"#),
            DriverCommand::Drag {
                from: PointerPosition::Pixels([1.0, 2.0]),
                to: Some(PointerPosition::Pixels([3.0, 4.0])),
                by: None,
                button: MouseButton::Left,
                frames: 10
            }
        );
    }

    #[test]
    fn parses_screenshot_regions_and_padding() {
        let DriverCommand::Screenshot {
            region: Some(RegionSource::Target(target)),
            padding,
            ..
        } = parse(r#"{"command":"screenshot","path":"a.png","region":"Panel","padding":8}"#)
        else {
            unreachable!("a screenshot with a Name region");
        };
        assert_eq!(target.target, NAME_TARGET);
        assert_eq!(target.arguments["name"], "Panel");
        assert_eq!(padding, 8.0);
        assert_eq!(
            parse(r#"{"command":"screenshot","path":"a.png","region":[0,1,320,120]}"#),
            DriverCommand::Screenshot {
                path: "a.png".to_owned(),
                region: Some(RegionSource::Pixels([0.0, 1.0, 320.0, 120.0])),
                padding: 0.0,
            }
        );
        let from_object = parse(
            r#"{"command":"screenshot","path":"a.png","region":{"target":"name","name":"P"}}"#,
        );
        let from_string = parse(r#"{"command":"screenshot","path":"a.png","region":"P"}"#);
        assert_eq!(from_object, from_string);
        assert!(from_string.has_targets());
    }

    #[test]
    fn unusable_screenshot_regions_and_padding_are_refused() {
        for (text, expected) in [
            (
                r#"{"command":"screenshot","path":"a.png","region":[0,0,0,10]}"#,
                "region width and height must be above 0",
            ),
            (
                r#"{"command":"screenshot","path":"a.png","region":[0,0,10]}"#,
                "[x, y, width, height]",
            ),
            (
                r#"{"command":"screenshot","path":"a.png","region":5}"#,
                "a region must be",
            ),
            (
                r#"{"command":"screenshot","path":"a.png","padding":-1}"#,
                "padding must be a finite number of at least 0",
            ),
        ] {
            let problem = parse_command_text(text).expect_err("the command is unusable");
            assert!(problem.to_string().contains(expected), "{text}: {problem}");
        }
    }

    #[test]
    fn parses_a_same_frame_group() {
        let command = parse(
            r#"{"command":"same_frame","steps":[
                {"command":"mouse_move","x":400,"y":300},{"command":"mouse_up"}]}"#,
        );
        assert_eq!(
            command,
            DriverCommand::SameFrame {
                steps: vec![
                    DriverCommand::MouseMove {
                        x: Some(400.0),
                        y: Some(300.0),
                        at: None
                    },
                    DriverCommand::MouseUp {
                        button: MouseButton::Left
                    },
                ]
            }
        );
        assert_eq!(command.name(), "same_frame");
    }

    #[test]
    fn refuses_a_same_frame_group_that_is_empty_or_holds_more_than_one_frame() {
        for (text, expected) in [
            (
                r#"{"command":"same_frame","steps":[]}"#,
                "needs at least one step",
            ),
            (
                r#"{"command":"same_frame","steps":[{"command":"mouse_up"},{"command":"wait_frames","frames":1}]}"#,
                "step 2 is wait_frames",
            ),
            (
                r#"{"command":"same_frame","steps":[{"command":"drag","from":[0,0],"to":[1,1]}]}"#,
                "step 1 is drag",
            ),
            (
                r#"{"command":"same_frame","steps":[{"command":"same_frame","steps":[{"command":"mouse_up"}]}]}"#,
                "step 1 is same_frame",
            ),
            (
                r#"{"command":"same_frame","steps":[{"command":"mouse_move","x":1}]}"#,
                "step 1: mouse_move",
            ),
        ] {
            let problem = parse_command_text(text).expect_err("the group is unusable");
            assert!(problem.to_string().contains(expected), "{text}: {problem}");
        }
    }

    #[test]
    fn same_frame_resolves_the_targets_of_every_step_together() {
        let command = parse(
            r#"{"command":"same_frame","steps":[
                {"command":"mouse_move","at":{"target":"cell","column":3,"row":5}},
                {"command":"touch","phase":"started","at":{"target":"cell","column":1,"row":1}}]}"#,
        );
        assert!(command.has_targets());
        assert_eq!(command.referenced_names().targets, vec!["cell", "cell"]);
        let resolved = command
            .resolve_targets(|_| Ok::<_, String>(Vec2::new(7.0, 8.0)))
            .expect("every target should resolve");
        assert!(!resolved.has_targets());
        let DriverCommand::SameFrame { steps } = resolved else {
            panic!("the group should stay a group");
        };
        assert!(matches!(
            steps[0],
            DriverCommand::MouseMove {
                x: Some(7.0),
                y: Some(8.0),
                at: None
            }
        ));
        let failed = parse(
            r#"{"command":"same_frame","steps":[
                {"command":"mouse_move","at":{"target":"cell"}},{"command":"mouse_up"}]}"#,
        )
        .resolve_targets(|_| Err::<Vec2, _>("no such cell".to_owned()));
        assert_eq!(failed, Err("no such cell".to_owned()));
    }

    #[test]
    fn parses_scroll_touch_and_gesture_commands() {
        assert_eq!(
            parse(r#"{"command":"scroll"}"#),
            DriverCommand::Scroll {
                x: 0.0,
                y: 0.0,
                unit: ScrollUnit::Line
            }
        );
        assert_eq!(
            parse(r#"{"command":"scroll","y":-3,"unit":"pixel"}"#),
            DriverCommand::Scroll {
                x: 0.0,
                y: -3.0,
                unit: ScrollUnit::Pixel
            }
        );
        assert_eq!(
            parse(r#"{"command":"touch","phase":"started","x":5,"y":6}"#),
            DriverCommand::Touch {
                phase: TouchCommandPhase::Started,
                x: Some(5.0),
                y: Some(6.0),
                at: None,
                id: 0
            }
        );
        assert_eq!(
            parse(r#"{"command":"touch_drag","from":[0,0],"to":[9,9],"id":2}"#),
            DriverCommand::TouchDrag {
                from: PointerPosition::Pixels([0.0, 0.0]),
                to: Some(PointerPosition::Pixels([9.0, 9.0])),
                by: None,
                id: Some(2),
                frames: 10
            }
        );
        assert_eq!(
            parse(r#"{"command":"touch_drag","from":[0,0],"to":[9,9],"id":0}"#),
            DriverCommand::TouchDrag {
                from: PointerPosition::Pixels([0.0, 0.0]),
                to: Some(PointerPosition::Pixels([9.0, 9.0])),
                by: None,
                id: Some(0),
                frames: 10
            }
        );
        assert_eq!(
            parse(r#"{"command":"touch_drag","from":[0,0],"to":[9,9]}"#),
            DriverCommand::TouchDrag {
                from: PointerPosition::Pixels([0.0, 0.0]),
                to: Some(PointerPosition::Pixels([9.0, 9.0])),
                by: None,
                id: None,
                frames: 10
            }
        );
        assert_eq!(
            parse(r#"{"command":"pinch","delta":0.5}"#),
            DriverCommand::Pinch { delta: 0.5 }
        );
        assert_eq!(
            parse(r#"{"command":"rotate","delta":-1}"#),
            DriverCommand::Rotate { delta: -1.0 }
        );
        assert_eq!(
            parse(r#"{"command":"pan","x":1,"y":2}"#),
            DriverCommand::Pan { x: 1.0, y: 2.0 }
        );
        assert_eq!(
            parse(r#"{"command":"double_tap"}"#),
            DriverCommand::DoubleTap {}
        );
    }

    #[test]
    fn parses_gamepad_commands() {
        assert_eq!(
            parse(r#"{"command":"gamepad_connect","gamepad":0}"#),
            DriverCommand::GamepadConnect {
                gamepad: GamepadSlot(0)
            }
        );
        assert_eq!(
            parse(r#"{"command":"gamepad_disconnect","gamepad":3}"#),
            DriverCommand::GamepadDisconnect {
                gamepad: GamepadSlot(3)
            }
        );
        assert_eq!(
            parse(r#"{"command":"gamepad_button","gamepad":0,"button":"d_pad_up","value":1.0}"#),
            DriverCommand::GamepadSetButton {
                gamepad: GamepadSlot(0),
                button: GamepadButton::DPadUp,
                value: 1.0
            }
        );
        assert_eq!(
            parse(r#"{"command":"gamepad_axis","gamepad":1,"axis":"left_stick_x","value":-0.5}"#),
            DriverCommand::GamepadSetAxis {
                gamepad: GamepadSlot(1),
                axis: GamepadAxis::LeftStickX,
                value: -0.5
            }
        );
    }

    #[test]
    fn rejects_unusable_gamepad_values() {
        for text in [
            r#"{"command":"gamepad_button","gamepad":0,"button":"cross","value":1}"#,
            r#"{"command":"gamepad_button","gamepad":0,"button":"south","value":1.5}"#,
            r#"{"command":"gamepad_button","gamepad":0,"button":"south","value":-0.1}"#,
            r#"{"command":"gamepad_button","gamepad":0,"button":"south"}"#,
            r#"{"command":"gamepad_axis","gamepad":0,"axis":"tilt","value":0}"#,
            r#"{"command":"gamepad_axis","gamepad":0,"axis":"left_stick_x","value":-1.01}"#,
            r#"{"command":"gamepad_connect","gamepad":-1}"#,
            r#"{"command":"gamepad_connect","gamepad":256}"#,
            r#"{"command":"gamepad_connect"}"#,
            r#"{"command":"gamepad_disconnect","gamepad":0,"extra":1}"#,
        ] {
            assert!(parse_command_text(text).is_err(), "{text}");
        }
        let message = parse_command_text(
            r#"{"command":"gamepad_button","gamepad":0,"button":"south","value":2}"#,
        )
        .expect_err("a value above 1 should fail")
        .to_string();
        assert!(message.contains("0.0 to 1.0"), "{message}");
    }

    #[test]
    fn parses_window_event_commands() {
        assert_eq!(
            parse(r#"{"command":"focus","focused":false}"#),
            DriverCommand::Focus { focused: false }
        );
        assert_eq!(
            parse(r#"{"command":"resize","width":800,"height":600.5}"#),
            DriverCommand::Resize {
                width: 800.0,
                height: 600.5
            }
        );
        assert_eq!(
            parse(r#"{"command":"file_hover","path":"assets/level.txt"}"#),
            DriverCommand::FileHover {
                path: "assets/level.txt".to_owned()
            }
        );
        assert_eq!(
            parse(r#"{"command":"file_drop","path":"a.png"}"#),
            DriverCommand::FileDrop {
                path: "a.png".to_owned()
            }
        );
        assert_eq!(
            parse(r#"{"command":"file_hover_cancel"}"#),
            DriverCommand::FileHoverCancel {}
        );
    }

    #[test]
    fn parses_ime_and_clipboard_commands() {
        assert_eq!(
            parse(r#"{"command":"ime_enable"}"#),
            DriverCommand::ImeEnable {}
        );
        assert_eq!(
            parse(r#"{"command":"ime_disable"}"#),
            DriverCommand::ImeDisable {}
        );
        assert_eq!(
            parse(r#"{"command":"ime_commit","text":"日本"}"#),
            DriverCommand::ImeCommit {
                text: "日本".to_owned()
            }
        );
        assert_eq!(
            parse(r#"{"command":"ime_preedit","text":"に","cursor":[0,3]}"#),
            DriverCommand::ImePreedit {
                text: "に".to_owned(),
                cursor: Some([0, 3])
            }
        );
        for text in [
            r#"{"command":"ime_preedit","text":"に"}"#,
            r#"{"command":"ime_preedit","text":"に","cursor":null}"#,
        ] {
            assert_eq!(
                parse(text),
                DriverCommand::ImePreedit {
                    text: "に".to_owned(),
                    cursor: None
                }
            );
        }
        assert_eq!(
            parse(r#"{"command":"clipboard_set","text":"hello"}"#),
            DriverCommand::ClipboardSet {
                text: "hello".to_owned()
            }
        );
        assert_eq!(
            parse(r#"{"command":"clipboard_restore"}"#),
            DriverCommand::ClipboardRestore {}
        );
    }

    #[test]
    fn rejects_unusable_window_event_values() {
        for text in [
            r#"{"command":"focus"}"#,
            r#"{"command":"focus","focused":"yes"}"#,
            r#"{"command":"resize","width":800}"#,
            r#"{"command":"resize","width":0,"height":600}"#,
            r#"{"command":"resize","width":800,"height":-1}"#,
            r#"{"command":"resize","width":8193,"height":600}"#,
            r#"{"command":"resize","width":1e999,"height":600}"#,
            r#"{"command":"file_hover","path":""}"#,
            r#"{"command":"file_drop","path":""}"#,
            r#"{"command":"file_drop"}"#,
            r#"{"command":"file_hover_cancel","extra":1}"#,
            r#"{"command":"ime_enable","extra":1}"#,
            r#"{"command":"ime_commit"}"#,
            r#"{"command":"ime_preedit"}"#,
            r#"{"command":"clipboard_set"}"#,
            r#"{"command":"clipboard_restore","extra":1}"#,
        ] {
            assert!(parse_command_text(text).is_err(), "{text}");
        }
        assert!(parse_command_text(r#"{"command":"resize","width":8192,"height":1}"#).is_ok());
    }

    #[test]
    fn preedit_cursor_must_fit_the_text_on_character_boundaries() {
        for text in [
            r#"{"command":"ime_preedit","text":"に","cursor":[2,1]}"#,
            r#"{"command":"ime_preedit","text":"に","cursor":[0,4]}"#,
            r#"{"command":"ime_preedit","text":"に","cursor":[1,3]}"#,
            r#"{"command":"ime_preedit","text":"に","cursor":[0,2]}"#,
            r#"{"command":"ime_preedit","text":"a","cursor":[0,1,2]}"#,
            r#"{"command":"ime_preedit","text":"a","cursor":[-1,0]}"#,
        ] {
            assert!(parse_command_text(text).is_err(), "{text}");
        }
        let message = parse_command_text(r#"{"command":"ime_preedit","text":"に","cursor":[1,3]}"#)
            .expect_err("a cursor inside a character should fail")
            .to_string();
        assert!(message.contains("character boundaries"), "{message}");
        assert!(
            parse_command_text(r#"{"command":"ime_preedit","text":"","cursor":[0,0]}"#).is_ok()
        );
    }

    #[test]
    fn parses_control_commands() {
        assert_eq!(
            parse(r#"{"command":"wait_frames","frames":4}"#),
            DriverCommand::WaitFrames { frames: 4 }
        );
        assert_eq!(
            parse(r#"{"command":"wait_seconds","seconds":0.25}"#),
            DriverCommand::WaitSeconds { seconds: 0.25 }
        );
        assert_eq!(
            parse(r#"{"command":"wait_until_drawn"}"#),
            DriverCommand::WaitUntilDrawn {
                timeout_seconds: DEFAULT_DRAWN_TIMEOUT_SECONDS,
                settle_frames: SETTLED_RENDER_FRAMES,
            }
        );
        assert_eq!(
            parse(r#"{"command":"wait_until_drawn","timeout_seconds":5,"settle_frames":1}"#),
            DriverCommand::WaitUntilDrawn {
                timeout_seconds: 5.0,
                settle_frames: 1,
            }
        );
        assert_eq!(
            parse(r#"{"command":"screenshot","path":"shots/a.png"}"#),
            DriverCommand::Screenshot {
                path: "shots/a.png".to_owned(),
                region: None,
                padding: 0.0,
            }
        );
        assert_eq!(
            parse(r#"{"command":"release_all"}"#),
            DriverCommand::ReleaseAll {}
        );
        assert_eq!(parse(r#"{"command":"quit"}"#), DriverCommand::Quit {});
        assert_eq!(
            parse(r#"{"command":"on_failure","action":"continue"}"#),
            DriverCommand::OnFailure {
                action: FailureMode::Continue
            }
        );
        assert!(parse_command_text(r#"{"command":"on_failure","action":"halt"}"#).is_err());
        assert!(parse_command_text(r#"{"command":"on_failure"}"#).is_err());
        assert_eq!(
            parse(r#"{"command":"on_failure","action":"stop"}"#),
            DriverCommand::OnFailure {
                action: FailureMode::Stop
            }
        );
        assert_eq!(
            parse(r#"{"command":"window_minimize"}"#),
            DriverCommand::WindowMinimize {}
        );
        assert_eq!(
            parse(r#"{"command":"window_restore"}"#),
            DriverCommand::WindowRestore {}
        );
        assert!(parse_command_text(r#"{"command":"window_minimize","extra":1}"#).is_err());
        assert!(parse_command_text(r#"{"command":"window_restore","extra":1}"#).is_err());
    }

    #[test]
    fn parses_real_input_with_a_required_flag() {
        assert_eq!(
            parse(r#"{"command":"real_input","blocked":false}"#),
            DriverCommand::RealInput { blocked: false }
        );
        assert_eq!(
            parse(r#"{"command":"real_input","blocked":true}"#),
            DriverCommand::RealInput { blocked: true }
        );
        assert!(parse_command_text(r#"{"command":"real_input"}"#).is_err());
        assert!(parse_command_text(r#"{"command":"real_input","blocked":"yes"}"#).is_err());
        assert!(
            parse_command_text(r#"{"command":"real_input","blocked":true,"extra":1}"#).is_err()
        );
    }

    #[test]
    fn parses_seed_time_and_state_commands() {
        assert_eq!(
            parse(r#"{"command":"set_seed","seed":18446744073709551615}"#),
            DriverCommand::SetSeed { seed: u64::MAX }
        );
        assert_eq!(
            parse(r#"{"command":"time_pause"}"#),
            DriverCommand::TimePause {}
        );
        assert_eq!(
            parse(r#"{"command":"time_resume"}"#),
            DriverCommand::TimeResume {}
        );
        assert_eq!(
            parse(r#"{"command":"time_speed","factor":0.5}"#),
            DriverCommand::TimeSpeed { factor: 0.5 }
        );
        assert_eq!(
            parse(r#"{"command":"time_fixed_step","milliseconds":16.5}"#),
            DriverCommand::TimeFixedStep { milliseconds: 16.5 }
        );
        assert_eq!(
            parse(r#"{"command":"time_real"}"#),
            DriverCommand::TimeReal {}
        );
        assert_eq!(
            parse(r#"{"command":"step_frames","frames":3}"#),
            DriverCommand::StepFrames { frames: 3 }
        );
        assert_eq!(
            parse(r#"{"command":"save_state","path":"slot.txt"}"#),
            DriverCommand::SaveState {
                path: "slot.txt".to_owned()
            }
        );
        assert_eq!(
            parse(r#"{"command":"load_state","path":"slot.txt"}"#),
            DriverCommand::LoadState {
                path: "slot.txt".to_owned()
            }
        );
    }

    #[test]
    fn parses_expect_with_and_without_arguments_and_equals() {
        assert_eq!(
            parse(r#"{"command":"expect","check":"alive"}"#),
            expect_with_equals("alive", None, None)
        );
        assert_eq!(
            parse(r#"{"command":"expect","check":"hp","arguments":{"who":1},"equals":[5,6.5]}"#),
            expect_with_equals(
                "hp",
                Some(serde_json::json!({"who": 1})),
                Some(serde_json::json!([5, 6.5]))
            )
        );
        assert_eq!(
            parse(r#"{"command":"expect","check":"flag","equals":false}"#),
            expect_with_equals("flag", None, Some(Value::Bool(false)))
        );
        assert_eq!(
            parse(r#"{"command":"expect","check":"flag","equals":null}"#),
            expect_with_equals("flag", None, Some(Value::Null))
        );
        assert_eq!(
            parse(r#"{"command":"expect","check":"flag","equals":5}"#),
            expect_with_equals("flag", None, Some(serde_json::json!(5)))
        );
        assert!(parse_command_text(r#"{"command":"expect"}"#).is_err());
        assert!(parse_command_text(r#"{"command":"expect","check":"a","extra":1}"#).is_err());
    }

    fn expect_with_equals(
        check: &str,
        arguments: Option<Value>,
        equals: Option<Value>,
    ) -> DriverCommand {
        DriverCommand::Expect {
            check: check.to_owned(),
            arguments,
            equals,
            not_equals: None,
            contains: None,
            less_than: None,
            at_most: None,
            greater_than: None,
            at_least: None,
            within: None,
        }
    }

    fn parsed_comparison(text: &str) -> Option<Comparison> {
        parse(text)
            .expect_comparison()
            .expect("the comparison should be valid")
    }

    #[test]
    fn parses_each_expect_comparison_key() {
        assert_eq!(
            parsed_comparison(r#"{"command":"expect","check":"a","not_equals":0}"#),
            Some(Comparison::NotEquals(serde_json::json!(0)))
        );
        assert_eq!(
            parsed_comparison(r#"{"command":"expect","check":"a","not_equals":null}"#),
            Some(Comparison::NotEquals(Value::Null))
        );
        assert_eq!(
            parsed_comparison(r#"{"command":"expect","check":"a","less_than":3}"#),
            Some(Comparison::LessThan(3.0))
        );
        assert_eq!(
            parsed_comparison(r#"{"command":"expect","check":"a","at_most":3.5}"#),
            Some(Comparison::AtMost(3.5))
        );
        assert_eq!(
            parsed_comparison(r#"{"command":"expect","check":"a","greater_than":-1}"#),
            Some(Comparison::GreaterThan(-1.0))
        );
        assert_eq!(
            parsed_comparison(r#"{"command":"expect","check":"a","at_least":3}"#),
            Some(Comparison::AtLeast(3.0))
        );
        assert_eq!(
            parsed_comparison(
                r#"{"command":"expect","check":"a","equals":[14,3.25],"within":0.5}"#
            ),
            Some(Comparison::Within {
                expected: serde_json::json!([14, 3.25]),
                tolerance: 0.5
            })
        );
        assert_eq!(
            parsed_comparison(r#"{"command":"expect","check":"a"}"#),
            None
        );
    }

    #[test]
    fn rejects_unusable_expect_comparisons() {
        let rejected = |text: &str| {
            parse_command_text(text)
                .expect_err("the command should be rejected")
                .to_string()
        };
        let two = rejected(r#"{"command":"expect","check":"a","equals":1,"less_than":2}"#);
        assert!(two.contains("`equals`") && two.contains("`less_than`"));
        assert!(rejected(r#"{"command":"expect","check":"a","within":1}"#).contains("within"));
        assert!(
            rejected(r#"{"command":"expect","check":"a","at_least":1,"within":1}"#)
                .contains("within")
        );
        assert!(
            rejected(r#"{"command":"expect","check":"a","equals":1,"within":-1}"#)
                .contains("at least 0")
        );
        assert!(parse_command_text(r#"{"command":"expect","check":"a","at_least":"3"}"#).is_err());
        assert!(
            parse_command_text(r#"{"command":"expect","check":"a","less_than":null}"#).is_err()
        );
        assert!(
            parse_command_text(r#"{"command":"expect","check":"a","equals":1,"within":"x"}"#)
                .is_err()
        );
    }

    #[test]
    fn parses_the_contains_key_and_keeps_it_exclusive() {
        let wanted = Some(Comparison::Contains(serde_json::json!("Bought")));
        assert_eq!(
            parsed_comparison(r#"{"command":"expect","check":"a","contains":"Bought"}"#),
            wanted
        );
        assert_eq!(
            parsed_comparison(r#"{"command":"wait_until","check":"a","contains":"Bought"}"#),
            wanted
        );
        for text in [
            r#"{"command":"expect","check":"a","contains":"x","equals":"x"}"#,
            r#"{"command":"expect","check":"a","contains":"x","within":1}"#,
            r#"{"command":"wait_until","check":"a","contains":"x","at_least":1}"#,
        ] {
            let rejected = parse_command_text(text)
                .map_or(true, |command| command.expect_comparison().is_err());
            assert!(rejected, "{text}");
        }
    }

    #[test]
    fn parses_wait_until_with_defaults_and_a_comparison() {
        assert_eq!(
            parse(r#"{"command":"wait_until","check":"GameState"}"#),
            DriverCommand::WaitUntil {
                check: "GameState".to_owned(),
                arguments: None,
                equals: None,
                not_equals: None,
                contains: None,
                less_than: None,
                at_most: None,
                greater_than: None,
                at_least: None,
                within: None,
                timeout_seconds: DEFAULT_WAIT_UNTIL_TIMEOUT_SECONDS,
            }
        );
        let command = parse(
            r#"{"command":"wait_until","check":"GameState","equals":"Playing","timeout_seconds":5}"#,
        );
        assert!(matches!(
            command,
            DriverCommand::WaitUntil {
                timeout_seconds: 5.0,
                ..
            }
        ));
        assert_eq!(
            command.expect_comparison(),
            Ok(Some(Comparison::Equals(serde_json::json!("Playing"))))
        );
    }

    #[test]
    fn wait_until_shares_the_comparison_rules_of_expect() {
        assert_eq!(
            parsed_comparison(
                r#"{"command":"wait_until","check":"a","equals":[1,2],"within":0.5}"#
            ),
            Some(Comparison::Within {
                expected: serde_json::json!([1, 2]),
                tolerance: 0.5
            })
        );
        for text in [
            r#"{"command":"wait_until","check":"a","equals":1,"less_than":2}"#,
            r#"{"command":"wait_until","check":"a","within":1}"#,
            r#"{"command":"wait_until","check":"a","equals":1,"within":-1}"#,
            r#"{"command":"wait_until","check":"a","at_least":"3"}"#,
            r#"{"command":"wait_until"}"#,
            r#"{"command":"wait_until","check":"a","extra":1}"#,
        ] {
            assert!(parse_command_text(text).is_err(), "{text}");
        }
    }

    #[test]
    fn rejects_wait_until_timeouts_outside_the_range() {
        for timeout in ["0", "-1", "3601"] {
            let text =
                format!(r#"{{"command":"wait_until","check":"a","timeout_seconds":{timeout}}}"#);
            assert!(parse_command_text(&text).is_err(), "{text}");
        }
        let text = r#"{"command":"wait_until","check":"a","timeout_seconds":3600}"#;
        assert!(parse_command_text(text).is_ok());
    }

    #[test]
    fn parses_remote_with_and_without_parameters() {
        assert_eq!(
            parse(r#"{"command":"remote","method":"world.list_resources"}"#),
            DriverCommand::Remote {
                method: "world.list_resources".to_owned(),
                parameters: None
            }
        );
        assert_eq!(
            parse(r#"{"command":"remote","method":"world.list_resources","params":null}"#),
            DriverCommand::Remote {
                method: "world.list_resources".to_owned(),
                parameters: None
            }
        );
        assert_eq!(
            parse(r#"{"command":"remote","method":"game/set","params":{"a":[1,2]}}"#),
            DriverCommand::Remote {
                method: "game/set".to_owned(),
                parameters: Some(serde_json::json!({"a": [1, 2]}))
            }
        );
        assert!(parse_command_text(r#"{"command":"remote"}"#).is_err());
        assert!(parse_command_text(r#"{"command":"remote","method":"a","extra":1}"#).is_err());
    }

    #[test]
    fn rejects_empty_and_reserved_remote_methods() {
        for text in [
            r#"{"command":"remote","method":""}"#,
            r#"{"command":"remote","method":"  "}"#,
        ] {
            assert!(parse_command_text(text).is_err(), "{text}");
        }
        let message = parse_command_text(r#"{"command":"remote","method":"drive/clear"}"#)
            .expect_err("a driver method should fail")
            .to_string();
        assert_eq!(
            message,
            "remote: method \"drive/clear\" is reserved for the driver and cannot be called from \
             a command"
        );
        assert!(parse_command_text(r#"{"command":"remote","method":"drive/send"}"#).is_err());
    }

    #[test]
    fn time_speed_and_fixed_step_have_inclusive_upper_limits() {
        assert!(parse_command_text(r#"{"command":"time_speed","factor":1000}"#).is_ok());
        assert!(parse_command_text(r#"{"command":"time_speed","factor":1001}"#).is_err());
        assert!(parse_command_text(r#"{"command":"time_speed","factor":1e30}"#).is_err());
        assert!(
            parse_command_text(r#"{"command":"time_fixed_step","milliseconds":10000}"#).is_ok()
        );
        assert!(
            parse_command_text(r#"{"command":"time_fixed_step","milliseconds":10001}"#).is_err()
        );
        assert!(
            parse_command_text(r#"{"command":"time_fixed_step","milliseconds":1e15}"#).is_err()
        );
    }

    #[test]
    fn rejects_unusable_seed_time_and_state_values() {
        assert!(parse_command_text(r#"{"command":"set_seed"}"#).is_err());
        assert!(parse_command_text(r#"{"command":"set_seed","seed":-1}"#).is_err());
        assert!(parse_command_text(r#"{"command":"time_speed","factor":0}"#).is_err());
        assert!(parse_command_text(r#"{"command":"time_speed","factor":-2}"#).is_err());
        assert!(parse_command_text(r#"{"command":"time_speed"}"#).is_err());
        assert!(parse_command_text(r#"{"command":"time_fixed_step","milliseconds":0}"#).is_err());
        assert!(parse_command_text(r#"{"command":"time_fixed_step","milliseconds":-16}"#).is_err());
        assert!(parse_command_text(r#"{"command":"step_frames","frames":0}"#).is_err());
        assert!(parse_command_text(r#"{"command":"save_state"}"#).is_err());
        assert!(parse_command_text(r#"{"command":"load_state","path":"a","extra":1}"#).is_err());
    }

    #[test]
    fn rejects_unknown_command_and_unknown_field() {
        let unknown_command = parse_command_text(r#"{"command":"teleport"}"#)
            .expect_err("unknown command should fail")
            .to_string();
        assert!(unknown_command.contains("teleport"), "{unknown_command}");

        let unknown_field = parse_command_text(r#"{"command":"key_up","key":"KeyA","extra":1}"#)
            .expect_err("unknown field should fail")
            .to_string();
        assert!(unknown_field.contains("extra"), "{unknown_field}");
    }

    #[test]
    fn rejects_unusable_values() {
        assert!(
            parse_command_text(r#"{"command":"key_tap","key":"KeyA","hold_frames":0}"#).is_err()
        );
        assert!(
            parse_command_text(r#"{"command":"drag","from":[0,0],"to":[1,1],"frames":0}"#).is_err()
        );
        assert!(parse_command_text(r#"{"command":"click","x":1}"#).is_err());
        assert!(parse_command_text(r#"{"command":"wait_seconds","seconds":-1}"#).is_err());
        for timeout in ["0", "-1", "3601"] {
            let text = format!(r#"{{"command":"wait_until_drawn","timeout_seconds":{timeout}}}"#);
            assert!(parse_command_text(&text).is_err(), "{text}");
        }
        for settle_frames in ["0", "601"] {
            let text =
                format!(r#"{{"command":"wait_until_drawn","settle_frames":{settle_frames}}}"#);
            assert!(parse_command_text(&text).is_err(), "{text}");
        }
    }

    #[test]
    fn rejects_frame_counts_above_the_cap() {
        for text in [
            r#"{"command":"key_tap","key":"KeyA","hold_frames":100001}"#,
            r#"{"command":"drag","from":[0,0],"to":[1,1],"frames":4000000000}"#,
            r#"{"command":"touch_drag","from":[0,0],"to":[1,1],"frames":100001}"#,
            r#"{"command":"step_frames","frames":100001}"#,
            r#"{"command":"wait_frames","frames":100001}"#,
        ] {
            let message = parse_command_text(text)
                .expect_err("count above the cap should fail")
                .to_string();
            assert!(message.contains("at most 100000"), "{message}");
        }
        assert!(parse_command_text(r#"{"command":"wait_frames","frames":100000}"#).is_ok());
    }

    #[test]
    fn rejects_infinite_pointer_numbers_in_json_and_text() {
        for text in [
            r#"{"command":"mouse_move","x":1e39,"y":0}"#,
            r#"{"command":"click","x":0,"y":1e39}"#,
            r#"{"command":"touch","phase":"started","x":1e39,"y":0}"#,
            r#"{"command":"drag","from":[0,0],"by":[1e39,0]}"#,
            r#"{"command":"touch_drag","from":[1e39,0],"to":[1,1]}"#,
            r#"{"command":"scroll","x":1e39}"#,
            r#"{"command":"pan","x":0,"y":-1e39}"#,
            r#"{"command":"pinch","delta":1e39}"#,
            r#"{"command":"rotate","delta":1e39}"#,
        ] {
            let message = parse_command_text(text)
                .expect_err("an infinite number should fail")
                .to_string();
            assert!(message.contains("must be a finite number"), "{message}");
        }
        assert_eq!(
            parse_command_text(r#"{"command":"mouse_move","x":1e39,"y":0}"#)
                .expect_err("infinite")
                .to_string(),
            "mouse_move x must be a finite number"
        );
        assert!(crate::text_script::parse_text_line("mouse_move x=1e39 y=0").is_err());
        assert!(crate::text_script::parse_text_line("pinch 1e39").is_err());
    }

    fn cell_target(column: u32, row: u32) -> DriverTarget {
        let arguments = serde_json::json!({"column": column, "row": row});
        DriverTarget {
            target: "cell".to_owned(),
            arguments: arguments.as_object().cloned().unwrap_or_default(),
        }
    }

    #[test]
    fn parses_at_on_click_mouse_move_and_touch() {
        let at = r#""at":{"target":"cell","column":3,"row":5}"#;
        assert_eq!(
            parse(&format!(r#"{{"command":"click",{at}}}"#)),
            DriverCommand::Click {
                button: MouseButton::Left,
                x: None,
                y: None,
                at: Some(cell_target(3, 5))
            }
        );
        assert_eq!(
            parse(&format!(r#"{{"command":"mouse_move",{at}}}"#)),
            DriverCommand::MouseMove {
                x: None,
                y: None,
                at: Some(cell_target(3, 5))
            }
        );
        assert_eq!(
            parse(&format!(r#"{{"command":"touch","phase":"started",{at}}}"#)),
            DriverCommand::Touch {
                phase: TouchCommandPhase::Started,
                x: None,
                y: None,
                at: Some(cell_target(3, 5)),
                id: 0
            }
        );
    }

    #[test]
    fn the_target_arguments_exclude_the_target_name() {
        let command = parse(r#"{"command":"click","at":{"target":"cell","column":3,"row":5}}"#);
        let DriverCommand::Click { at: Some(at), .. } = command else {
            panic!("click should carry a target");
        };
        assert_eq!(at.target, "cell");
        assert_eq!(
            Value::Object(at.arguments),
            serde_json::json!({"column": 3, "row": 5})
        );
    }

    #[test]
    fn drag_ends_accept_arrays_and_targets_mixed() {
        assert_eq!(
            parse(
                r#"{"command":"drag","from":[1,2],"to":{"target":"cell","column":3,"row":5},"frames":4}"#
            ),
            DriverCommand::Drag {
                from: PointerPosition::Pixels([1.0, 2.0]),
                to: Some(PointerPosition::Target(cell_target(3, 5))),
                by: None,
                button: MouseButton::Left,
                frames: 4
            }
        );
        assert_eq!(
            parse(
                r#"{"command":"touch_drag","from":{"target":"cell","column":3,"row":5},"to":[9,9]}"#
            ),
            DriverCommand::TouchDrag {
                from: PointerPosition::Target(cell_target(3, 5)),
                to: Some(PointerPosition::Pixels([9.0, 9.0])),
                by: None,
                id: None,
                frames: 10
            }
        );
    }

    #[test]
    fn drag_by_parses_an_offset_and_needs_exactly_one_of_to_and_by() {
        assert_eq!(
            parse(r#"{"command":"drag","from":[1,2],"by":[100,0]}"#),
            DriverCommand::Drag {
                from: PointerPosition::Pixels([1.0, 2.0]),
                to: None,
                by: Some([100.0, 0.0]),
                button: MouseButton::Left,
                frames: 10
            }
        );
        assert!(matches!(
            parse(r#"{"command":"touch_drag","from":[1,2],"by":[-3,4]}"#),
            DriverCommand::TouchDrag {
                by: Some([-3.0, 4.0]),
                to: None,
                ..
            }
        ));
        for (text, expected) in [
            (
                r#"{"command":"drag","from":[1,2],"to":[3,4],"by":[1,1]}"#,
                "drag has both \"to\" and \"by\"; remove one",
            ),
            (
                r#"{"command":"drag","from":[1,2]}"#,
                "drag needs a \"to\" ([x, y] or a target) or a \"by\" ([dx, dy])",
            ),
            (
                r#"{"command":"touch_drag","from":[1,2],"to":[3,4],"by":[1,1]}"#,
                "touch_drag has both \"to\" and \"by\"; remove one",
            ),
            (
                r#"{"command":"touch_drag","from":[1,2]}"#,
                "touch_drag needs a \"to\" ([x, y] or a target) or a \"by\" ([dx, dy])",
            ),
        ] {
            let problem = parse_command_text(text).expect_err("to and by are exclusive");
            let message = problem.to_string();
            assert!(message.contains(expected), "{text}: {message}");
        }
    }

    #[test]
    fn resolving_a_drag_by_keeps_the_offset() {
        let command =
            parse(r#"{"command":"drag","from":{"target":"cell","column":1,"row":1},"by":[100,0]}"#);
        assert!(command.has_targets());
        let resolved = command
            .resolve_targets(|_| -> Result<Vec2, String> { Ok(Vec2::new(5.0, 6.0)) })
            .expect("resolution should succeed");
        assert_eq!(
            resolved,
            DriverCommand::Drag {
                from: PointerPosition::Pixels([5.0, 6.0]),
                to: None,
                by: Some([100.0, 0.0]),
                button: MouseButton::Left,
                frames: 10
            }
        );
    }

    #[test]
    fn rejects_unusable_positions() {
        let conflict = parse_command_text(r#"{"command":"click","x":1,"at":{"target":"cell"}}"#)
            .expect_err("at with x should fail");
        assert!(matches!(
            conflict,
            CommandParseError::ConflictingPosition { command: "click" }
        ));
        assert!(conflict.to_string().contains("not both"), "{conflict}");
        for text in [
            r#"{"command":"mouse_move","y":1,"at":{"target":"cell"}}"#,
            r#"{"command":"touch","phase":"started","x":1,"y":2,"at":{"target":"cell"}}"#,
            r#"{"command":"mouse_move"}"#,
            r#"{"command":"mouse_move","x":1}"#,
            r#"{"command":"touch","phase":"started"}"#,
            r#"{"command":"click","y":2}"#,
            r#"{"command":"click","at":{"column":3}}"#,
            r#"{"command":"drag","from":{"column":3},"to":[1,1]}"#,
            r#"{"command":"drag","from":[1],"to":[1,1]}"#,
        ] {
            assert!(parse_command_text(text).is_err(), "{text}");
        }
        let missing_target = parse_command_text(r#"{"command":"click","at":{"column":3}}"#)
            .expect_err("at without target should fail")
            .to_string();
        assert!(missing_target.contains("target"), "{missing_target}");
        let wrong_type = parse_command_text(r#"{"command":"drag","from":7,"to":[1,1]}"#)
            .expect_err("a number is not a position")
            .to_string();
        assert!(wrong_type.contains("[x, y]"), "{wrong_type}");
    }

    #[test]
    fn click_may_have_no_position_at_all() {
        assert_eq!(
            parse(r#"{"command":"click"}"#),
            DriverCommand::Click {
                button: MouseButton::Left,
                x: None,
                y: None,
                at: None
            }
        );
    }

    #[test]
    fn resolving_replaces_targets_with_pixels_in_reading_order() {
        let command = parse(
            r#"{"command":"drag","from":{"target":"cell","column":1,"row":1},"to":{"target":"cell","column":2,"row":2}}"#,
        );
        assert!(command.has_targets());
        let mut asked = Vec::new();
        let resolved = command
            .resolve_targets(|target| -> Result<Vec2, String> {
                asked.push(target.arguments["column"].as_u64().unwrap_or_default());
                Ok(Vec2::new(asked.len() as f32, 0.0))
            })
            .expect("resolution should succeed");
        assert_eq!(asked, vec![1, 2]);
        assert!(!resolved.has_targets());
        assert_eq!(
            resolved,
            DriverCommand::Drag {
                from: PointerPosition::Pixels([1.0, 0.0]),
                to: Some(PointerPosition::Pixels([2.0, 0.0])),
                by: None,
                button: MouseButton::Left,
                frames: 10
            }
        );
    }

    #[test]
    fn rejects_the_old_command_and_millisecond_keys() {
        assert!(parse_command_text(r#"{"cmd":"quit"}"#).is_err());
        assert!(parse_command_text(r#"{"command":"time_fixed_step","ms":16}"#).is_err());
    }

    #[test]
    fn the_always_key_marks_a_json_command_and_is_not_a_command_field() {
        let marked = parse_marked_command_text(r#"{"command":"quit","always":true}"#)
            .expect("marked command should parse");
        assert_eq!(
            marked,
            ParsedCommand {
                command: DriverCommand::Quit {},
                always: true
            }
        );
        let unmarked =
            parse_marked_command_text(r#"{"command":"quit"}"#).expect("command should parse");
        assert!(!unmarked.always);
        let explicit_false = parse_marked_command_text(r#"{"command":"quit","always":false}"#)
            .expect("command should parse");
        assert!(!explicit_false.always);
        let problem = parse_marked_command_text(r#"{"command":"quit","always":"yes"}"#)
            .expect_err("a non-boolean always is refused");
        assert!(problem.to_string().contains("always must be true or false"));
        assert!(parse_command_text(r#"{"command":"quit","always":true}"#).is_err());
    }
}
