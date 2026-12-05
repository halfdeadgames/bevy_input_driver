//! Typed commands, targets, and checks, and their JSON form for the game.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::key::Key;
use crate::non_finite::{ValueProblem, checked_value};

// Whole nanoseconds keep 16 ms exactly 16.0, which dividing seconds would not.
fn milliseconds(duration: Duration) -> f64 {
    duration.as_nanos() as f64 / 1_000_000.0
}

/// The longest `wait_until` timeout the game accepts, in seconds.
const MAXIMUM_WAIT_UNTIL_TIMEOUT_SECONDS: u64 = 3600;

fn non_finite_problem(command: &str, field: &str, value: f64) -> Option<String> {
    (!value.is_finite()).then(|| format!("{command} {field} is {value}; numbers must be finite"))
}

/// The longest `time_fixed_step` the game accepts, in milliseconds.
const MAXIMUM_FIXED_STEP_MILLISECONDS: u64 = 10_000;

fn fixed_step_problem(step: Duration) -> Option<String> {
    (step > Duration::from_millis(MAXIMUM_FIXED_STEP_MILLISECONDS)).then(|| {
        format!(
            "time_fixed_step is {} milliseconds; it must be at most \
             {MAXIMUM_FIXED_STEP_MILLISECONDS} milliseconds",
            milliseconds(step)
        )
    })
}

/// The largest width or height `resize` accepts, in logical pixels.
const MAXIMUM_WINDOW_SIZE: u32 = 8192;

fn window_size_problem(width: u32, height: u32) -> Option<String> {
    let usable = |size: u32| (1..=MAXIMUM_WINDOW_SIZE).contains(&size);
    (!usable(width) || !usable(height)).then(|| {
        format!(
            "resize width and height must be above 0 and at most {MAXIMUM_WINDOW_SIZE}, \
             got {width} by {height}"
        )
    })
}

fn timeout_problem(timeout: Duration) -> Option<String> {
    let allowed = Duration::from_secs(MAXIMUM_WAIT_UNTIL_TIMEOUT_SECONDS);
    (timeout.is_zero() || timeout > allowed).then(|| {
        format!(
            "wait_until timeout is {}; it must be above 0 and at most \
             {MAXIMUM_WAIT_UNTIL_TIMEOUT_SECONDS} seconds",
            crate::error::format_seconds(timeout)
        )
    })
}

/// A place on screen the game can find: a named entity, visible text, a pixel, or a target the
/// game registered itself.
///
/// ```
/// use bevy_input_driver_client::Target;
///
/// let handle = Target::named("Volume Handle");
/// let slider_quarter = Target::named("Volume Slider").at_fraction(0.25, 0.5);
/// let button_by_text = Target::text("New Game");
/// let corner = Target::pixel(10.0, 10.0);
/// let cell = Target::kind("cell").with("column", 3).with("row", 5);
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    kind: TargetKind,
    fraction: Option<[f32; 2]>,
    camera: Option<String>,
    // Per argument name, so a later good `with` of the same name clears it. Holds any argument from
    // `with` that holds a NaN, an infinity, or something JSON cannot take.
    argument_problems: BTreeMap<String, ValueProblem>,
}

#[derive(Debug, Clone, PartialEq)]
enum TargetKind {
    Named(String),
    Text(String),
    Pixel([f32; 2]),
    Custom {
        target: String,
        arguments: Map<String, Value>,
    },
}

impl Target {
    fn new(kind: TargetKind) -> Self {
        Self {
            kind,
            fraction: None,
            camera: None,
            argument_problems: BTreeMap::new(),
        }
    }

    /// The entity with this `Name` (a UI node or a world entity).
    #[must_use]
    pub fn named(name: impl Into<String>) -> Self {
        Self::new(TargetKind::Named(name.into()))
    }

