//! Expanding commands into per-frame steps, and the queue that holds them.

use std::collections::VecDeque;
use std::iter::repeat_n;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bevy::{
    input::{
        keyboard::{KeyCode, NativeKeyCode},
        mouse::{MouseButton, MouseScrollUnit},
        touch::TouchPhase,
    },
    math::Vec2,
    prelude::Resource,
};
use serde_json::Value;

use crate::{
    checks::{CheckResult, truncate_message},
    clipboard_injection::ClipboardAction,
    commands::{
        DriverCommand, FailureMode, PointerPosition, RegionSource, ScrollUnit, TouchCommandPhase,
    },
    comparison::Comparison,
    gamepad_injection::{GamepadAction, GamepadSlot},
    injection::{FileDragAction, ImeAction},
    state_handlers::StateOperation,
    status::ActiveWait,
    time_control::TimeControlAction,
    window_control::WindowAction,
};

const CHARACTER_KEYS: [(char, KeyCode); 36] = [
    ('a', KeyCode::KeyA),
    ('b', KeyCode::KeyB),
    ('c', KeyCode::KeyC),
    ('d', KeyCode::KeyD),
    ('e', KeyCode::KeyE),
    ('f', KeyCode::KeyF),
    ('g', KeyCode::KeyG),
    ('h', KeyCode::KeyH),
    ('i', KeyCode::KeyI),
    ('j', KeyCode::KeyJ),
    ('k', KeyCode::KeyK),
    ('l', KeyCode::KeyL),
    ('m', KeyCode::KeyM),
    ('n', KeyCode::KeyN),
    ('o', KeyCode::KeyO),
    ('p', KeyCode::KeyP),
    ('q', KeyCode::KeyQ),
    ('r', KeyCode::KeyR),
    ('s', KeyCode::KeyS),
    ('t', KeyCode::KeyT),
    ('u', KeyCode::KeyU),
    ('v', KeyCode::KeyV),
    ('w', KeyCode::KeyW),
    ('x', KeyCode::KeyX),
    ('y', KeyCode::KeyY),
    ('z', KeyCode::KeyZ),
    ('0', KeyCode::Digit0),
    ('1', KeyCode::Digit1),
    ('2', KeyCode::Digit2),
    ('3', KeyCode::Digit3),
    ('4', KeyCode::Digit4),
    ('5', KeyCode::Digit5),
    ('6', KeyCode::Digit6),
    ('7', KeyCode::Digit7),
    ('8', KeyCode::Digit8),
    ('9', KeyCode::Digit9),
];

/// Maps a typed character to the physical key that produces it, or an unidentified key.
#[must_use]
pub fn key_code_for_character(character: char) -> KeyCode {
    match character {
        ' ' => KeyCode::Space,
        '\n' => KeyCode::Enter,
        other => {
            let lowercase = other.to_ascii_lowercase();
            CHARACTER_KEYS
                .iter()
                .find(|(candidate, _)| *candidate == lowercase)
                .map_or(
                    KeyCode::Unidentified(NativeKeyCode::Unidentified),
                    |(_, key)| *key,
                )
        }
    }
}

/// The unshifted character a letter or digit key produces.
#[must_use]
pub fn character_for_key_code(key_code: KeyCode) -> Option<char> {
    CHARACTER_KEYS
        .iter()
        .find(|(_, candidate)| *candidate == key_code)
        .map(|(character, _)| *character)
}

/// One primitive action the executor performs.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum DriverStep {
    /// Press a key.
    KeyDown {
        /// Physical key.
        key: KeyCode,
        /// Text the key produces.
        text: Option<String>,
    },
    /// Release a key.
    KeyUp {
        /// Physical key.
        key: KeyCode,
    },
    /// Move the cursor.
    MouseMove {
        /// Logical position.
        position: Vec2,
    },
    /// Press a mouse button.
    MouseDown {
        /// Button.
        button: MouseButton,
    },
    /// Release a mouse button.
    MouseUp {
        /// Button.
        button: MouseButton,
    },
    /// Scroll the wheel.
    Scroll {
        /// Unit of the amounts.
        unit: MouseScrollUnit,
        /// Horizontal amount.
        x: f32,
        /// Vertical amount.
        y: f32,
    },
    /// Send a touch event.
    Touch {
        /// Phase.
        phase: TouchPhase,
        /// Logical position.
        position: Vec2,
        /// Finger identifier.
        id: u64,
    },
    /// Send a touch event for a `touch_drag`. The finger is chosen when the drag starts running
    /// and kept for the rest of the drag.
    TouchDrag {
        /// Phase.
        phase: TouchPhase,
        /// Logical position.
        position: Vec2,
        /// The finger the command named, or none to use finger 0 or the lowest free one.
        requested_id: Option<u64>,
    },
    /// Pinch gesture.
    Pinch {
        /// Amount.
        delta: f32,
    },
    /// Rotation gesture.
    Rotate {
        /// Amount.
        delta: f32,
    },
    /// Pan gesture.
    Pan {
        /// Amount.
        delta: Vec2,
    },
    /// Double tap gesture.
    DoubleTap,
    /// Change a fake gamepad.
    Gamepad {
        /// Slot of the gamepad.
        slot: GamepadSlot,
        /// What to change.
        action: GamepadAction,
    },
    /// Capture the primary window.
    Screenshot {
        /// Output path.
        path: String,
        /// `[x, y, width, height]` in logical pixels to keep, or none for the whole window.
        region: Option<[f32; 4]>,
        /// Logical pixels added on every side of `region`.
        padding: f32,
    },
    /// Ask for the primary window to be minimized, restored, or resized.
    Window(WindowAction),
    /// Report that the primary window gained or lost focus.
    Focus {
        /// True when the window gained focus.
        focused: bool,
    },
    /// Report a file hover, drop, or hover cancel.
    FileDrag(FileDragAction),
    /// Report an input method editor event.
    Ime(ImeAction),
    /// Change the real clipboard.
    Clipboard(ClipboardAction),
    /// Block or allow real input.
    RealInput {
        /// True to block real input.
        blocked: bool,
    },
    /// Release everything the driver holds.
    ReleaseAll,
    /// Exit the app.
    Quit,
    /// Make this the current `DriverSeed`.
    SetSeed(u64),
    /// Change the game clock.
    Time(TimeControlAction),
    /// Run the save or load hook.
    State {
        /// Which hook to run.
        operation: StateOperation,
        /// File path handed to the hook.
        path: String,
    },
    /// Run a registered check and record the result.
    Check {
        /// Name the check was registered under.
        check: String,
        /// Input handed to the check.
        arguments: Value,
        /// What the returned value must satisfy: `Ok(None)` accepts any value except null and false, and an error
        /// message fails the check without running it (only a hand-built `Expect` command that
        /// skipped parsing can carry one).
        comparison: Result<Option<Comparison>, String>,
    },
    /// Fill in the placeholders of a `log` text from the registered checks and record the note.
    Log {
        /// The text as written, with check names in braces.
        text: String,
    },
    /// Run a registered check once and record its value without passing or failing.
    ReadCheck {
        /// Name the check was registered under.
        check: String,
        /// Input handed to the check.
        arguments: Value,
    },
    /// Call a Bevy Remote Protocol method in this world and record a failure.
    RemoteCall {
        /// Method name.
        method: String,
        /// Parameters handed to the method.
        parameters: Option<Value>,
    },
    /// Turn the command's targets into pixels, then queue the command's normal steps in front of
    /// everything else. The executor stops for the frame so nothing runs before that happens.
    ResolveTargets(DriverCommand),
    /// Marks the start of one step of a `same_frame` group. A failure in the steps that follow is
    /// reported with this number, and drops the rest of the group.
    GroupStep {
        /// One-based position of the step in the group.
        number: usize,
    },
    /// Stop executing until the next frame so game systems see the steps so far.
    EndFrame,
    /// Skip this many frames.
    WaitFrames(u32),
    /// Skip frames until this many wall-clock seconds have passed.
    WaitSeconds(f32),
    /// Skip frames until the render pipelines in use are compiled, for at most this many
    /// wall-clock seconds.
    WaitUntilDrawn {
        /// Wall-clock seconds before giving up.
        timeout_seconds: f32,
        /// Render frames in a row with nothing compiling that count as drawn.
        settle_frames: u32,
    },
    /// Run a registered check once per frame until it passes or `timeout_seconds` of wall-clock
    /// time have passed, then record one result.
    WaitUntil {
        /// Name the check was registered under.
        check: String,
        /// Input handed to the check.
        arguments: Value,
        /// What the returned value must satisfy, as for [`DriverStep::Check`].
        comparison: Result<Option<Comparison>, String>,
        /// Wall-clock seconds before giving up.
        timeout_seconds: f32,
    },
    /// Remember the pause state, unpause game time for a `step_frames` command, and remember that
    /// it is in flight.
    BeginSteppedFrames,
    /// Restore the pause state from before the `step_frames` command.
    EndSteppedFrames,
    /// The steps up to the matching [`DriverStep::EndCommand`] belong to this command, so a
    /// failure while they run is reported against it.
    #[doc(hidden)]
    BeginCommand(Arc<CommandOrigin>),
    /// The current command has run its last step. It counts as ok unless a failure was reported.
    #[doc(hidden)]
    EndCommand,
    /// Choose what a failure does from here on.
    #[doc(hidden)]
    OnFailure(FailureMode),
}

impl DriverStep {
    fn is_command_marker(&self) -> bool {
        matches!(self, Self::BeginCommand(_) | Self::EndCommand)
    }

    /// Steps that only read the game, so a row of them can run in one frame.
    fn is_instant(&self) -> bool {
        matches!(
            self,
            Self::Check { .. } | Self::ReadCheck { .. } | Self::Log { .. }
        )
    }

    /// Steps an instant run may pass over to reach the next instant step.
    fn is_instant_run_filler(&self) -> bool {
        matches!(
            self,
            Self::BeginCommand(_) | Self::EndCommand | Self::EndFrame
        )
    }
}

/// Where a queued command came from, kept so a failure can name the script line.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOrigin {
    /// Process-wide number of the command, counting from 1.
    pub id: u64,
    /// The script path as given on the command line, or `drive/send`.
    pub source: String,
    /// One-based line in the script file, or none for `drive/send`.
    pub line: Option<usize>,
    /// The command as written: the script line without comment and surrounding blanks, the text
    /// line of a `drive/send` string item, or the compact JSON of an object item.
    pub text: String,
    /// True when the command still runs after a failure that stops the queue.
    pub always: bool,
    /// True for a `wait` command, whose console line shows how long it took.
    pub is_wait: bool,
}

impl CommandOrigin {
    /// Where the command is: `<path>:<line>` for a script, `command <id>` for `drive/send`.
    #[must_use]
    pub fn location(&self) -> String {
        match self.line {
            Some(line) => format!("{}:{line}", self.source),
            None => format!("command {}", self.id),
        }
    }

