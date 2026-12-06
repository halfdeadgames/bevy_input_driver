//! Drive a running Bevy game with injected keyboard, mouse, scroll, touch, and gesture input,
//! and take screenshots.
//!
//! Commands arrive live over the Bevy Remote Protocol (`drive/send`) or from a JSON Lines file
//! named at launch with `--drive-script <path>`. Each command expands into per-frame steps that
//! write the same messages the windowing backend writes, so the game cannot tell injected input
//! from real input.
//!
//! Add [`InputDriverPlugin`] to the app, typically behind a cargo feature. It stays idle (no BRP
//! server, no input blocking, and no per-frame systems except one change check on `DriverSeed`)
//! until `--drive-script <path>` or `--drive-port <port>` is passed, or the plugin's
//! `script_path` or `port` field is set. Then it
//! serves BRP on the flag's port, else the field's, else 15702. Seeds and the registration methods
//! of [`DriverAppExt`] work either way.
//!
//! A game can make a launch script check itself. Register an ordinary Bevy system as a check with
//! [`DriverAppExt::add_check`], for example `app.add_check("player_hp",
//! player_hp)` for `fn player_hp(player: Single<&Health, With<Player>>) -> u32`. The system takes
//! no `In` or `In<T>` with a deserializable `T`, and returns a serializable value or bevy's
//! `Result<T>`. Then write `{"command":"expect","check":"name",
//! "arguments":<optional>,"equals":<optional>}` in the script or in `drive/send`. Instead of
//! `equals`, one of `not_equals`, `contains`, `less_than`, `at_most`, `greater_than`, or
//! `at_least` compares the returned value, and `"equals":[14,3.25],"within":0.5` accepts values within that
//! straight-line distance. Each result lands in
//! the `checks` list of `drive/status`, every failure also adds an entry to `errors` and counts
//! in `checks_failed`, and a `quit` exits with code 1 when `checks_failed` is above 0.
//! [`DriverAppExt::add_driver_state`] makes a `States` type readable by its short name, and
//! the built-in checks `resource` and `component` read any reflected resource or component.
//! [`DriverDescribe::described`] adds a description to a check or target, and the `drive/list` BRP
//! method lists everything the game offers.
//! [`DriverAppExt::add_remote_method`] adds the game's own BRP methods.
//!
//! A script can also point by meaning instead of by pixel. Register a target with
//! [`DriverAppExt::add_target`], a system that turns arguments into a logical
//! window position (a `Vec2` or bevy's `Result<Vec2>`), then write
//! `{"command":"click","at":{"target":"cell","column":3}}`. The system takes no `In` or `In<T>`
//! with a deserializable `T`, read from every key of `at` except `target`. `click`, `mouse_move`,
//! and `touch` take `at` instead of `x` and `y`, and the ends of `drag` and `touch_drag` take
//! either `[x, y]` or a target object. A target resolves right before its command runs. If it is
//! unknown or returns an error, the command sends no input, the failure lands in `errors` and
//! counts in `targets_failed`, and a `quit` exits with code 1.
//!
//! No game code is needed to point at an entity with a `Name`: a bare string, as in
//! `{"command":"click","at":"New Game"}`, is the center of that entity. It stands for the built-in
//! target `{"target":"name","name":"New Game"}`, which also takes `"fraction":[0.9,0.5]` to pick a
//! point inside a UI node. A game that registers its own target called `name` replaces the
//! built-in one; registering any other name twice panics at startup. The default `ui` feature enables UI nodes and `fraction`.
//!
//! A launch script run ends like `quit` after its last command, so `quit` is optional. The exit
//! code is 0 when everything passed, 1 when a command failed, 2 when the script could not be used
//! (a missing file, a bad line, or a check or target name nothing is registered under; nothing
//! runs), and 3 when the game exited before the script finished. A panic keeps Rust's code 101.
//!
//! The driver prints one `[drive]` line to stdout for each command result and a final `PASS` or
//! `FAIL` line, so a test runner can read the console as well as the exit code.
//!
//! A launch script whose path ends in `.drive` uses the text format instead of JSON Lines, for
//! example `key_tap Space hold_frames=3` and `expect player_hp >= 3`. See
//! [`text_script`] and `docs/script-format.md`. `drive/send` also takes `.drive` lines as strings.
//!
//! A script can call any BRP method the game serves with `{"command":"remote","method":"name",
//! "params":<optional>}`, for example `world.mutate_resources` to set up state. Methods starting
//! with `drive/` are refused when the command is parsed. An unknown or watching method, or one
//! that returns an error, adds an entry to `errors` and counts in `remote_calls_failed`, and a
//! `quit` exits with code 1.

#![warn(missing_docs)]

pub mod checks;
mod clipboard_check;
pub mod clipboard_injection;
pub mod commands;
pub mod comparison;
mod console;
mod discovery;
pub mod entity_names;
pub mod executor;
pub mod gamepad_injection;
mod hover_check;
pub mod injection;
pub mod plugin;
pub mod real_input;
mod reflect_read;
pub mod remote;
pub mod remote_call;
pub mod render_readiness;
mod report;
pub mod screenshot;
pub mod script_file;
pub mod seed;
pub mod state_handlers;
pub mod status;
pub mod steps;
mod suggest;
pub mod targets;
pub mod text_script;
pub mod time_control;
pub mod window_control;

pub use checks::{CheckOutput, CheckResult, DriverChecks, IntoDriverCheck};
pub use commands::{
    CommandParseError, DriverCommand, DriverTarget, FailureMode, PointerPosition, RegionSource,
};
pub use comparison::{Comparison, ComparisonKeys};
pub use discovery::{Described, DriverDescribe};
pub use gamepad_injection::{DriverGamepads, GamepadSlot};
pub use plugin::InputDriverPlugin;
pub use real_input::DriverGamepad;
pub use render_readiness::{FailedPipeline, RenderReadiness};
pub use seed::DriverSeed;
pub use state_handlers::{DriverAppExt, DriverStateHandlers, IntoDriverSaveHook};
pub use status::{
    ActiveWait, CommandOutcome, CommandResult, DriverStatus, LogEntry, SavedScreenshot,
};
pub use steps::{DriverQueue, DriverStep};
pub use targets::{DriverTargets, IntoDriverTarget, TargetError, TargetOutput};
pub use text_script::{TextParseError, parse_text_line};

/// The typed Rust client: launch a game and drive it from a `cargo test`. It has no Bevy
/// dependency. Turn on the `client` feature to use it as `bevy_input_driver::client`.
#[cfg(feature = "client")]
pub use bevy_input_driver_client as client;
/// Panics with the check name, the expected and actual values, and the last screenshot path when
/// a check does not hold.
#[cfg(feature = "client")]
pub use bevy_input_driver_client::assert_check;