    /// The button around the visible text, or the text node itself (the built-in `ui_text`
    /// target). Needs the game's `ui` feature.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self::new(TargetKind::Text(text.into()))
    }

    /// A position in logical pixels in the primary window, origin top left.
    ///
    /// As a screenshot region it is a one-pixel region.
    #[must_use]
    pub fn pixel(x: f32, y: f32) -> Self {
        Self::new(TargetKind::Pixel([x, y]))
    }

    /// A target the game registered with `add_target`, by the name it registered it under.
    #[must_use]
    pub fn kind(name: impl Into<String>) -> Self {
        Self::new(TargetKind::Custom {
            target: name.into(),
            arguments: Map::new(),
        })
    }

    /// Adds one argument for a target from [`Target::kind`]. On any other target it does
    /// nothing.
    ///
    /// The argument names `target` and `fraction` are reserved: the target's own name and
    /// [`Target::at_fraction`] always win over them.
    ///
    /// The value can be anything that implements `Serialize`: numbers, text, a `Vec`, a struct,
    /// or a `serde_json::Value`. A NaN or infinity inside it, or a value JSON cannot hold, makes
    /// `Driver::send` return `InvalidCommand` before anything is sent.
    #[must_use]
    pub fn with(mut self, argument: impl Into<String>, value: impl Serialize) -> Self {
        if let TargetKind::Custom { arguments, .. } = &mut self.kind {
            let argument = argument.into();
            let (json, problem) = checked_value(format!("with({argument:?})"), &value);
            match problem {
                Some(problem) => self.argument_problems.insert(argument.clone(), problem),
                None => self.argument_problems.remove(&argument),
            };
            arguments.insert(argument, json);
        }
        self
    }

    /// Picks a point inside the node instead of its center: `x` and `y` run from 0.0 (left,
    /// top) to 1.0 (right, bottom). The game accepts it for named UI nodes. A pixel target
    /// ignores it.
    #[must_use]
    pub fn at_fraction(mut self, x: f32, y: f32) -> Self {
        self.fraction = Some([x, y]);
        self
    }

    /// Projects a world entity through the camera with this `Name`, for a game with several
    /// cameras on the primary window. Only a [`Target::named`] target takes it: `send` refuses
    /// it on any other target, and refuses an empty name. The game refuses it for a UI node.
    #[must_use]
    pub fn camera(mut self, name: impl Into<String>) -> Self {
        self.camera = Some(name.into());
        self
    }

    /// A camera on a target that cannot take one, an empty camera name, or a non-finite position
    /// or fraction, which JSON would turn into `null`. `prefix` names which target of the
    /// command this is, such as `"from "`.
    fn problem(&self, command: &str, prefix: &str) -> Option<String> {
        if let Some(camera) = &self.camera {
            if !matches!(self.kind, TargetKind::Named(_)) {
                return Some(format!(
                    "{command} {prefix}camera only applies to a Name target; remove \
                     .camera({camera:?})"
                ));
            }
            if camera.is_empty() {
                return Some(format!(
                    "{command} {prefix}camera name is empty; give the camera's Name"
                ));
            }
        }
        if let Some(problem) = self.argument_problems.values().next() {
            return Some(problem.message(&format!("{command} {prefix}target")));
        }
        let mut numbers = Vec::new();
        if let TargetKind::Pixel([x, y]) = self.kind {
            numbers.extend([("x", x), ("y", y)]);
        }
        if let Some([x, y]) = self.fraction {
            numbers.extend([("fraction x", x), ("fraction y", y)]);
        }
        numbers.into_iter().find_map(|(field, value)| {
            non_finite_problem(command, &format!("{prefix}{field}"), f64::from(value))
        })
    }

    /// The pixel position, when this is a pixel target.
    fn pixel_position(&self) -> Option<[f32; 2]> {
        match self.kind {
            TargetKind::Pixel(position) => Some(position),
            _ => None,
        }
    }

    /// The `{"target": ...}` object the game parses.
    fn to_object(&self) -> Value {
        let mut object = Map::new();
        match &self.kind {
            TargetKind::Named(name) => {
                object.insert("target".to_owned(), json!("name"));
                object.insert("name".to_owned(), json!(name));
                if let Some(camera) = &self.camera {
                    object.insert("camera".to_owned(), json!(camera));
                }
            }
            TargetKind::Text(text) => {
                object.insert("target".to_owned(), json!("ui_text"));
                object.insert("text".to_owned(), json!(text));
            }
            TargetKind::Pixel([x, y]) => {
                // Only reached for a region, which has no pixel target of its own.
                return json!([x, y, 1.0, 1.0]);
            }
            TargetKind::Custom { target, arguments } => {
                for (argument, value) in arguments {
                    object.insert(argument.clone(), value.clone());
                }
                // Inserted last, so an argument named "target" cannot replace the kind.
                object.insert("target".to_owned(), json!(target));
            }
        }
        // Also last: an argument named "fraction" must not replace `at_fraction`.
        if let Some(fraction) = self.fraction {
            object.insert("fraction".to_owned(), json!(fraction));
        }
        Value::Object(object)
    }

    /// A pointer position as `drag` takes it: `[x, y]` or a target object.
    fn to_pointer(&self) -> Value {
        match self.pixel_position() {
            Some(position) => json!(position),
            None => self.to_object(),
        }
    }
}

impl fmt::Display for Target {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            TargetKind::Named(name) => write!(formatter, "{name:?}")?,
            TargetKind::Text(text) => write!(formatter, "text {text:?}")?,
            TargetKind::Pixel([x, y]) => return write!(formatter, "pixel ({x}, {y})"),
            TargetKind::Custom { target, arguments } => {
                write!(formatter, "{target}")?;
                if !arguments.is_empty() {
                    write!(formatter, " {}", Value::Object(arguments.clone()))?;
                }
            }
        }
        if let Some([x, y]) = self.fraction {
            write!(formatter, " at ({x}, {y})")?;
        }
        if let Some(camera) = &self.camera {
            write!(formatter, " through camera {camera:?}")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Comparison {
    Equals(Value),
    NotEquals(Value),
    LessThan(f64),
    GreaterThan(f64),
}

/// A condition on a value the game's check returns, for [`Command::WaitUntil`] and
/// `Driver::wait_for`.
///
/// ```
/// use bevy_input_driver_client::Check;
///
/// let playing = Check::new("state").equals("Playing");
/// let alive = Check::new("player_hp").greater_than(0);
/// let any_value = Check::new("player_hp");
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    name: String,
    arguments: Option<Value>,
    comparison: Option<Comparison>,
    // Set when the value given to `with_arguments` or to the last `equals` or `not_equals` holds
    // a NaN, an infinity, or something JSON cannot take. `send` reports it.
    arguments_problem: Option<ValueProblem>,
    comparison_problem: Option<ValueProblem>,
}