    /// The start of every failure message: the location, then the original text.
    #[must_use]
    pub fn prefix(&self) -> String {
        format!("{}: {}", self.location(), self.text)
    }
}

/// A command to queue, with where it came from.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SourcedCommand {
    /// The script path as given on the command line, or `drive/send`.
    pub source: String,
    /// One-based line in the script file, or none for `drive/send`.
    pub line: Option<usize>,
    /// The command as written.
    pub text: String,
    /// True when the command still runs after a failure that stops the queue.
    pub always: bool,
    /// The parsed command.
    pub command: DriverCommand,
}

/// The most characters of a command's text that are kept for results, errors, and console lines.
const MAXIMUM_COMMAND_TEXT_CHARACTERS: usize = 1000;

// Counts characters, so the cut never lands inside a multi-byte character. The text is echoed in
// every result and failure message, so a huge `drive/send` item must not be kept whole.
fn capped_command_text(text: String) -> String {
    let Some((cut, _)) = text.char_indices().nth(MAXIMUM_COMMAND_TEXT_CHARACTERS) else {
        return text;
    };
    let cut_characters = text[cut..].chars().count();
    format!(
        "{}\u{2026} ({cut_characters} more characters cut)",
        &text[..cut]
    )
}

fn then_end_frame(step: DriverStep) -> Vec<DriverStep> {
    vec![step, DriverStep::EndFrame]
}

// Connecting must end the frame because `Gamepad` is inserted through commands, so a button
// written in the same frame would be ignored. The others end it like key presses do.
fn gamepad_steps(slot: GamepadSlot, action: GamepadAction) -> Vec<DriverStep> {
    then_end_frame(DriverStep::Gamepad { slot, action })
}

fn bevy_touch_phase(phase: TouchCommandPhase) -> TouchPhase {
    match phase {
        TouchCommandPhase::Started => TouchPhase::Started,
        TouchCommandPhase::Moved => TouchPhase::Moved,
        TouchCommandPhase::Ended => TouchPhase::Ended,
        TouchCommandPhase::Canceled => TouchPhase::Canceled,
    }
}

/// Positions of `frames` evenly spaced moves from `from`, the last exactly at `to`.
fn drag_path(from: Vec2, to: Vec2, frames: u32) -> Vec<Vec2> {
    let frames = frames.max(1);
    (1..=frames)
        .map(|index| {
            if index == frames {
                to
            } else {
                from.lerp(to, index as f32 / frames as f32)
            }
        })
        .collect()
}

fn mouse_drag_steps(from: Vec2, to: Vec2, button: MouseButton, frames: u32) -> Vec<DriverStep> {
    let mut steps = Vec::new();
    steps.extend(then_end_frame(DriverStep::MouseMove { position: from }));
    steps.extend(then_end_frame(DriverStep::MouseDown { button }));
    for position in drag_path(from, to, frames) {
        steps.extend(then_end_frame(DriverStep::MouseMove { position }));
    }
    steps.extend(then_end_frame(DriverStep::MouseUp { button }));
    steps
}

fn touch_drag_steps(from: Vec2, to: Vec2, id: Option<u64>, frames: u32) -> Vec<DriverStep> {
    let touch = |phase, position| DriverStep::TouchDrag {
        phase,
        position,
        requested_id: id,
    };
    let mut steps = Vec::new();
    steps.extend(then_end_frame(touch(TouchPhase::Started, from)));
    for position in drag_path(from, to, frames) {
        steps.extend(then_end_frame(touch(TouchPhase::Moved, position)));
    }
    steps.extend(then_end_frame(touch(TouchPhase::Ended, to)));
    steps
}

fn key_tap_steps(key: KeyCode, text: Option<&str>, hold_frames: u32) -> Vec<DriverStep> {
    let mut steps = vec![DriverStep::KeyDown {
        key,
        text: text.map(str::to_owned),
    }];
    steps.extend(repeat_n(DriverStep::EndFrame, hold_frames.max(1) as usize));
    steps.extend(then_end_frame(DriverStep::KeyUp { key }));
    steps
}

fn type_text_steps(text: &str) -> Vec<DriverStep> {
    text.chars()
        .flat_map(|character| {
            let key = key_code_for_character(character);
            key_tap_steps(key, Some(&character.to_string()), 1)
        })
        .collect()
}

fn click_steps(button: MouseButton, position: Option<Vec2>) -> Vec<DriverStep> {
    let mut steps = Vec::new();
    if let Some(position) = position {
        steps.extend(then_end_frame(DriverStep::MouseMove { position }));
    }
    steps.extend(then_end_frame(DriverStep::MouseDown { button }));
    steps.extend(then_end_frame(DriverStep::MouseUp { button }));
    steps
}

fn pixel_position(x: Option<f32>, y: Option<f32>) -> Option<Vec2> {
    x.zip(y).map(|(x, y)| Vec2::new(x, y))
}

// Parsing guarantees every pointer command has pixels once its targets are resolved. A command
// built by hand without them expands to nothing, because there is nowhere to point.
// The end is `to`, or the start plus `by`; validation guarantees exactly one of them is given.
fn drag_ends(
    from: &PointerPosition,
    to: Option<&PointerPosition>,
    by: Option<[f32; 2]>,
) -> Option<(Vec2, Vec2)> {
    let start = from.pixels()?;
    let end = match (to, by) {
        (Some(end), None) => end.pixels()?,
        (None, Some(offset)) => start + Vec2::from(offset),
        _ => return None,
    };
    Some((start, end))
}

/// Expands one command into primitive steps. Every input step is followed by an
/// [`DriverStep::EndFrame`] so game systems see it for at least one frame.
///
/// A command that still names a target expands to the single step
/// [`DriverStep::ResolveTargets`], because the target's pixels are unknown until it runs.
#[must_use]
pub fn expand_command(command: &DriverCommand) -> Vec<DriverStep> {
    // A drag built in Rust skips parsing, so a missing or doubled end point becomes a failing
    // step, as a hand-built `Expect` with a bad comparison does, instead of expanding to nothing.
    if let Some(problem) = command
        .drag_end_problem()
        .or_else(|| command.same_frame_problem())
    {
        return vec![DriverStep::Check {
            check: command.name().to_owned(),
            arguments: Value::Null,
            comparison: Err(problem),
        }];
    }
    if command.has_targets() {
        return vec![DriverStep::ResolveTargets(command.clone())];
    }
    match command {
        DriverCommand::KeyDown { key, text } => then_end_frame(DriverStep::KeyDown {
            key: *key,
            text: text.clone(),
        }),
        DriverCommand::KeyUp { key } => then_end_frame(DriverStep::KeyUp { key: *key }),
        DriverCommand::KeyTap {
            key,
            text,
            hold_frames,
        } => key_tap_steps(*key, text.as_deref(), *hold_frames),
        DriverCommand::TypeText { text } => type_text_steps(text),
        DriverCommand::MouseMove { x, y, .. } => pixel_position(*x, *y)
            .map_or_else(Vec::new, |position| {
                then_end_frame(DriverStep::MouseMove { position })
            }),
        DriverCommand::MouseDown { button } => {
            then_end_frame(DriverStep::MouseDown { button: *button })
        }
        DriverCommand::MouseUp { button } => {
            then_end_frame(DriverStep::MouseUp { button: *button })
        }
        DriverCommand::Click { button, x, y, .. } => click_steps(*button, pixel_position(*x, *y)),
        DriverCommand::Drag {
            from,
            to,
            by,
            button,
            frames,
        } => drag_ends(from, to.as_ref(), *by).map_or_else(Vec::new, |(from, to)| {
            mouse_drag_steps(from, to, *button, *frames)
        }),
        DriverCommand::Scroll { x, y, unit } => then_end_frame(DriverStep::Scroll {
            unit: match unit {
                ScrollUnit::Line => MouseScrollUnit::Line,
                ScrollUnit::Pixel => MouseScrollUnit::Pixel,
            },
            x: *x,
            y: *y,
        }),
        DriverCommand::Touch {
            phase, x, y, id, ..
        } => pixel_position(*x, *y).map_or_else(Vec::new, |position| {
            then_end_frame(DriverStep::Touch {
                phase: bevy_touch_phase(*phase),
                position,
                id: *id,
            })
        }),
        DriverCommand::TouchDrag {
            from,
            to,
            by,
            id,
            frames,
        } => drag_ends(from, to.as_ref(), *by).map_or_else(Vec::new, |(from, to)| {
            touch_drag_steps(from, to, *id, *frames)
        }),
        DriverCommand::SameFrame { steps } => same_frame_steps(steps),
        DriverCommand::Pinch { delta } => then_end_frame(DriverStep::Pinch { delta: *delta }),
        DriverCommand::Rotate { delta } => then_end_frame(DriverStep::Rotate { delta: *delta }),
        DriverCommand::Pan { x, y } => then_end_frame(DriverStep::Pan {
            delta: Vec2::new(*x, *y),
        }),
        DriverCommand::DoubleTap {} => then_end_frame(DriverStep::DoubleTap),
        DriverCommand::GamepadConnect { gamepad } => {
            gamepad_steps(*gamepad, GamepadAction::Connect)
        }
        DriverCommand::GamepadDisconnect { gamepad } => {
            gamepad_steps(*gamepad, GamepadAction::Disconnect)
        }
        DriverCommand::GamepadSetButton {
            gamepad,
            button,
            value,
        } => gamepad_steps(
            *gamepad,
            GamepadAction::Button {
                button: *button,
                value: *value,
            },
        ),
        DriverCommand::GamepadSetAxis {
            gamepad,
            axis,
            value,
        } => gamepad_steps(
            *gamepad,
            GamepadAction::Axis {
                axis: *axis,
                value: *value,
            },
        ),
        DriverCommand::WaitFrames { frames } => vec![DriverStep::WaitFrames(*frames)],
        DriverCommand::WaitSeconds { seconds } => vec![DriverStep::WaitSeconds(*seconds)],
        // The barrier gives the game one more frame, so the first frame drawn with every
        // pipeline has been presented before the next command runs.
        DriverCommand::WaitUntilDrawn {
            timeout_seconds,
            settle_frames,
        } => then_end_frame(DriverStep::WaitUntilDrawn {
            timeout_seconds: *timeout_seconds,
            settle_frames: *settle_frames,
        }),
        // A target region never gets here: `has_targets` sent it through `ResolveTargets`, which
        // swaps it for pixels first.
        DriverCommand::Screenshot {
            path,
            region,
            padding,
        } => then_end_frame(DriverStep::Screenshot {
            path: path.clone(),
            region: match region {
                Some(RegionSource::Pixels(rectangle)) => Some(*rectangle),
                Some(RegionSource::Target(_)) | None => None,
            },
            padding: *padding,
        }),
        DriverCommand::WindowMinimize {} => {
            then_end_frame(DriverStep::Window(WindowAction::Minimize))
        }
        DriverCommand::WindowRestore {} => {
            then_end_frame(DriverStep::Window(WindowAction::Restore))
        }
        DriverCommand::Resize { width, height } => {
            then_end_frame(DriverStep::Window(WindowAction::Resize {
                width: *width,
                height: *height,
            }))
        }
        DriverCommand::Focus { focused } => then_end_frame(DriverStep::Focus { focused: *focused }),
        DriverCommand::FileHover { path } => then_end_frame(DriverStep::FileDrag(
            FileDragAction::Hover(PathBuf::from(path)),
        )),
        DriverCommand::FileDrop { path } => then_end_frame(DriverStep::FileDrag(
            FileDragAction::Drop(PathBuf::from(path)),
        )),
        DriverCommand::FileHoverCancel {} => {
            then_end_frame(DriverStep::FileDrag(FileDragAction::HoverCancel))
        }
        DriverCommand::ImeEnable {} => then_end_frame(DriverStep::Ime(ImeAction::Enable)),
        DriverCommand::ImePreedit { text, cursor } => {
            then_end_frame(DriverStep::Ime(ImeAction::Preedit {
                value: text.clone(),
                cursor: cursor.map(|[start, end]| (start, end)),
            }))
        }
        DriverCommand::ImeCommit { text } => {
            then_end_frame(DriverStep::Ime(ImeAction::Commit(text.clone())))
        }
        DriverCommand::ImeDisable {} => then_end_frame(DriverStep::Ime(ImeAction::Disable)),
        DriverCommand::ClipboardSet { text } => {
            then_end_frame(DriverStep::Clipboard(ClipboardAction::Set(text.clone())))
        }
        DriverCommand::ClipboardRestore {} => {
            then_end_frame(DriverStep::Clipboard(ClipboardAction::Restore))
        }
        DriverCommand::RealInput { blocked } => {
            then_end_frame(DriverStep::RealInput { blocked: *blocked })
        }
        DriverCommand::ReleaseAll {} => then_end_frame(DriverStep::ReleaseAll),
        DriverCommand::Quit {} => then_end_frame(DriverStep::Quit),
        DriverCommand::OnFailure { action } => then_end_frame(DriverStep::OnFailure(*action)),
        DriverCommand::SetSeed { seed } => then_end_frame(DriverStep::SetSeed(*seed)),
        DriverCommand::TimePause {} => time_steps(TimeControlAction::Pause),
        DriverCommand::TimeResume {} => time_steps(TimeControlAction::Resume),
        DriverCommand::TimeSpeed { factor } => time_steps(TimeControlAction::SetSpeed(*factor)),
        DriverCommand::TimeFixedStep { milliseconds } => time_steps(TimeControlAction::FixedStep {
            milliseconds: *milliseconds,
        }),
        DriverCommand::TimeReal {} => time_steps(TimeControlAction::RealTime),
        // Measured live (2026-11-25, 100 ms fixed step): waiting `frames - 1` advanced only
        // `frames - 1` steps, and stepping 1 frame advanced none, so the wait is the full count.
        DriverCommand::StepFrames { frames } => vec![
            DriverStep::BeginSteppedFrames,
            DriverStep::WaitFrames(*frames),
            DriverStep::EndSteppedFrames,
            DriverStep::EndFrame,
        ],
        DriverCommand::SaveState { path } => state_steps(StateOperation::Save, path),
        DriverCommand::LoadState { path } => state_steps(StateOperation::Load, path),
        // The barrier first lets game systems react to every earlier input before the check reads.
        DriverCommand::Expect {
            check, arguments, ..
        } => vec![
            DriverStep::EndFrame,
            DriverStep::Check {
                check: check.clone(),
                arguments: arguments.clone().unwrap_or_default(),
                comparison: command.expect_comparison(),
            },
        ],
        // The first barrier lets the game react to earlier input before the first evaluation; the
        // last lets game systems see the frame in which the wait ended.
        DriverCommand::WaitUntil {
            check,
            arguments,
            timeout_seconds,
            ..
        } => vec![
            DriverStep::EndFrame,
            DriverStep::WaitUntil {
                check: check.clone(),
                arguments: arguments.clone().unwrap_or_default(),
                comparison: command.expect_comparison(),
                timeout_seconds: *timeout_seconds,
            },
            DriverStep::EndFrame,
        ],
        // The barrier lets game systems react to every earlier input before the checks are read.
        DriverCommand::Log { text } => {
            vec![DriverStep::EndFrame, DriverStep::Log { text: text.clone() }]
        }
        // The barrier lets game systems react to every earlier input before the check is read.
        DriverCommand::Read { check, arguments } => vec![
            DriverStep::EndFrame,
            DriverStep::ReadCheck {
                check: check.clone(),
                arguments: arguments.clone().unwrap_or_default(),
            },
        ],
        // The first barrier lets the game react to earlier input before the call; the last lets
        // game systems see the change next frame.
        DriverCommand::Remote { method, parameters } => vec![
            DriverStep::EndFrame,
            DriverStep::RemoteCall {
                method: method.clone(),
                parameters: parameters.clone(),
            },
            DriverStep::EndFrame,
        ],
    }
}