impl Check {
    /// A check by the name the game registered it under. With no comparison added, a returned
    /// null or false fails and any other value passes.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            arguments: None,
            comparison: None,
            arguments_problem: None,
            comparison_problem: None,
        }
    }

    /// The input the check receives, for a check that takes arguments.
    ///
    /// Takes anything that implements `Serialize`. A NaN or infinity inside it, or a value JSON
    /// cannot hold, makes `Driver::send` return `InvalidCommand` before anything is sent.
    #[must_use]
    pub fn with_arguments(mut self, arguments: impl Serialize) -> Self {
        let (json, problem) = checked_value("with_arguments", &arguments);
        self.arguments = Some(json);
        self.arguments_problem = problem;
        self
    }

    /// The check must return this value. Numbers compare by numeric value.
    ///
    /// Takes anything that implements `Serialize`, such as text, numbers, an enum, or a struct.
    /// A NaN or infinity inside it, or a value JSON cannot hold, makes `Driver::send` return
    /// `InvalidCommand` before anything is sent.
    #[must_use]
    pub fn equals(mut self, value: impl Serialize) -> Self {
        let (json, problem) = checked_value("equals", &value);
        self.comparison = Some(Comparison::Equals(json));
        self.comparison_problem = problem;
        self
    }

    /// The check must return something other than this value.
    ///
    /// Takes anything that implements `Serialize`, and refuses a NaN or infinity inside it, like
    /// [`Check::equals`].
    #[must_use]
    pub fn not_equals(mut self, value: impl Serialize) -> Self {
        let (json, problem) = checked_value("not_equals", &value);
        self.comparison = Some(Comparison::NotEquals(json));
        self.comparison_problem = problem;
        self
    }

    /// The check must return a number below this one.
    #[must_use]
    pub fn less_than(mut self, limit: impl Into<f64>) -> Self {
        self.comparison = Some(Comparison::LessThan(limit.into()));
        self.comparison_problem = None;
        self
    }

    /// The check must return a number above this one.
    #[must_use]
    pub fn greater_than(mut self, limit: impl Into<f64>) -> Self {
        self.comparison = Some(Comparison::GreaterThan(limit.into()));
        self.comparison_problem = None;
        self
    }

    /// The name of the check.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    fn problem(&self) -> Option<String> {
        if let Some(problem) = self
            .arguments_problem
            .as_ref()
            .or(self.comparison_problem.as_ref())
        {
            return Some(problem.message("wait_until"));
        }
        match self.comparison {
            Some(Comparison::LessThan(limit)) => {
                non_finite_problem("wait_until", "less_than", limit)
            }
            Some(Comparison::GreaterThan(limit)) => {
                non_finite_problem("wait_until", "greater_than", limit)
            }
            _ => None,
        }
    }

    /// The condition in words that finish "did not ...", such as `equal "Playing"`.
    pub(crate) fn condition_text(&self) -> String {
        match &self.comparison {
            None => "return a value".to_owned(),
            Some(Comparison::Equals(value)) => format!("equal {value}"),
            Some(Comparison::NotEquals(value)) => format!("differ from {value}"),
            Some(Comparison::LessThan(limit)) => format!("go below {limit}"),
            Some(Comparison::GreaterThan(limit)) => format!("go above {limit}"),
        }
    }

    /// Adds `check`, `arguments`, and the comparison key to a command object.
    fn add_to(&self, object: &mut Map<String, Value>) {
        object.insert("check".to_owned(), json!(self.name));
        if let Some(arguments) = &self.arguments {
            object.insert("arguments".to_owned(), arguments.clone());
        }
        match &self.comparison {
            None => {}
            Some(Comparison::Equals(value)) => {
                object.insert("equals".to_owned(), value.clone());
            }
            Some(Comparison::NotEquals(value)) => {
                object.insert("not_equals".to_owned(), value.clone());
            }
            Some(Comparison::LessThan(limit)) => {
                object.insert("less_than".to_owned(), json!(limit));
            }
            Some(Comparison::GreaterThan(limit)) => {
                object.insert("greater_than".to_owned(), json!(limit));
            }
        }
    }
}

impl fmt::Display for Check {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.name)?;
        match &self.comparison {
            None => Ok(()),
            Some(Comparison::Equals(value)) => write!(formatter, " == {value}"),
            Some(Comparison::NotEquals(value)) => write!(formatter, " != {value}"),
            Some(Comparison::LessThan(limit)) => write!(formatter, " < {limit}"),
            Some(Comparison::GreaterThan(limit)) => write!(formatter, " > {limit}"),
        }
    }
}

/// One command for the game. Build one and pass it to `Driver::send`, which returns once the
/// game has finished it.
///
/// ```
/// use bevy_input_driver_client::{Command, Key, Target};
///
/// let commands = [
///     Command::Click(Target::named("New Game")),
///     Command::TypeText("Ayla".to_owned()),
///     Command::PressKey(Key::Enter),
///     Command::line("key_tap Escape"),
/// ];
/// ```
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Command {
    /// Wait until the render pipelines have compiled and a frame was drawn.
    WaitForFirstFrame,
    /// Move to the target, then press and release the left mouse button.
    Click(Target),
    /// Press at `from`, move to `to` in even steps, and release.
    Drag {
        /// Where the press starts.
        from: Target,
        /// Where the button is released.
        to: Target,
    },
    /// Type each character as a key press.
    TypeText(String),
    /// Taps the key: presses it, then releases it.
    PressKey(Key),
    /// Presses the key and keeps it down until `ReleaseKey`.
    HoldKey(Key),
    /// Lets go of a key that `HoldKey` pressed.
    ReleaseKey(Key),
    /// From a paused state, run exactly this many frames, then pause again.
    StepFrames(u32),
    /// Read a check's value. `Driver::check` does this and gives you the value.
    Read(String),
    /// Read a check's value, giving the check this input. `Driver::check_with` does this and
    /// gives you the value.
    ReadWith {
        /// The name the check was registered under.
        check: String,
        /// The input the check receives.
        arguments: Value,
    },
    /// Save the primary window, or only the part inside `region`, to a PNG file.
    Screenshot {
        /// Where to write the file. Relative paths are relative to the game's working folder.
        path: String,
        /// Keep only this part of the window. A named UI node gives its rectangle.
        region: Option<Target>,
    },
    /// Wait until the check holds, or fail after `timeout`. `Driver::wait_for` does this.
    WaitUntil {
        /// The condition to wait for.
        check: Check,
        /// How long the game waits, in wall-clock time.
        timeout: Duration,
    },
    /// Make every frame advance time by exactly this much.
    TimeFixedStep(Duration),
    /// Ask the game to exit.
    Quit,
    /// Call a method the game registered with `add_remote_method`, with no parameters.
    Custom(String),
    /// A line of `.drive` text, such as `key_tap Escape`. Build it with [`Command::line`].
    Line(String),
    /// Ask the game to minimize its primary window. This only requests the change; wait a few
    /// frames and read `window_minimized` in the status to see it happen.
    WindowMinimize,
    /// Ask the game to restore its primary window from minimized. This only requests the change.
    WindowRestore,
    /// Tell the game its primary window gained (`true`) or lost (`false`) focus. The window's
    /// real operating system focus does not change.
    Focus(bool),
    /// Really resize the game's primary window to this size in logical pixels. Each side must be
    /// above 0 and at most 8192. For a fractional size, use [`Command::line`].
    Resize {
        /// Logical width.
        width: u32,
        /// Logical height.
        height: u32,
    },
}

impl Command {
    /// A line of `.drive` text, for commands this enum has no variant for.
    #[must_use]
    pub fn line(text: impl Into<String>) -> Self {
        Self::Line(text.into())
    }

    /// The JSON the game parses: a command object, or a string for [`Command::Line`].
    #[must_use]
    pub(crate) fn to_json(&self) -> Value {
        match self {
            Self::WaitForFirstFrame => json!({ "command": "wait_until_drawn" }),
            Self::Click(target) => match target.pixel_position() {
                Some([x, y]) => json!({ "command": "click", "x": x, "y": y }),
                None => json!({ "command": "click", "at": target.to_object() }),
            },
            Self::Drag { from, to } => json!({
                "command": "drag",
                "from": from.to_pointer(),
                "to": to.to_pointer(),
            }),
            Self::TypeText(text) => json!({ "command": "type_text", "text": text }),
            Self::PressKey(key) => json!({ "command": "key_tap", "key": key.name() }),
            Self::HoldKey(key) => json!({ "command": "key_down", "key": key.name() }),
            Self::ReleaseKey(key) => json!({ "command": "key_up", "key": key.name() }),
            Self::StepFrames(frames) => json!({ "command": "step_frames", "frames": frames }),
            Self::Read(check) => json!({ "command": "read", "check": check }),
            Self::ReadWith { check, arguments } => {
                json!({ "command": "read", "check": check, "arguments": arguments })
            }
            Self::Screenshot { path, region } => {
                let mut object = Map::new();
                object.insert("command".to_owned(), json!("screenshot"));
                object.insert("path".to_owned(), json!(path));
                if let Some(region) = region {
                    object.insert("region".to_owned(), region.to_object());
                }
                Value::Object(object)
            }
            Self::WaitUntil { check, timeout } => {
                let mut object = Map::new();
                object.insert("command".to_owned(), json!("wait_until"));
                check.add_to(&mut object);
                object.insert("timeout_seconds".to_owned(), json!(timeout.as_secs_f64()));
                Value::Object(object)
            }
            Self::TimeFixedStep(step) => json!({
                "command": "time_fixed_step",
                "milliseconds": milliseconds(*step),
            }),
            Self::Quit => json!({ "command": "quit" }),
            Self::Custom(method) => json!({ "command": "remote", "method": method }),
            Self::Line(text) => json!(text),
            Self::WindowMinimize => json!({ "command": "window_minimize" }),
            Self::WindowRestore => json!({ "command": "window_restore" }),
            Self::Focus(focused) => json!({ "command": "focus", "focused": focused }),
            Self::Resize { width, height } => {
                json!({ "command": "resize", "width": width, "height": height })
            }
        }
    }