// Every nested step is single-frame input that expands to one input step and an end of frame, so
// dropping the nested ends and adding one at the last puts all of them in the same frame.
fn same_frame_steps(steps: &[DriverCommand]) -> Vec<DriverStep> {
    let mut expanded = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        expanded.push(DriverStep::GroupStep { number: index + 1 });
        expanded.extend(
            expand_command(step)
                .into_iter()
                .filter(|nested| !matches!(nested, DriverStep::EndFrame)),
        );
    }
    expanded.push(DriverStep::EndFrame);
    expanded
}

fn time_steps(action: TimeControlAction) -> Vec<DriverStep> {
    then_end_frame(DriverStep::Time(action))
}

fn state_steps(operation: StateOperation, path: &str) -> Vec<DriverStep> {
    then_end_frame(DriverStep::State {
        operation,
        path: path.to_owned(),
    })
}

#[derive(Debug, Default)]
struct PendingWait {
    frames_remaining: u32,
    until: Option<Instant>,
    drawn_deadline: Option<Instant>,
    drawn_start_render_frame: u32,
    drawn_settle_frames: u32,
    check: Option<CheckWait>,
    quit_deadline: Option<Instant>,
}

/// The longest a `quit` waits for pending screenshots before it exits anyway.
const QUIT_SCREENSHOT_WAIT: Duration = Duration::from_secs(5);

/// How a `quit` stands after one more frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QuitWaitProgress {
    /// No `quit` is waiting.
    NotWaiting,
    /// Screenshots are still being written and the cap has not passed.
    StillWaiting,
    /// No screenshot is pending, so the app can exit.
    Ready,
    /// The cap passed with screenshots still pending.
    TimedOut,
}

/// One evaluation of a `wait_until` check, for the executor to queue as a world command.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckEvaluation {
    /// Name of the check.
    pub check: String,
    /// Input handed to the check.
    pub arguments: Value,
    /// What the returned value must satisfy; none accepts any value except null and false.
    pub comparison: Option<Comparison>,
    /// [`DriverQueue::generation`] when the wait began; a later clear makes the outcome stale.
    pub generation: u64,
}

/// The state of a `wait_until` wait: its request, deadline, and what the last evaluation said.
#[derive(Debug)]
struct CheckWait {
    check: String,
    arguments: Value,
    comparison: Option<Comparison>,
    timeout_seconds: f32,
    deadline: Instant,
    in_flight: bool,
    // The result of the last evaluation, and whether it failed because the check name is unknown.
    outcome: Option<(CheckResult, bool)>,
    // The latest value that did not satisfy the comparison, or the latest error.
    last: Option<Result<Value, String>>,
}

impl CheckWait {
    fn evaluation(&self, generation: u64) -> CheckEvaluation {
        CheckEvaluation {
            check: self.check.clone(),
            arguments: self.arguments.clone(),
            comparison: self.comparison.clone(),
            generation,
        }
    }

    fn wanted(&self) -> String {
        match &self.comparison {
            None => self.check.clone(),
            Some(comparison @ Comparison::Equals(_)) => format!("{} == {comparison}", self.check),
            Some(comparison) => format!("{} {comparison}", self.check),
        }
    }

    fn unknown_check_result(&self, error: &str) -> CheckResult {
        let message = format!("wait_until {}: {error}", self.wanted());
        CheckResult {
            check: self.check.clone(),
            passed: false,
            value: None,
            message: Some(truncate_message(&message)),
        }
    }

    fn timed_out_result(self) -> CheckResult {
        let wanted = self.wanted();
        let bare = self.comparison.is_none();
        let (value, last) = match self.last {
            Some(Ok(value)) => {
                let mut last = format!("last value {value}");
                if bare && matches!(value, Value::Null | Value::Bool(false)) {
                    last.push_str(
                        "; a bare wait_until ends only on a value other than null or false; \
                         add a comparison such as == false to wait for false",
                    );
                }
                (Some(value), last)
            }
            Some(Err(error)) => (None, format!("last error: {error}")),
            None => (None, "the check never ran".to_owned()),
        };
        let message = format!(
            "wait_until {wanted}: timed out after {}s; {last}",
            self.timeout_seconds
        );
        CheckResult {
            check: self.check,
            passed: false,
            value,
            message: Some(truncate_message(&message)),
        }
    }
}

/// How a `wait_until` wait stands after one more frame.
#[derive(Debug, Clone, PartialEq)]
pub enum CheckWaitProgress {
    /// No `wait_until` wait is active.
    NotWaiting,
    /// An evaluation is still running, so the wait goes on.
    StillWaiting,
    /// The previous evaluation did not pass and time is left: queue this evaluation, and the wait
    /// goes on.
    Evaluate(CheckEvaluation),
    /// The check passed, so the wait ended.
    Passed(CheckResult),
    /// No check has this name, so the wait ended at once with this failed result instead of
    /// retrying until the deadline.
    UnknownCheck(CheckResult),
    /// The deadline passed before the check did, so the wait ended with this failed result.
    TimedOut(CheckResult),
}

/// How a `wait_until_drawn` wait stands after one more frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawnWaitProgress {
    /// No `wait_until_drawn` wait is active.
    NotWaiting,
    /// Pipelines are still compiling and the deadline has not passed.
    StillWaiting,
    /// The game is drawn, so the wait ended.
    Drawn,
    /// The deadline passed before the game was drawn, so the wait ended.
    TimedOut,
}

/// Steps waiting to run, plus the wait the executor is currently serving.
#[derive(Resource, Debug, Default)]
pub struct DriverQueue {
    steps: VecDeque<DriverStep>,
    // How many of `steps` are not command markers; every change to `steps` goes through the
    // helpers below so `step_count` needs no scan.
    counted_steps: usize,
    wait: PendingWait,
    stepping_frames: bool,
    generation: u64,
    resolution_in_flight: bool,
    last_command_id: u64,
    // Set once a stop involved a launch script. Every later stop appends the `quit` again,
    // because a stop drops the steps of the run's earlier `quit`.
    quit_pending: bool,
    // The finger of the `touch_drag` that is running, chosen when its first step ran.
    drag_finger: DragFinger,
}