    /// Why the game would misread or refuse this command, found before anything is sent.
    pub(crate) fn problem(&self) -> Option<String> {
        match self {
            Self::Click(target) => target.problem("click", ""),
            Self::Drag { from, to } => from
                .problem("drag", "from ")
                .or_else(|| to.problem("drag", "to ")),
            Self::Screenshot {
                region: Some(region),
                ..
            } => region.problem("screenshot", "region "),
            Self::WaitUntil { check, timeout } => {
                timeout_problem(*timeout).or_else(|| check.problem())
            }
            Self::TimeFixedStep(step) => fixed_step_problem(*step),
            Self::Resize { width, height } => window_size_problem(*width, *height),
            _ => None,
        }
    }

    /// How long the client lets the game take for this command before it gives up.
    pub(crate) fn time_limit(&self) -> Duration {
        const DEFAULT_LIMIT: Duration = Duration::from_secs(120);
        const MARGIN: Duration = Duration::from_secs(30);
        match self {
            Self::WaitUntil { timeout, .. } => timeout.saturating_add(MARGIN),
            // The game gives up on its own after 60 seconds.
            Self::WaitForFirstFrame => Duration::from_secs(60) + MARGIN,
            _ => DEFAULT_LIMIT,
        }
    }
}

impl fmt::Display for Command {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WaitForFirstFrame => write!(formatter, "wait_until_drawn"),
            Self::Click(target) => write!(formatter, "click {target}"),
            Self::Drag { from, to } => write!(formatter, "drag {from} to {to}"),
            Self::TypeText(text) => write!(formatter, "type_text {text:?}"),
            Self::PressKey(key) => write!(formatter, "key_tap {key}"),
            Self::HoldKey(key) => write!(formatter, "key_down {key}"),
            Self::ReleaseKey(key) => write!(formatter, "key_up {key}"),
            Self::StepFrames(frames) => write!(formatter, "step_frames {frames}"),
            Self::Read(check) => write!(formatter, "read {check}"),
            Self::ReadWith { check, arguments } => write!(formatter, "read {check} {arguments}"),
            Self::Screenshot { path, region } => {
                write!(formatter, "screenshot {path:?}")?;
                match region {
                    Some(region) => write!(formatter, " region {region}"),
                    None => Ok(()),
                }
            }
            Self::WaitUntil { check, timeout } => write!(
                formatter,
                "wait_until {check} within {}",
                crate::error::format_seconds(*timeout)
            ),
            Self::TimeFixedStep(step) => {
                write!(formatter, "time_fixed_step {}ms", milliseconds(*step))
            }
            Self::Quit => write!(formatter, "quit"),
            Self::Custom(method) => write!(formatter, "remote {method}"),
            Self::Line(text) => write!(formatter, "{text}"),
            Self::WindowMinimize => write!(formatter, "window_minimize"),
            Self::WindowRestore => write!(formatter, "window_restore"),
            Self::Focus(focused) => write!(formatter, "focus {focused}"),
            Self::Resize { width, height } => write!(formatter, "resize {width} by {height}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn click_by_name_text_and_pixel() {
        assert_eq!(
            Command::Click(Target::named("New Game")).to_json(),
            json!({"command":"click","at":{"target":"name","name":"New Game"}})
        );
        assert_eq!(
            Command::Click(Target::text("Options")).to_json(),
            json!({"command":"click","at":{"target":"ui_text","text":"Options"}})
        );
        assert_eq!(
            Command::Click(Target::pixel(10.0, 20.5)).to_json(),
            json!({"command":"click","x":10.0,"y":20.5})
        );
    }

    #[test]
    fn drag_uses_pointer_positions() {
        let command = Command::Drag {
            from: Target::named("Volume Handle"),
            to: Target::named("Volume Slider").at_fraction(0.25, 0.5),
        };
        assert_eq!(
            command.to_json(),
            json!({
                "command": "drag",
                "from": {"target": "name", "name": "Volume Handle"},
                "to": {"target": "name", "name": "Volume Slider", "fraction": [0.25, 0.5]},
            })
        );
        let pixels = Command::Drag {
            from: Target::pixel(1.0, 2.0),
            to: Target::pixel(3.0, 4.0),
        };
        assert_eq!(
            pixels.to_json(),
            json!({"command":"drag","from":[1.0,2.0],"to":[3.0,4.0]})
        );
    }