/// The finger a running `touch_drag` uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum DragFinger {
    /// No drag is running, or its start failed, so its other steps do nothing.
    #[default]
    Idle,
    /// The drag runs with this finger.
    Active(u64),
}

impl DriverQueue {
    /// The finger of the running `touch_drag`.
    pub(crate) fn drag_finger(&self) -> DragFinger {
        self.drag_finger
    }

    /// Remembers the finger of the running `touch_drag`.
    pub(crate) fn set_drag_finger(&mut self, finger: DragFinger) {
        self.drag_finger = finger;
    }

    fn push_back_step(&mut self, step: DriverStep) {
        self.counted_steps += usize::from(!step.is_command_marker());
        self.steps.push_back(step);
    }

    fn push_front_step(&mut self, step: DriverStep) {
        self.counted_steps += usize::from(!step.is_command_marker());
        self.steps.push_front(step);
    }

    fn extend_back_steps(&mut self, steps: impl IntoIterator<Item = DriverStep>) {
        for step in steps {
            self.push_back_step(step);
        }
    }

    fn clear_steps(&mut self) {
        self.steps.clear();
        self.counted_steps = 0;
    }

    /// Starts a `quit` that waits for pending screenshots, giving up after 5 seconds from `now`.
    pub(crate) fn begin_quit_wait(&mut self, now: Instant) {
        self.wait.quit_deadline = Some(now.checked_add(QUIT_SCREENSHOT_WAIT).unwrap_or(now));
    }

    /// Checks an active `quit` wait against whether screenshots are still pending.
    pub(crate) fn poll_quit_wait(
        &mut self,
        now: Instant,
        screenshots_pending: bool,
    ) -> QuitWaitProgress {
        let Some(deadline) = self.wait.quit_deadline else {
            return QuitWaitProgress::NotWaiting;
        };
        if screenshots_pending && now < deadline {
            return QuitWaitProgress::StillWaiting;
        }
        self.wait.quit_deadline = None;
        if screenshots_pending {
            QuitWaitProgress::TimedOut
        } else {
            QuitWaitProgress::Ready
        }
    }

    /// Appends the expansion of every command, each between a begin and an end marker that carry
    /// where the command came from, and returns the new commands' ids in order.
    pub(crate) fn enqueue_sourced_commands(
        &mut self,
        commands: impl IntoIterator<Item = SourcedCommand>,
    ) -> Vec<u64> {
        let mut ids = Vec::new();
        for sourced in commands {
            self.last_command_id += 1;
            ids.push(self.last_command_id);
            let origin = Arc::new(CommandOrigin {
                is_wait: sourced.command.is_wait(),
                id: self.last_command_id,
                source: sourced.source,
                line: sourced.line,
                text: capped_command_text(sourced.text),
                always: sourced.always,
            });
            self.push_back_step(DriverStep::BeginCommand(origin));
            self.extend_back_steps(expand_command(&sourced.command));
            self.push_back_step(DriverStep::EndCommand);
        }
        ids
    }

    /// The id of the latest command ever queued, or 0 when none was.
    pub(crate) fn last_command_id(&self) -> u64 {
        self.last_command_id
    }

    /// Every queued command that has not started, in queue order.
    pub(crate) fn queued_command_origins(&self) -> Vec<Arc<CommandOrigin>> {
        self.steps
            .iter()
            .filter_map(|step| match step {
                DriverStep::BeginCommand(origin) => Some(Arc::clone(origin)),
                _ => None,
            })
            .collect()
    }

    /// Drops every queued command that is not marked `always`, including what is left of the
    /// failed command, and returns the dropped commands in order. Everything the driver holds is
    /// released first, as `clear_and_release_all` does, and the commands marked `always` run after
    /// that. When the failed command, or any command the stop drops or keeps, came from a launch
    /// script, a `quit` ends the queue so the run exits by itself, and every later stop appends
    /// it again.
    pub(crate) fn stop_after_failure(
        &mut self,
        failed_from_script: bool,
    ) -> Vec<Arc<CommandOrigin>> {
        self.quit_pending |= failed_from_script;
        let was_stepping_frames = std::mem::take(&mut self.stepping_frames);
        let queued = std::mem::take(&mut self.steps);
        self.counted_steps = 0;
        self.generation = self.generation.wrapping_add(1);
        self.wait = PendingWait::default();
        self.drag_finger = DragFinger::Idle;
        self.push_back_step(DriverStep::ReleaseAll);
        if was_stepping_frames {
            self.push_back_step(DriverStep::Time(TimeControlAction::EndFrameStepping));
        }
        self.push_back_step(DriverStep::EndFrame);
        let mut skipped = Vec::new();
        // Steps before the first begin marker are the rest of the failed command.
        let mut keeping = false;
        for step in queued {
            if let DriverStep::BeginCommand(origin) = &step {
                self.quit_pending |= origin.line.is_some();
                keeping = origin.always;
                if !keeping {
                    skipped.push(Arc::clone(origin));
                }
            }
            if keeping {
                self.push_back_step(step);
            }
        }
        if self.quit_pending {
            // The quit always comes last, and only once.
            let before = self.steps.len();
            self.steps.retain(|step| *step != DriverStep::Quit);
            // `Quit` is not a marker, so each one removed was counted.
            self.counted_steps -= before - self.steps.len();
            self.extend_back_steps(then_end_frame(DriverStep::Quit));
        }
        skipped
    }

    /// The first queued command that came from a script line and has not started, or none when
    /// no such command is left. The `quit` the driver adds at the end of a script has no line, so
    /// it never counts.
    pub(crate) fn next_script_command(&self) -> Option<Arc<CommandOrigin>> {
        self.steps.iter().find_map(|step| match step {
            DriverStep::BeginCommand(origin) if origin.line.is_some() => Some(Arc::clone(origin)),
            _ => None,
        })
    }

    /// Records that a target resolution was queued and has not run yet, so the queue is not idle
    /// even though the command's steps are not queued yet.
    pub fn begin_target_resolution(&mut self) {
        self.resolution_in_flight = true;
    }

    /// Records that the queued target resolution ran, whether it pushed steps, failed, or found
    /// the queue cleared.
    pub fn finish_target_resolution(&mut self) {
        self.resolution_in_flight = false;
    }

    /// Counts how many times the queue was cleared. A deferred action that captured the number
    /// when it was queued can tell, when it runs, that a clear happened in between.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Puts `steps` before everything already queued, keeping their order.
    pub fn push_steps_to_front(&mut self, steps: Vec<DriverStep>) {
        for step in steps.into_iter().rev() {
            self.push_front_step(step);
        }
    }

    /// Appends the expansion of every command.
    pub fn enqueue_commands<'a>(&mut self, commands: impl IntoIterator<Item = &'a DriverCommand>) {
        for command in commands {
            self.extend_back_steps(expand_command(command));
        }
    }

    /// Drops every pending step and wait, then queues a release of everything held.
    ///
    /// When a `step_frames` command has unpaused time and not yet restored it, the queue also
    /// restores the pause state from before the command.
    pub fn clear_and_release_all(&mut self) {
        let was_stepping_frames = std::mem::take(&mut self.stepping_frames);
        self.clear_steps();
        self.generation = self.generation.wrapping_add(1);
        self.wait = PendingWait::default();
        self.quit_pending = false;
        self.drag_finger = DragFinger::Idle;
        self.push_back_step(DriverStep::ReleaseAll);
        if was_stepping_frames {
            self.push_back_step(DriverStep::Time(TimeControlAction::EndFrameStepping));
        }
        self.push_back_step(DriverStep::EndFrame);
    }

    /// Clears like `clear_and_release_all`, but a run that belongs to a launch script still ends:
    /// when the queue held a script line command, a `quit` from a script source, or a pending
    /// `quit`, or when the `running` command came from a script line, or is a script `quit` that
    /// already waits for screenshots, a `quit` is queued after the release.
    pub(crate) fn clear_keeping_script_quit(&mut self, running: Option<&CommandOrigin>) {
        // A `quit` that came from `drive/send` is cancelled by the clear, as in a live run.
        let running_from_script_source =
            running.is_some_and(|origin| origin.source != crate::remote::SEND_SOURCE);
        let running_from_script = running.is_some_and(|origin| origin.line.is_some())
            || (running_from_script_source && self.wait.quit_deadline.is_some());
        let mut from_script_source = running_from_script_source;
        let mut queued_script_part = false;
        for step in &self.steps {
            match step {
                DriverStep::BeginCommand(origin) => {
                    from_script_source = origin.source != crate::remote::SEND_SOURCE;
                    queued_script_part |= origin.line.is_some();
                }
                DriverStep::Quit => queued_script_part |= from_script_source,
                _ => {}
            }
        }
        // `quit_pending` is only set by a stop that involved a launch script.
        let ends_the_run = running_from_script || self.quit_pending || queued_script_part;
        self.clear_and_release_all();
        if ends_the_run {
            self.quit_pending = true;
            self.extend_back_steps(then_end_frame(DriverStep::Quit));
        }
    }

    /// True when the running command has nothing left but its `quit`: the `quit` already waits for
    /// screenshots, or only the `quit` step (and frame ends) remain before the next command.
    pub(crate) fn running_command_only_quits(&self) -> bool {
        if self.wait.quit_deadline.is_some() {
            return true;
        }
        let mut remaining = self
            .steps
            .iter()
            .take_while(|step| !matches!(step, DriverStep::BeginCommand(_)))
            .filter(|step| **step != DriverStep::EndFrame)
            .peekable();
        remaining.peek().is_some() && remaining.all(|step| *step == DriverStep::Quit)
    }

    /// Records whether a `step_frames` command has unpaused time and not yet paused it again.
    pub fn set_stepping_frames(&mut self, stepping_frames: bool) {
        self.stepping_frames = stepping_frames;
    }

    /// Number of steps not yet run. The markers that carry a command's origin do not count.
    #[must_use]
    pub fn step_count(&self) -> usize {
        self.counted_steps
    }

    /// True when no step is pending, no target resolution is in flight, and no wait is active.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.steps.is_empty()
            && !self.resolution_in_flight
            && self.wait.frames_remaining == 0
            && self.wait.until.is_none()
            && self.wait.drawn_deadline.is_none()
            && self.wait.check.is_none()
            && self.wait.quit_deadline.is_none()
    }

    /// Removes and returns the next step.
    pub fn pop_next_step(&mut self) -> Option<DriverStep> {
        let step = self.steps.pop_front()?;
        self.counted_steps -= usize::from(!step.is_command_marker());
        Some(step)
    }

    /// True when the next step is a `Check`, `ReadCheck`, or `Log`.
    pub(crate) fn front_is_instant(&self) -> bool {
        self.steps.front().is_some_and(DriverStep::is_instant)
    }

    /// Pops the next step when it belongs to a row of instant steps: an instant step, an
    /// `EndCommand`, or a `BeginCommand` or `EndFrame` that is followed (past more such steps) by
    /// an instant step.
    pub(crate) fn pop_instant_run_step(&mut self) -> Option<DriverStep> {
        let continues = match self.steps.front()? {
            DriverStep::EndCommand => true,
            step if step.is_instant() => true,
            step if step.is_instant_run_filler() => self
                .steps
                .iter()
                .find(|step| !step.is_instant_run_filler())
                .is_some_and(DriverStep::is_instant),
            _ => false,
        };
        if continues {
            self.pop_next_step()
        } else {
            None
        }
    }

    /// Starts skipping frames. Returns false when `frames` is zero and no wait is needed.
    ///
    /// The frame that calls this counts as the first waited frame.
    pub fn begin_frame_wait(&mut self, frames: u32) -> bool {
        self.wait.frames_remaining = frames.saturating_sub(1);
        frames > 0
    }

    /// Starts waiting `seconds` of wall-clock time from `now`. Returns false when `seconds` is
    /// zero or negative, and no wait is needed. Parsing caps `seconds` at 3600, so the deadline
    /// always fits; a value that still cannot be represented is a caller bug.
    pub fn begin_timed_wait(&mut self, now: Instant, seconds: f32) -> bool {
        if seconds <= 0.0 {
            return false;
        }
        let Some(until) = Duration::try_from_secs_f32(seconds)
            .ok()
            .and_then(|length| now.checked_add(length))
        else {
            return false;
        };
        self.wait.until = Some(until);
        true
    }

    /// Starts waiting until the game is drawn, giving up `timeout_seconds` of wall-clock time
    /// after `now`. Parsing caps the timeout at 3600 seconds, so the deadline always fits.
    ///
    /// The wait ends once `settle_frames` render frames in a row were quiet (see
    /// [`RenderReadiness::quiet_render_frames`](crate::RenderReadiness::quiet_render_frames)).
    /// `render_frame` is the render frame counter now; the wait needs more than `settle_frames`
    /// render frames after it, so a quiet run left over from before the command (such as before
    /// a `load_state`) cannot end it.
    pub fn begin_drawn_wait(
        &mut self,
        now: Instant,
        timeout_seconds: f32,
        settle_frames: u32,
        render_frame: u32,
    ) {
        self.wait.drawn_start_render_frame = render_frame;
        self.wait.drawn_settle_frames = settle_frames;
        let length = Duration::try_from_secs_f32(timeout_seconds).unwrap_or(Duration::ZERO);
        let deadline = now.checked_add(length).unwrap_or(now);
        self.wait.drawn_deadline = Some(deadline);
    }

    /// Checks an active `wait_until_drawn` wait against the latest render state. Read
    /// `render_frame` before `quiet_render_frames`.
    pub fn poll_drawn_wait(
        &mut self,
        now: Instant,
        render_frame: u32,
        quiet_render_frames: u32,
    ) -> DrawnWaitProgress {
        let Some(deadline) = self.wait.drawn_deadline else {
            return DrawnWaitProgress::NotWaiting;
        };
        let settle_frames = self.wait.drawn_settle_frames;
        let render_frames_since_start =
            render_frame.wrapping_sub(self.wait.drawn_start_render_frame);
        let progress =
            if quiet_render_frames >= settle_frames && render_frames_since_start > settle_frames {
                DrawnWaitProgress::Drawn
            } else if now >= deadline {
                DrawnWaitProgress::TimedOut
            } else {
                return DrawnWaitProgress::StillWaiting;
            };
        self.wait.drawn_deadline = None;
        progress
    }

    /// Starts a `wait_until` wait that gives up `timeout_seconds` of wall-clock time after `now`,
    /// and returns its first evaluation, which the caller must queue. Parsing caps the timeout at
    /// 3600 seconds, so the deadline always fits.
    pub fn begin_check_wait(
        &mut self,
        now: Instant,
        check: String,
        arguments: Value,
        comparison: Option<Comparison>,
        timeout_seconds: f32,
    ) -> CheckEvaluation {
        let length = Duration::try_from_secs_f32(timeout_seconds).unwrap_or(Duration::ZERO);
        let wait = CheckWait {
            check,
            arguments,
            comparison,
            timeout_seconds,
            deadline: now.checked_add(length).unwrap_or(now),
            in_flight: true,
            outcome: None,
            last: None,
        };
        let evaluation = wait.evaluation(self.generation);
        self.wait.check = Some(wait);
        evaluation
    }

    /// Stores the outcome of a queued `wait_until` evaluation for the next
    /// [`poll_check_wait`](Self::poll_check_wait). An outcome from before a clear (a different
    /// `generation`), or one that arrives when no evaluation is in flight, is dropped.
    pub fn record_check_evaluation(&mut self, generation: u64, result: CheckResult) {
        self.store_check_outcome(generation, result, false);
    }

    /// Like [`record_check_evaluation`](Self::record_check_evaluation), for an evaluation that
    /// failed because no check has the wait's name. The next poll ends the wait with a failure
    /// instead of retrying, because the name cannot start to exist by waiting.
    pub fn record_unknown_check_evaluation(&mut self, generation: u64, error: &str) {
        let result = CheckResult {
            check: String::new(),
            passed: false,
            value: None,
            message: Some(error.to_owned()),
        };
        self.store_check_outcome(generation, result, true);
    }

    fn store_check_outcome(&mut self, generation: u64, result: CheckResult, unknown_check: bool) {
        if generation != self.generation {
            return;
        }
        let Some(wait) = self.wait.check.as_mut().filter(|wait| wait.in_flight) else {
            return;
        };
        wait.in_flight = false;
        wait.outcome = Some((result, unknown_check));
    }

    /// Reads the outcome of the last evaluation of an active `wait_until` wait, and decides
    /// whether the wait passed, timed out, or needs another evaluation. Never asks for a second
    /// evaluation while one is in flight.
    pub fn poll_check_wait(&mut self, now: Instant) -> CheckWaitProgress {
        let Some(mut wait) = self.wait.check.take() else {
            return CheckWaitProgress::NotWaiting;
        };
        if let Some((result, unknown_check)) = wait.outcome.take() {
            if unknown_check {
                let error = result.message.unwrap_or_default();
                return CheckWaitProgress::UnknownCheck(wait.unknown_check_result(&error));
            }
            if result.passed {
                return CheckWaitProgress::Passed(result);
            }
            wait.last = Some(match result.value {
                Some(value) => Ok(value),
                None => Err(result.message.unwrap_or_default()),
            });
        }
        if wait.in_flight {
            self.wait.check = Some(wait);
            return CheckWaitProgress::StillWaiting;
        }
        if now >= wait.deadline {
            return CheckWaitProgress::TimedOut(wait.timed_out_result());
        }
        wait.in_flight = true;
        let evaluation = wait.evaluation(self.generation);
        self.wait.check = Some(wait);
        CheckWaitProgress::Evaluate(evaluation)
    }

    /// Describes the wait that holds the queue back at `now`, or none when nothing waits.
    ///
    /// The executor starts a wait only after the previous one ended, so one wait is active at a
    /// time. If several fields were ever set, the first of `wait_until`, `wait_until_drawn`,
    /// `quit`, `wait_seconds`, and `wait_frames` is reported, because the first three end by
    /// outside events and hold the queue longest. The `text` field is left empty; the status
    /// fills it from the active command.
    #[must_use]
    pub fn active_wait(&self, now: Instant) -> Option<ActiveWait> {
        let seconds_until =
            |deadline: Instant| deadline.saturating_duration_since(now).as_secs_f32();
        let mut wait = ActiveWait {
            command: String::new(),
            text: None,
            check: None,
            wanted: None,
            seconds_left: None,
            frames_left: None,
            last_value: None,
            last_error: None,
        };
        if let Some(check) = &self.wait.check {
            wait.command = "wait_until".to_owned();
            wait.check = Some(check.check.clone());
            wait.wanted = Some(check.wanted());
            wait.seconds_left = Some(seconds_until(check.deadline));
            match &check.last {
                Some(Ok(value)) => wait.last_value = Some(value.clone()),
                Some(Err(error)) => wait.last_error = Some(error.clone()),
                None => {}
            }
        } else if let Some(deadline) = self.wait.drawn_deadline {
            wait.command = "wait_until_drawn".to_owned();
            wait.seconds_left = Some(seconds_until(deadline));
        } else if let Some(deadline) = self.wait.quit_deadline {
            wait.command = "quit".to_owned();
            wait.seconds_left = Some(seconds_until(deadline));
        } else if let Some(until) = self.wait.until {
            wait.command = "wait_seconds".to_owned();
            wait.seconds_left = Some(seconds_until(until));
        } else if self.wait.frames_remaining > 0 {
            wait.command = "wait_frames".to_owned();
            wait.frames_left = Some(self.wait.frames_remaining);
        } else {
            return None;
        }
        Some(wait)
    }

    /// Advances an active wait by one frame and reports whether the executor must stay idle.
    pub fn is_still_waiting(&mut self, now: Instant) -> bool {
        if self.wait.frames_remaining > 0 {
            self.wait.frames_remaining -= 1;
            return true;
        }
        if let Some(until) = self.wait.until {
            if now < until {
                return true;
            }
            self.wait.until = None;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{commands::parse_command_text, render_readiness::SETTLED_RENDER_FRAMES};

    #[test]
    fn long_command_text_is_cut_on_a_character_boundary_with_a_marker() {
        let short = "x".repeat(MAXIMUM_COMMAND_TEXT_CHARACTERS);
        assert_eq!(capped_command_text(short.clone()), short);
        let kept = "\u{e9}".repeat(MAXIMUM_COMMAND_TEXT_CHARACTERS);
        let long = format!("{kept}{}", "y".repeat(25));
        assert_eq!(
            capped_command_text(long),
            format!("{kept}\u{2026} (25 more characters cut)")
        );
    }

    #[test]
    fn queued_commands_keep_only_the_capped_text() {
        let mut queue = DriverQueue::default();
        queue.enqueue_sourced_commands([SourcedCommand {
            source: "drive/send".to_owned(),
            line: None,
            text: "z".repeat(5000),
            always: false,
            command: DriverCommand::Quit {},
        }]);
        let origins = queue.queued_command_origins();
        assert!(origins[0].text.ends_with("(4000 more characters cut)"));
    }

    fn scanned_step_count(queue: &DriverQueue) -> usize {
        queue
            .steps
            .iter()
            .filter(|step| !step.is_command_marker())
            .count()
    }

    #[test]
    fn the_running_step_count_matches_a_full_scan_after_every_queue_operation() {
        let mut queue = DriverQueue::default();
        let sourced = |line: Option<usize>, always: bool, text: &str| SourcedCommand {
            source: "scripts/test.drive".to_owned(),
            line,
            text: text.to_owned(),
            always,
            command: parse_command_text(text).expect("command should parse"),
        };
        let check = |queue: &DriverQueue| {
            assert_eq!(queue.step_count(), scanned_step_count(queue));
        };
        check(&queue);
        queue.enqueue_sourced_commands([
            sourced(Some(1), false, r#"{"command":"key_tap","key":"KeyA"}"#),
            sourced(Some(2), true, r#"{"command":"quit"}"#),
            sourced(Some(3), false, r#"{"command":"key_tap","key":"KeyB"}"#),
        ]);
        check(&queue);
        queue.push_steps_to_front(vec![DriverStep::EndFrame, DriverStep::Quit]);
        check(&queue);
        queue.enqueue_commands(&[parse_command_text(r#"{"command":"quit"}"#).expect("parses")]);
        check(&queue);
        queue.pop_next_step();
        queue.pop_next_step();
        check(&queue);
        queue.stop_after_failure(true);
        check(&queue);
        queue.clear_keeping_script_quit(None);
        check(&queue);
        while queue.pop_next_step().is_some() {
            check(&queue);
        }
        assert_eq!(queue.step_count(), 0);
        queue.enqueue_sourced_commands([sourced(None, false, r#"{"command":"quit"}"#)]);
        queue.clear_and_release_all();
        check(&queue);
        assert_eq!(queue.step_count(), 2);
    }

    fn expand(text: &str) -> Vec<DriverStep> {
        expand_command(&parse_command_text(text).expect("command should parse"))
    }

    #[test]
    fn key_tap_has_down_barriers_up_barrier() {
        let steps = expand(r#"{"command":"key_tap","key":"KeyA","hold_frames":3}"#);
        assert_eq!(
            steps,
            vec![
                DriverStep::KeyDown {
                    key: KeyCode::KeyA,
                    text: None
                },
                DriverStep::EndFrame,
                DriverStep::EndFrame,
                DriverStep::EndFrame,
                DriverStep::KeyUp { key: KeyCode::KeyA },
                DriverStep::EndFrame,
            ]
        );
    }

    #[test]
    fn drag_moves_evenly_and_ends_exactly_at_target() {
        let steps = expand(r#"{"command":"drag","from":[0,0],"to":[100,50],"frames":4}"#);
        let moves: Vec<Vec2> = steps
            .iter()
            .filter_map(|step| match step {
                DriverStep::MouseMove { position } => Some(*position),
                _ => None,
            })
            .collect();
        assert_eq!(moves.len(), 5);
        assert_eq!(moves[0], Vec2::ZERO);
        assert_eq!(moves[1], Vec2::new(25.0, 12.5));
        assert_eq!(moves[4], Vec2::new(100.0, 50.0));
        let down = steps
            .iter()
            .position(|step| matches!(step, DriverStep::MouseDown { .. }));
        let up = steps
            .iter()
            .position(|step| matches!(step, DriverStep::MouseUp { .. }));
        assert!(down < up);
        assert_eq!(steps.last(), Some(&DriverStep::EndFrame));
    }

    #[test]
    fn drag_by_ends_at_the_start_plus_the_offset() {
        let by_steps = expand(r#"{"command":"drag","from":[10,20],"by":[100,50],"frames":4}"#);
        let to_steps = expand(r#"{"command":"drag","from":[10,20],"to":[110,70],"frames":4}"#);
        assert_eq!(by_steps, to_steps);
        let touch_by = expand(r#"{"command":"touch_drag","from":[1,1],"by":[2,2],"id":7}"#);
        let touch_to = expand(r#"{"command":"touch_drag","from":[1,1],"to":[3,3],"id":7}"#);
        assert_eq!(touch_by, touch_to);
    }

    #[test]
    fn a_hand_built_drag_without_one_end_point_expands_to_a_failing_step() {
        for (to, by) in [
            (None, None),
            (Some(PointerPosition::Pixels([1.0, 1.0])), Some([1.0, 1.0])),
        ] {
            let command = DriverCommand::Drag {
                from: PointerPosition::Pixels([0.0, 0.0]),
                to,
                by,
                button: MouseButton::Left,
                frames: 4,
            };
            let steps = expand_command(&command);
            assert!(
                matches!(
                    steps.as_slice(),
                    [DriverStep::Check {
                        comparison: Err(_),
                        ..
                    }]
                ),
                "{steps:?}"
            );
        }
    }

    #[test]
    fn touch_drag_starts_moves_and_ends() {
        let steps = expand(r#"{"command":"touch_drag","from":[1,1],"to":[3,3],"frames":2,"id":7}"#);
        let phases: Vec<TouchPhase> = steps
            .iter()
            .filter_map(|step| match step {
                DriverStep::TouchDrag {
                    phase,
                    requested_id: Some(7),
                    ..
                } => Some(*phase),
                _ => None,
            })
            .collect();
        assert_eq!(
            phases,
            vec![
                TouchPhase::Started,
                TouchPhase::Moved,
                TouchPhase::Moved,
                TouchPhase::Ended
            ]
        );
    }

    #[test]
    fn click_with_position_moves_first() {
        let steps = expand(r#"{"command":"click","x":5,"y":6}"#);
        assert_eq!(
            steps.first(),
            Some(&DriverStep::MouseMove {
                position: Vec2::new(5.0, 6.0)
            })
        );
        assert_eq!(steps.len(), 6);
    }

    #[test]
    fn a_same_frame_group_sends_every_input_before_one_end_of_frame() {
        let steps = expand(
            r#"{"command":"same_frame","steps":[
                {"command":"mouse_move","x":400,"y":300},
                {"command":"mouse_up"},
                {"command":"key_down","key":"Space"}]}"#,
        );
        assert_eq!(
            steps,
            vec![
                DriverStep::GroupStep { number: 1 },
                DriverStep::MouseMove {
                    position: Vec2::new(400.0, 300.0)
                },
                DriverStep::GroupStep { number: 2 },
                DriverStep::MouseUp {
                    button: MouseButton::Left
                },
                DriverStep::GroupStep { number: 3 },
                DriverStep::KeyDown {
                    key: KeyCode::Space,
                    text: None
                },
                DriverStep::EndFrame,
            ]
        );
    }

    #[test]
    fn a_same_frame_group_with_a_target_resolves_before_any_step_runs() {
        let steps = expand(
            r#"{"command":"same_frame","steps":[
                {"command":"mouse_move","at":{"target":"cell","column":1}},
                {"command":"mouse_up"}]}"#,
        );
        assert!(
            matches!(steps.as_slice(), [DriverStep::ResolveTargets(_)]),
            "{steps:?}"
        );
    }

    #[test]
    fn a_hand_built_same_frame_group_with_a_wait_expands_to_a_failing_step() {
        let command = DriverCommand::SameFrame {
            steps: vec![DriverCommand::WaitFrames { frames: 2 }],
        };
        let steps = expand_command(&command);
        assert!(
            matches!(
                steps.as_slice(),
                [DriverStep::Check {
                    comparison: Err(_),
                    ..
                }]
            ),
            "{steps:?}"
        );
    }

    #[test]
    fn type_text_maps_characters_to_keys_one_frame_each() {
        let steps = expand(r#"{"command":"type_text","text":"Ab 1\n!"}"#);
        let downs: Vec<(KeyCode, Option<String>)> = steps
            .iter()
            .filter_map(|step| match step {
                DriverStep::KeyDown { key, text } => Some((*key, text.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            downs,
            vec![
                (KeyCode::KeyA, Some("A".to_owned())),
                (KeyCode::KeyB, Some("b".to_owned())),
                (KeyCode::Space, Some(" ".to_owned())),
                (KeyCode::Digit1, Some("1".to_owned())),
                (KeyCode::Enter, Some("\n".to_owned())),
                (
                    KeyCode::Unidentified(NativeKeyCode::Unidentified),
                    Some("!".to_owned())
                ),
            ]
        );
        assert_eq!(steps.len(), downs.len() * 4);
    }

    #[test]
    fn step_frames_resumes_waits_then_pauses() {
        assert_eq!(
            expand(r#"{"command":"step_frames","frames":3}"#),
            vec![
                DriverStep::BeginSteppedFrames,
                DriverStep::WaitFrames(3),
                DriverStep::EndSteppedFrames,
                DriverStep::EndFrame,
            ]
        );
    }

    #[test]
    fn seed_time_and_state_commands_end_with_a_barrier() {
        assert_eq!(
            expand(r#"{"command":"set_seed","seed":9}"#),
            vec![DriverStep::SetSeed(9), DriverStep::EndFrame]
        );
        assert_eq!(
            expand(r#"{"command":"time_fixed_step","milliseconds":20}"#),
            vec![
                DriverStep::Time(TimeControlAction::FixedStep { milliseconds: 20.0 }),
                DriverStep::EndFrame
            ]
        );
        assert_eq!(
            expand(r#"{"command":"time_speed","factor":2}"#),
            vec![
                DriverStep::Time(TimeControlAction::SetSpeed(2.0)),
                DriverStep::EndFrame
            ]
        );
        assert_eq!(
            expand(r#"{"command":"load_state","path":"slot.txt"}"#),
            vec![
                DriverStep::State {
                    operation: StateOperation::Load,
                    path: "slot.txt".to_owned()
                },
                DriverStep::EndFrame
            ]
        );
    }

    #[test]
    fn expect_ends_the_frame_before_the_check() {
        assert_eq!(
            expand(r#"{"command":"expect","check":"hp","equals":3}"#),
            vec![
                DriverStep::EndFrame,
                DriverStep::Check {
                    check: "hp".to_owned(),
                    arguments: Value::Null,
                    comparison: Ok(Some(Comparison::Equals(Value::from(3)))),
                }
            ]
        );
    }

    #[test]
    fn read_ends_the_frame_before_it_reads() {
        assert_eq!(
            expand(r#"{"command":"read","check":"hp"}"#),
            vec![
                DriverStep::EndFrame,
                DriverStep::ReadCheck {
                    check: "hp".to_owned(),
                    arguments: Value::Null,
                }
            ]
        );
    }

    #[test]
    fn remote_ends_the_frame_before_and_after_the_call() {
        assert_eq!(
            expand(r#"{"command":"remote","method":"game/set","params":{"a":1}}"#),
            vec![
                DriverStep::EndFrame,
                DriverStep::RemoteCall {
                    method: "game/set".to_owned(),
                    parameters: Some(serde_json::json!({"a": 1})),
                },
                DriverStep::EndFrame
            ]
        );
    }

    #[test]
    fn window_commands_end_with_a_barrier() {
        assert_eq!(
            expand(r#"{"command":"window_minimize"}"#),
            vec![
                DriverStep::Window(WindowAction::Minimize),
                DriverStep::EndFrame
            ]
        );
        assert_eq!(
            expand(r#"{"command":"window_restore"}"#),
            vec![
                DriverStep::Window(WindowAction::Restore),
                DriverStep::EndFrame
            ]
        );
    }

    #[test]
    fn window_event_commands_end_with_a_barrier() {
        assert_eq!(
            expand(r#"{"command":"focus","focused":true}"#),
            vec![DriverStep::Focus { focused: true }, DriverStep::EndFrame]
        );
        assert_eq!(
            expand(r#"{"command":"resize","width":800,"height":600}"#),
            vec![
                DriverStep::Window(WindowAction::Resize {
                    width: 800.0,
                    height: 600.0
                }),
                DriverStep::EndFrame
            ]
        );
        assert_eq!(
            expand(r#"{"command":"file_drop","path":"a b/c.txt"}"#),
            vec![
                DriverStep::FileDrag(FileDragAction::Drop(PathBuf::from("a b/c.txt"))),
                DriverStep::EndFrame
            ]
        );
        assert_eq!(
            expand(r#"{"command":"ime_preedit","text":"に","cursor":[0,3]}"#),
            vec![
                DriverStep::Ime(ImeAction::Preedit {
                    value: "に".to_owned(),
                    cursor: Some((0, 3))
                }),
                DriverStep::EndFrame
            ]
        );
        assert_eq!(
            expand(r#"{"command":"clipboard_set","text":"hi"}"#),
            vec![
                DriverStep::Clipboard(ClipboardAction::Set("hi".to_owned())),
                DriverStep::EndFrame
            ]
        );
    }

    #[test]
    fn gamepad_commands_end_with_a_barrier() {
        assert_eq!(
            expand(r#"{"command":"gamepad_connect","gamepad":2}"#),
            vec![
                DriverStep::Gamepad {
                    slot: GamepadSlot(2),
                    action: GamepadAction::Connect
                },
                DriverStep::EndFrame
            ]
        );
    }

    #[test]
    fn real_input_ends_with_a_barrier() {
        assert_eq!(
            expand(r#"{"command":"real_input","blocked":false}"#),
            vec![
                DriverStep::RealInput { blocked: false },
                DriverStep::EndFrame
            ]
        );
    }

    #[test]
    fn character_tables_round_trip() {
        for (character, key) in CHARACTER_KEYS {
            assert_eq!(key_code_for_character(character), key);
            assert_eq!(character_for_key_code(key), Some(character));
        }
    }

    #[test]
    fn frame_wait_lasts_the_requested_number_of_frames() {
        let mut queue = DriverQueue::default();
        let now = Instant::now();
        assert!(queue.begin_frame_wait(3));
        assert!(queue.is_still_waiting(now));
        assert!(queue.is_still_waiting(now));
        assert!(!queue.is_still_waiting(now));
    }

    #[test]
    fn timed_wait_ends_once_the_wall_clock_passes_the_deadline() {
        let mut queue = DriverQueue::default();
        let start = Instant::now();
        assert!(queue.begin_timed_wait(start, 2.0));
        assert!(!queue.is_idle());
        assert!(queue.is_still_waiting(start + Duration::from_secs(1)));
        assert!(!queue.is_still_waiting(start + Duration::from_secs(3)));
        assert!(queue.is_idle());
        assert!(!queue.begin_timed_wait(start, 0.0));
    }

    #[test]
    fn wait_until_drawn_ends_with_a_barrier() {
        assert_eq!(
            expand(r#"{"command":"wait_until_drawn","timeout_seconds":5}"#),
            vec![
                DriverStep::WaitUntilDrawn {
                    timeout_seconds: 5.0,
                    settle_frames: SETTLED_RENDER_FRAMES,
                },
                DriverStep::EndFrame
            ]
        );
    }

    #[test]
    fn drawn_wait_ends_when_drawn_or_when_the_deadline_passes() {
        let mut queue = DriverQueue::default();
        let start = Instant::now();
        let later = start + Duration::from_secs(1);
        let fresh_frame = 10 + SETTLED_RENDER_FRAMES + 1;
        assert_eq!(
            queue.poll_drawn_wait(start, fresh_frame, SETTLED_RENDER_FRAMES),
            DrawnWaitProgress::NotWaiting
        );
        queue.begin_drawn_wait(start, 2.0, SETTLED_RENDER_FRAMES, 10);
        assert!(!queue.is_idle());
        assert_eq!(
            queue.poll_drawn_wait(later, fresh_frame, SETTLED_RENDER_FRAMES - 1),
            DrawnWaitProgress::StillWaiting
        );
        assert_eq!(
            queue.poll_drawn_wait(later, fresh_frame, SETTLED_RENDER_FRAMES),
            DrawnWaitProgress::Drawn
        );
        assert!(queue.is_idle());
        queue.begin_drawn_wait(start, 2.0, SETTLED_RENDER_FRAMES, 10);
        assert_eq!(
            queue.poll_drawn_wait(start + Duration::from_secs(3), fresh_frame, 0),
            DrawnWaitProgress::TimedOut
        );
        assert!(queue.is_idle());
    }

    #[test]
    fn drawn_state_from_before_the_wait_does_not_end_it() {
        let mut queue = DriverQueue::default();
        let start = Instant::now();
        queue.begin_drawn_wait(start, 2.0, SETTLED_RENDER_FRAMES, u32::MAX - 1);
        assert_eq!(
            queue.poll_drawn_wait(
                start,
                (u32::MAX - 1).wrapping_add(SETTLED_RENDER_FRAMES),
                SETTLED_RENDER_FRAMES
            ),
            DrawnWaitProgress::StillWaiting
        );
        assert_eq!(
            queue.poll_drawn_wait(
                start,
                (u32::MAX - 1).wrapping_add(SETTLED_RENDER_FRAMES + 1),
                SETTLED_RENDER_FRAMES
            ),
            DrawnWaitProgress::Drawn
        );
    }

    #[test]
    fn settle_frames_sets_how_many_quiet_frames_end_the_wait() {
        let mut queue = DriverQueue::default();
        let start = Instant::now();
        queue.begin_drawn_wait(start, 2.0, 1, 10);
        assert_eq!(
            queue.poll_drawn_wait(start, 11, 1),
            DrawnWaitProgress::StillWaiting
        );
        assert_eq!(
            queue.poll_drawn_wait(start, 12, 0),
            DrawnWaitProgress::StillWaiting
        );
        assert_eq!(
            queue.poll_drawn_wait(start, 12, 1),
            DrawnWaitProgress::Drawn
        );
        queue.begin_drawn_wait(start, 2.0, 5, 10);
        assert_eq!(
            queue.poll_drawn_wait(start, 20, 4),
            DrawnWaitProgress::StillWaiting
        );
        assert_eq!(
            queue.poll_drawn_wait(start, 20, 5),
            DrawnWaitProgress::Drawn
        );
    }

    #[test]
    fn wait_until_ends_the_frame_before_and_after_the_wait() {
        assert_eq!(
            expand(r#"{"command":"wait_until","check":"hp","at_least":3,"timeout_seconds":5}"#),
            vec![
                DriverStep::EndFrame,
                DriverStep::WaitUntil {
                    check: "hp".to_owned(),
                    arguments: Value::Null,
                    comparison: Ok(Some(Comparison::AtLeast(3.0))),
                    timeout_seconds: 5.0,
                },
                DriverStep::EndFrame
            ]
        );
    }

    fn failed_result(value: Option<Value>, message: &str) -> CheckResult {
        CheckResult {
            check: "state".to_owned(),
            passed: false,
            value,
            message: Some(message.to_owned()),
        }
    }

    fn begin_state_wait(queue: &mut DriverQueue, start: Instant) -> CheckEvaluation {
        queue.begin_check_wait(
            start,
            "state".to_owned(),
            Value::Null,
            Some(Comparison::Equals(Value::from("Playing"))),
            5.0,
        )
    }

    #[test]
    fn a_check_wait_evaluates_once_at_a_time_and_passes_on_a_passing_result() {
        let mut queue = DriverQueue::default();
        let start = Instant::now();
        assert_eq!(queue.poll_check_wait(start), CheckWaitProgress::NotWaiting);
        let first = begin_state_wait(&mut queue, start);
        assert!(!queue.is_idle());
        assert_eq!(
            queue.poll_check_wait(start),
            CheckWaitProgress::StillWaiting
        );

        queue.record_check_evaluation(first.generation, failed_result(None, "bad"));
        let CheckWaitProgress::Evaluate(second) = queue.poll_check_wait(start) else {
            unreachable!("a failed result with time left asks for another evaluation");
        };
        assert_eq!(second, first);
        assert_eq!(
            queue.poll_check_wait(start),
            CheckWaitProgress::StillWaiting
        );

        let passed = CheckResult {
            passed: true,
            message: None,
            ..failed_result(Some(Value::from("Playing")), "")
        };
        queue.record_check_evaluation(second.generation, passed.clone());
        assert_eq!(
            queue.poll_check_wait(start),
            CheckWaitProgress::Passed(passed)
        );
        assert!(queue.is_idle());
    }

    #[test]
    fn a_check_wait_times_out_with_the_last_value_or_the_last_error() {
        let mut queue = DriverQueue::default();
        let start = Instant::now();
        let late = start + Duration::from_secs(6);
        let evaluation = begin_state_wait(&mut queue, start);
        queue.record_check_evaluation(
            evaluation.generation,
            failed_result(Some(Value::from("NameEntry")), "expected \"Playing\""),
        );
        let CheckWaitProgress::TimedOut(result) = queue.poll_check_wait(late) else {
            unreachable!("the deadline passed");
        };
        assert!(!result.passed);
        assert_eq!(result.value, Some(Value::from("NameEntry")));
        assert_eq!(
            result.message.as_deref(),
            Some(r#"wait_until state == "Playing": timed out after 5s; last value "NameEntry""#)
        );
        assert!(queue.is_idle());

        let evaluation = queue.begin_check_wait(start, "state".to_owned(), Value::Null, None, 5.0);
        queue.record_check_evaluation(evaluation.generation, failed_result(None, "no such check"));
        let CheckWaitProgress::TimedOut(result) = queue.poll_check_wait(late) else {
            unreachable!("the deadline passed");
        };
        assert_eq!(result.value, None);
        assert_eq!(
            result.message.as_deref(),
            Some("wait_until state: timed out after 5s; last error: no such check")
        );
    }

    fn timeout_message(comparison: Option<Comparison>, last: Value) -> String {
        let mut queue = DriverQueue::default();
        let start = Instant::now();
        let evaluation =
            queue.begin_check_wait(start, "state".to_owned(), Value::Null, comparison, 5.0);
        queue.record_check_evaluation(evaluation.generation, failed_result(Some(last), "no"));
        let CheckWaitProgress::TimedOut(result) =
            queue.poll_check_wait(start + Duration::from_secs(6))
        else {
            unreachable!("the deadline passed");
        };
        result.message.unwrap_or_default()
    }

    #[test]
    fn a_bare_wait_timeout_explains_null_and_false_only() {
        let hint = "; a bare wait_until ends only on a value other than null or false; add a \
                    comparison such as == false to wait for false";
        let null = timeout_message(None, Value::Null);
        assert_eq!(
            null,
            format!("wait_until state: timed out after 5s; last value null{hint}")
        );
        let false_value = timeout_message(None, Value::Bool(false));
        assert_eq!(
            false_value,
            format!("wait_until state: timed out after 5s; last value false{hint}")
        );
        let other = timeout_message(None, Value::from(0));
        assert!(!other.contains("a bare wait_until"));
        let compared = timeout_message(Some(Comparison::Equals(Value::from(true))), Value::Null);
        assert!(!compared.contains("a bare wait_until"));
    }

    #[test]
    fn an_unknown_check_ends_the_wait_at_once_but_other_errors_retry() {
        let mut queue = DriverQueue::default();
        let start = Instant::now();
        let evaluation = begin_state_wait(&mut queue, start);
        queue.record_check_evaluation(evaluation.generation, failed_result(None, "boom"));
        assert!(matches!(
            queue.poll_check_wait(start),
            CheckWaitProgress::Evaluate(_)
        ));

        queue.record_unknown_check_evaluation(
            evaluation.generation,
            r#"no check named "state"; registered checks: none"#,
        );
        let CheckWaitProgress::UnknownCheck(result) = queue.poll_check_wait(start) else {
            unreachable!("an unknown check name ends the wait");
        };
        assert!(!result.passed);
        assert_eq!(result.check, "state");
        assert_eq!(
            result.message.as_deref(),
            Some(
                r#"wait_until state == "Playing": no check named "state"; registered checks: none"#
            )
        );
        assert!(queue.is_idle());
    }

    #[test]
    fn clearing_cancels_a_check_wait_and_drops_its_late_outcome() {
        let mut queue = DriverQueue::default();
        let start = Instant::now();
        let evaluation = begin_state_wait(&mut queue, start);
        queue.clear_and_release_all();
        assert_eq!(queue.poll_check_wait(start), CheckWaitProgress::NotWaiting);
        queue.record_check_evaluation(
            evaluation.generation,
            CheckResult {
                passed: true,
                message: None,
                ..failed_result(Some(Value::from("Playing")), "")
            },
        );
        assert_eq!(queue.poll_check_wait(start), CheckWaitProgress::NotWaiting);

        let newer = begin_state_wait(&mut queue, start);
        queue.record_check_evaluation(evaluation.generation, failed_result(None, "stale"));
        assert_eq!(
            queue.poll_check_wait(start),
            CheckWaitProgress::StillWaiting
        );
        assert_ne!(newer.generation, evaluation.generation);
    }

    #[test]
    fn a_quit_wait_ends_when_screenshots_finish_or_after_five_seconds() {
        let mut queue = DriverQueue::default();
        let start = Instant::now();
        assert_eq!(
            queue.poll_quit_wait(start, true),
            QuitWaitProgress::NotWaiting
        );
        queue.begin_quit_wait(start);
        assert!(!queue.is_idle());
        assert_eq!(
            queue.poll_quit_wait(start, true),
            QuitWaitProgress::StillWaiting
        );
        assert_eq!(queue.poll_quit_wait(start, false), QuitWaitProgress::Ready);
        queue.begin_quit_wait(start);
        let later = start + Duration::from_secs(6);
        assert_eq!(
            queue.poll_quit_wait(later, true),
            QuitWaitProgress::TimedOut
        );
        assert!(queue.is_idle());
    }

    #[test]
    fn clearing_during_step_frames_queues_the_restore() {
        let mut queue = DriverQueue::default();
        queue.set_stepping_frames(true);
        queue.clear_and_release_all();
        assert_eq!(
            Vec::from(queue.steps.clone()),
            vec![
                DriverStep::ReleaseAll,
                DriverStep::Time(TimeControlAction::EndFrameStepping),
                DriverStep::EndFrame
            ]
        );
        queue.clear_and_release_all();
        assert_eq!(queue.step_count(), 2);
    }

    #[test]
    fn a_command_with_a_target_expands_to_one_deferred_step() {
        for text in [
            r#"{"command":"click","at":{"target":"cell"}}"#,
            r#"{"command":"drag","from":[0,0],"to":{"target":"cell"}}"#,
        ] {
            let command = parse_command_text(text).expect("command should parse");
            assert_eq!(
                expand_command(&command),
                vec![DriverStep::ResolveTargets(command)],
                "{text}"
            );
        }
    }

    #[test]
    fn a_target_resolution_in_flight_keeps_the_queue_busy() {
        let mut queue = DriverQueue::default();
        assert!(queue.is_idle());
        queue.begin_target_resolution();
        assert!(!queue.is_idle());
        queue.finish_target_resolution();
        assert!(queue.is_idle());
    }

    #[test]
    fn pushing_to_the_front_keeps_order_and_clearing_bumps_the_generation() {
        let mut queue = DriverQueue::default();
        queue.push_steps_to_front(vec![DriverStep::EndFrame]);
        queue.push_steps_to_front(vec![DriverStep::ReleaseAll, DriverStep::Quit]);
        assert_eq!(queue.pop_next_step(), Some(DriverStep::ReleaseAll));
        assert_eq!(queue.pop_next_step(), Some(DriverStep::Quit));
        assert_eq!(queue.pop_next_step(), Some(DriverStep::EndFrame));
        let before = queue.generation();
        queue.clear_and_release_all();
        assert_ne!(queue.generation(), before);
    }

    #[test]
    fn a_screenshot_region_in_pixels_expands_to_one_step_and_a_name_is_deferred() {
        assert_eq!(
            expand(r#"{"command":"screenshot","path":"a.png","region":[1,2,3,4],"padding":2}"#),
            vec![
                DriverStep::Screenshot {
                    path: "a.png".to_owned(),
                    region: Some([1.0, 2.0, 3.0, 4.0]),
                    padding: 2.0,
                },
                DriverStep::EndFrame
            ]
        );
        let command = parse_command_text(r#"{"command":"screenshot","path":"a.png","region":"P"}"#)
            .expect("command should parse");
        assert_eq!(
            expand_command(&command),
            vec![DriverStep::ResolveTargets(command)]
        );
    }

    #[test]
    fn pointer_commands_end_with_one_barrier() {
        for text in [
            r#"{"command":"click"}"#,
            r#"{"command":"scroll","y":1}"#,
            r#"{"command":"touch","phase":"ended","x":1,"y":1}"#,
        ] {
            let steps = expand(text);
            let tail = &steps[steps.len() - 2..];
            assert_eq!(tail[1], DriverStep::EndFrame, "{text}");
            assert_ne!(tail[0], DriverStep::EndFrame, "{text}");
        }
    }

    #[test]
    fn an_idle_queue_reports_no_active_wait() {
        assert_eq!(DriverQueue::default().active_wait(Instant::now()), None);
    }

    #[test]
    fn a_check_wait_reports_the_last_value() {
        let mut queue = DriverQueue::default();
        let start = Instant::now();
        let evaluation = begin_state_wait(&mut queue, start);
        let first = queue.active_wait(start).expect("the wait is active");
        assert_eq!(first.command, "wait_until");
        assert_eq!(first.check.as_deref(), Some("state"));
        assert_eq!(first.wanted.as_deref(), Some("state == \"Playing\""));
        assert_eq!(first.seconds_left, Some(5.0));
        assert_eq!(first.last_value, None);

        queue.record_check_evaluation(
            evaluation.generation,
            failed_result(Some(Value::from("NameEntry")), "no"),
        );
        let _ = queue.poll_check_wait(start);
        let later = queue
            .active_wait(start + Duration::from_secs(2))
            .expect("the wait is active");
        assert_eq!(later.last_value, Some(Value::from("NameEntry")));
        assert_eq!(later.last_error, None);
        assert_eq!(later.seconds_left, Some(3.0));
    }

    #[test]
    fn a_check_wait_reports_the_last_error() {
        let mut queue = DriverQueue::default();
        let start = Instant::now();
        let evaluation = begin_state_wait(&mut queue, start);
        queue.record_check_evaluation(evaluation.generation, failed_result(None, "bad"));
        let _ = queue.poll_check_wait(start);
        let wait = queue.active_wait(start).expect("the wait is active");
        assert_eq!(wait.last_error.as_deref(), Some("bad"));
        assert_eq!(wait.last_value, None);
    }

    #[test]
    fn seconds_left_stops_at_zero_after_the_deadline() {
        let mut queue = DriverQueue::default();
        let start = Instant::now();
        begin_state_wait(&mut queue, start);
        let wait = queue
            .active_wait(start + Duration::from_secs(60))
            .expect("the wait is active until it is polled");
        assert_eq!(wait.seconds_left, Some(0.0));
    }

    #[test]
    fn a_timed_wait_reports_the_seconds_left() {
        let mut queue = DriverQueue::default();
        let start = Instant::now();
        assert!(queue.begin_timed_wait(start, 2.0));
        let wait = queue.active_wait(start).expect("the wait is active");
        assert_eq!(wait.command, "wait_seconds");
        assert_eq!(wait.seconds_left, Some(2.0));
        assert_eq!(wait.frames_left, None);
        assert_eq!(wait.check, None);
    }

    #[test]
    fn a_drawn_wait_reports_the_seconds_left() {
        let mut queue = DriverQueue::default();
        let start = Instant::now();
        queue.begin_drawn_wait(start, 10.0, SETTLED_RENDER_FRAMES, 0);
        let wait = queue.active_wait(start).expect("the wait is active");
        assert_eq!(wait.command, "wait_until_drawn");
        assert_eq!(wait.seconds_left, Some(10.0));
    }

    #[test]
    fn a_frame_wait_reports_the_frames_left() {
        let mut queue = DriverQueue::default();
        assert!(queue.begin_frame_wait(4));
        let wait = queue
            .active_wait(Instant::now())
            .expect("the wait is active");
        assert_eq!(wait.command, "wait_frames");
        assert_eq!(wait.frames_left, Some(3));
        assert_eq!(wait.seconds_left, None);
    }

    #[test]
    fn a_quit_screenshot_wait_reports_the_seconds_left() {
        let mut queue = DriverQueue::default();
        let start = Instant::now();
        queue.begin_quit_wait(start);
        let wait = queue.active_wait(start).expect("the wait is active");
        assert_eq!(wait.command, "quit");
        assert_eq!(wait.seconds_left, Some(5.0));
    }

    #[test]
    fn the_status_serializes_the_wait_without_its_empty_fields() {
        let mut status = crate::status::DriverStatus::default();
        let idle = serde_json::to_value(&status).expect("the status serializes");
        assert_eq!(idle["waiting"], Value::Null);

        let mut queue = DriverQueue::default();
        assert!(queue.begin_frame_wait(2));
        status.synchronize_with_queue(&queue);
        let waiting = serde_json::to_value(&status).expect("the status serializes");
        assert_eq!(
            waiting["waiting"],
            serde_json::json!({ "command": "wait_frames", "frames_left": 1 })
        );
    }
}