    #[test]
    fn resize_refuses_sizes_the_game_refuses() {
        for (width, height) in [(0, 600), (800, 0), (8193, 600), (800, 8193)] {
            let problem = Command::Resize { width, height }
                .problem()
                .expect("the game refuses this size");
            assert!(
                problem.contains(&format!("got {width} by {height}")),
                "{problem}"
            );
        }
        for (width, height) in [(1, 1), (8192, 8192)] {
            assert_eq!(Command::Resize { width, height }.problem(), None);
        }
    }

    #[test]
    fn a_named_target_carries_its_camera() {
        let target = Target::named("Player").camera("WorldCamera");
        assert_eq!(
            target.to_string(),
            "\"Player\" through camera \"WorldCamera\""
        );
        let command = Command::Click(target);
        assert_eq!(command.problem(), None);
        assert_eq!(
            command.to_json(),
            json!({"command":"click","at":{"target":"name","name":"Player","camera":"WorldCamera"}})
        );
    }

    #[test]
    fn a_camera_is_refused_unless_the_target_is_named() {
        for target in [
            Target::pixel(1.0, 2.0).camera("WorldCamera"),
            Target::text("Play").camera("WorldCamera"),
            Target::kind("cell").camera("WorldCamera"),
        ] {
            assert_eq!(
                Command::Click(target).problem().as_deref(),
                Some("click camera only applies to a Name target; remove .camera(\"WorldCamera\")")
            );
        }
        assert_eq!(
            Command::Click(Target::named("a").camera(""))
                .problem()
                .as_deref(),
            Some("click camera name is empty; give the camera's Name")
        );
    }

    #[test]
    fn custom_target_carries_its_arguments() {
        let target = Target::kind("cell").with("column", 3).with("row", 5);
        assert_eq!(
            Command::Click(target).to_json(),
            json!({"command":"click","at":{"target":"cell","column":3,"row":5}})
        );
    }

    #[test]
    fn reserved_argument_names_do_not_replace_the_kind_or_the_fraction() {
        let target = Target::kind("cell")
            .with("target", "other")
            .with("fraction", json!([9, 9]))
            .at_fraction(0.5, 0.5);
        assert_eq!(
            Command::Click(target).to_json(),
            json!({"command":"click","at":{"target":"cell","fraction":[0.5,0.5]}})
        );
    }

    #[test]
    fn check_conditions_in_words() {
        assert_eq!(
            Check::new("state").equals("Playing").condition_text(),
            "equal \"Playing\""
        );
        assert_eq!(
            Check::new("hp").greater_than(0).condition_text(),
            "go above 0"
        );
        assert_eq!(Check::new("hp").condition_text(), "return a value");
    }

    #[test]
    fn keys_text_and_frames() {
        assert_eq!(
            Command::PressKey(Key::Enter).to_json(),
            json!({"command":"key_tap","key":"Enter"})
        );
        assert_eq!(
            Command::HoldKey(Key::ShiftLeft).to_json(),
            json!({"command":"key_down","key":"ShiftLeft"})
        );
        assert_eq!(
            Command::ReleaseKey(Key::ShiftLeft).to_json(),
            json!({"command":"key_up","key":"ShiftLeft"})
        );
        assert_eq!(
            Command::TypeText("Ayla".to_owned()).to_json(),
            json!({"command":"type_text","text":"Ayla"})
        );
        assert_eq!(
            Command::StepFrames(2).to_json(),
            json!({"command":"step_frames","frames":2})
        );
    }

    #[test]
    fn read_screenshot_quit_custom_and_line() {
        assert_eq!(
            Command::Read("player_hp".to_owned()).to_json(),
            json!({"command":"read","check":"player_hp"})
        );
        assert_eq!(
            Command::WaitForFirstFrame.to_json(),
            json!({"command":"wait_until_drawn"})
        );
        assert_eq!(
            Command::Screenshot {
                path: "shot.png".to_owned(),
                region: None
            }
            .to_json(),
            json!({"command":"screenshot","path":"shot.png"})
        );
        assert_eq!(
            Command::Screenshot {
                path: "shot.png".to_owned(),
                region: Some(Target::text("Options"))
            }
            .to_json(),
            json!({
                "command":"screenshot","path":"shot.png",
                "region":{"target":"ui_text","text":"Options"}
            })
        );
        assert_eq!(Command::Quit.to_json(), json!({"command":"quit"}));
        assert_eq!(
            Command::Custom("demo/typed_text".to_owned()).to_json(),
            json!({"command":"remote","method":"demo/typed_text"})
        );
        assert_eq!(
            Command::line("key_tap Escape").to_json(),
            json!("key_tap Escape")
        );
    }

    #[test]
    fn wait_until_and_fixed_step() {
        let command = Command::WaitUntil {
            check: Check::new("state").equals("Playing"),
            timeout: Duration::from_secs(5),
        };
        assert_eq!(
            command.to_json(),
            json!({
                "command":"wait_until","check":"state","equals":"Playing","timeout_seconds":5.0
            })
        );
        assert_eq!(
            Command::TimeFixedStep(Duration::from_millis(16)).to_json(),
            json!({"command":"time_fixed_step","milliseconds":16.0})
        );
    }

    #[test]
    fn check_comparisons_and_arguments() {
        let mut object = Map::new();
        Check::new("hp").less_than(5).add_to(&mut object);
        assert_eq!(Value::Object(object), json!({"check":"hp","less_than":5.0}));

        let mut object = Map::new();
        Check::new("hp").greater_than(1.5).add_to(&mut object);
        assert_eq!(
            Value::Object(object),
            json!({"check":"hp","greater_than":1.5})
        );

        let mut object = Map::new();
        Check::new("hp")
            .with_arguments(json!({"slot": 1}))
            .not_equals(0)
            .add_to(&mut object);
        assert_eq!(
            Value::Object(object),
            json!({"check":"hp","arguments":{"slot":1},"not_equals":0})
        );

        let mut object = Map::new();
        Check::new("hp").add_to(&mut object);
        assert_eq!(Value::Object(object), json!({"check":"hp"}));
    }

    #[test]
    fn the_last_comparison_wins() {
        let check = Check::new("hp").equals(1).greater_than(3);
        assert_eq!(check.to_string(), "hp > 3");
    }

    #[test]
    fn read_with_carries_its_arguments() {
        let command = Command::ReadWith {
            check: "resource".to_owned(),
            arguments: json!({"type": "Score", "path": ".points"}),
        };
        assert_eq!(
            command.to_json(),
            json!({
                "command": "read",
                "check": "resource",
                "arguments": {"type": "Score", "path": ".points"},
            })
        );
        let single = Command::ReadWith {
            check: "hp".to_owned(),
            arguments: json!({"slot": 1}),
        };
        assert_eq!(single.to_string(), "read hp {\"slot\":1}");
    }

    #[test]
    fn time_limit_survives_a_huge_timeout() {
        let command = Command::WaitUntil {
            check: Check::new("state"),
            timeout: Duration::MAX,
        };
        assert_eq!(command.time_limit(), Duration::MAX);
    }

    #[test]
    fn a_wait_until_timeout_must_be_above_zero_and_at_most_an_hour() {
        let wait = |timeout| Command::WaitUntil {
            check: Check::new("state"),
            timeout,
        };
        assert_eq!(wait(Duration::from_secs(3600)).problem(), None);
        assert_eq!(wait(Duration::from_millis(1)).problem(), None);
        for timeout in [Duration::ZERO, Duration::from_secs(3601), Duration::MAX] {
            let problem = wait(timeout).problem().expect("refused");
            assert!(problem.contains("above 0 and at most 3600"), "{problem}");
        }
    }

    #[test]
    fn a_fixed_step_must_be_at_most_ten_seconds() {
        assert_eq!(Command::TimeFixedStep(Duration::ZERO).problem(), None);
        assert_eq!(
            Command::TimeFixedStep(Duration::from_secs(10)).problem(),
            None
        );
        let problem = Command::TimeFixedStep(Duration::from_millis(10_001))
            .problem()
            .expect("refused");
        assert!(problem.contains("at most 10000 milliseconds"), "{problem}");
    }

    #[test]
    fn non_finite_numbers_are_named_with_their_command_and_field() {
        assert_eq!(
            Command::Click(Target::pixel(f32::NAN, 1.0))
                .problem()
                .as_deref(),
            Some("click x is NaN; numbers must be finite")
        );
        assert_eq!(
            Command::Click(Target::pixel(1.0, f32::INFINITY))
                .problem()
                .as_deref(),
            Some("click y is inf; numbers must be finite")
        );
        assert_eq!(
            Command::Click(Target::named("a").at_fraction(0.5, f32::NEG_INFINITY))
                .problem()
                .as_deref(),
            Some("click fraction y is -inf; numbers must be finite")
        );
        let drag = Command::Drag {
            from: Target::pixel(0.0, 0.0),
            to: Target::pixel(f32::NAN, 0.0),
        };
        assert_eq!(
            drag.problem().as_deref(),
            Some("drag to x is NaN; numbers must be finite")
        );
        let screenshot = Command::Screenshot {
            path: "a.png".to_owned(),
            region: Some(Target::pixel(0.0, f32::NAN)),
        };
        assert_eq!(
            screenshot.problem().as_deref(),
            Some("screenshot region y is NaN; numbers must be finite")
        );
        let wait = Command::WaitUntil {
            check: Check::new("hp").less_than(f64::NAN),
            timeout: Duration::from_secs(1),
        };
        assert_eq!(
            wait.problem().as_deref(),
            Some("wait_until less_than is NaN; numbers must be finite")
        );
        assert_eq!(Command::Click(Target::pixel(1.0, 2.0)).problem(), None);
    }

    #[derive(serde::Serialize)]
    struct Unit {
        speed: f64,
    }

    fn wait(check: Check) -> Command {
        Command::WaitUntil {
            check,
            timeout: Duration::from_secs(1),
        }
    }

    #[test]
    fn a_non_finite_number_inside_a_check_value_is_refused_by_name() {
        for bad in [f64::NAN, f64::INFINITY] {
            let units = vec![Unit { speed: 1.0 }, Unit { speed: bad }];
            let problem = wait(Check::new("a").equals(&units))
                .problem()
                .expect("refused");
            assert_eq!(
                problem,
                format!("wait_until equals is {bad} at [1].speed; numbers must be finite")
            );
            let problem = wait(Check::new("a").not_equals(vec![bad]))
                .problem()
                .expect("refused");
            assert_eq!(
                problem,
                format!("wait_until not_equals is {bad} at [0]; numbers must be finite")
            );
            let problem = wait(Check::new("a").with_arguments(vec![vec![bad]]))
                .problem()
                .expect("refused");
            assert_eq!(
                problem,
                format!("wait_until with_arguments is {bad} at [0][0]; numbers must be finite")
            );
            let target = Target::kind("cell").with("row", units);
            let problem = Command::Click(target).problem().expect("refused");
            assert_eq!(
                problem,
                format!("click target with(\"row\") is {bad} at [1].speed; numbers must be finite")
            );
        }
    }

    #[test]
    fn a_later_good_argument_of_the_same_name_clears_the_problem() {
        let target = Target::kind("cell").with("row", f64::NAN).with("row", 1.0);
        assert_eq!(Command::Click(target).problem(), None);
        let target = Target::kind("cell")
            .with("row", f64::NAN)
            .with("column", 1.0);
        assert!(Command::Click(target).problem().is_some());
    }

    #[test]
    fn nan_is_found_in_newtypes_variants_and_options() {
        #[derive(serde::Serialize)]
        struct Wrapper(f64);
        #[derive(serde::Serialize)]
        enum Shape {
            Pair(f64, f64),
            Named { size: f64 },
        }
        #[derive(serde::Serialize)]
        struct Optional {
            speed: Option<f64>,
        }
        let problem = |check: Check| wait(check).problem().expect("refused");
        assert_eq!(
            problem(Check::new("a").equals(Wrapper(f64::NAN))),
            "wait_until equals is NaN; numbers must be finite"
        );
        assert_eq!(
            problem(Check::new("a").equals(Shape::Pair(1.0, f64::NAN))),
            "wait_until equals is NaN at [1]; numbers must be finite"
        );
        assert_eq!(
            problem(Check::new("a").equals(Shape::Named {
                size: f64::INFINITY
            })),
            "wait_until equals is inf at size; numbers must be finite"
        );
        assert_eq!(
            problem(Check::new("a").equals(Optional {
                speed: Some(f64::NAN)
            })),
            "wait_until equals is NaN at speed; numbers must be finite"
        );
    }

    #[test]
    fn a_later_comparison_replaces_an_earlier_problem() {
        let check = Check::new("a").equals(f64::NAN).greater_than(1);
        assert_eq!(wait(check).problem(), None);
        let check = Check::new("a").equals(f64::NAN).equals(1);
        assert_eq!(wait(check).problem(), None);
    }

    #[test]
    fn finite_values_keep_their_json() {
        let mut object = Map::new();
        Check::new("state").equals("Playing").add_to(&mut object);
        assert_eq!(
            Value::Object(object),
            json!({"check":"state","equals":"Playing"})
        );
        let mut object = Map::new();
        Check::new("hp")
            .equals(20)
            .with_arguments(json!({"row": 3}))
            .add_to(&mut object);
        assert_eq!(
            Value::Object(object),
            json!({"check":"hp","arguments":{"row":3},"equals":20})
        );
        let check = Check::new("a").equals(Unit { speed: 2.5 });
        assert_eq!(check.to_string(), "a == {\"speed\":2.5}");
        assert_eq!(wait(check).problem(), None);
    }

    #[test]
    fn display_texts() {
        assert_eq!(
            Command::Click(Target::named("Nonexistent Button")).to_string(),
            "click \"Nonexistent Button\""
        );
        assert_eq!(
            Target::named("Slider").at_fraction(0.25, 0.5).to_string(),
            "\"Slider\" at (0.25, 0.5)"
        );
        assert_eq!(Target::pixel(1.0, 2.0).to_string(), "pixel (1, 2)");
        assert_eq!(
            Command::WaitUntil {
                check: Check::new("state").equals("Playing"),
                timeout: Duration::from_secs(5),
            }
            .to_string(),
            "wait_until state == \"Playing\" within 5.0s"
        );
        assert_eq!(
            Command::line("key_tap Escape").to_string(),
            "key_tap Escape"
        );
        assert_eq!(
            Command::TimeFixedStep(Duration::from_millis(16)).to_string(),
            "time_fixed_step 16ms"
        );
    }
}
