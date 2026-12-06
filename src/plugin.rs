//! The public plugin.

use std::{fmt, path::PathBuf};

use bevy::{
    prelude::*,
    remote::{RemotePlugin, http::DEFAULT_PORT},
};

use crate::{
    checks::DriverChecksPlugin,
    clipboard_check::DriverClipboardCheckPlugin,
    clipboard_injection::DriverClipboardPlugin,
    executor::DriverExecutorPlugin,
    gamepad_injection::DriverGamepadPlugin,
    hover_check::DriverHoverCheckPlugin,
    injection::DriverWindowEventPlugin,
    real_input::{DriverRealInputPlugin, place_window_off_screen_for_scripts},
    remote::{DriverRemotePlugin, add_driver_methods_to_game_remote},
    render_readiness::DriverRenderReadinessPlugin,
    script_file::{load_script_file, log_driver_startup_with_remote, script_path_from_arguments},
    seed::{DriverSeedPlugin, seed_from_arguments},
    state_handlers::DriverStateHandlersPlugin,
    status::DriverStatus,
    steps::DriverQueue,
    targets::DriverTargetsPlugin,
    time_control::DriverTimeControlPlugin,
    window_control::{apply_window_size_from_arguments, warn_window_size_flag_when_idle},
};

const PORT_ARGUMENT: &str = "--drive-port";

/// Why a `--drive-port` argument could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortArgumentError {
    /// `--drive-port` was the last argument, with no value after it.
    MissingValue,
    /// The value is not a port number from 1 to 65535. Port 0 is refused.
    InvalidValue(String),
}

impl fmt::Display for PortArgumentError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingValue => write!(
                formatter,
                "{PORT_ARGUMENT} needs a port number after it; using the plugin's port or {DEFAULT_PORT}"
            ),
            Self::InvalidValue(value) => write!(
                formatter,
                "{PORT_ARGUMENT} value {value:?} is not usable: give a port from 1 to 65535 (port \
                 0 asks the system for any free port, which no client could find); using the \
                 plugin's port or {DEFAULT_PORT}"
            ),
        }
    }
}

impl std::error::Error for PortArgumentError {}

/// The `--drive-port` value that turns the remote-control port off.
const PORT_OFF_VALUE: &str = "off";

fn parse_port_value(value: &str) -> Result<u16, PortArgumentError> {
    match value.parse::<u16>() {
        Ok(0) | Err(_) => Err(PortArgumentError::InvalidValue(value.to_owned())),
        Ok(port) => Ok(port),
    }
}

/// The value of the last `--drive-port` flag, as text. `Err` when the last flag has no value.
fn last_port_value(
    arguments: impl IntoIterator<Item = String>,
) -> Result<Option<String>, PortArgumentError> {
    let mut arguments = arguments.into_iter();
    let mut last = Ok(None);
    while let Some(argument) = arguments.next() {
        if argument == PORT_ARGUMENT {
            last = arguments
                .next()
                .map(Some)
                .ok_or(PortArgumentError::MissingValue);
        } else if let Some(value) = argument.strip_prefix("--drive-port=") {
            last = Ok(Some(value.to_owned()));
        }
    }
    last
}

/// Whether the last `--drive-port` flag says `off`: no remote-control port at all.
fn remote_turned_off(arguments: impl IntoIterator<Item = String>) -> bool {
    matches!(last_port_value(arguments), Ok(Some(value)) if value == PORT_OFF_VALUE)
}

/// Finds the port in process arguments, as `--drive-port <port>` or `--drive-port=<port>`. The
/// first argument is the program name and is ignored by callers. The last occurrence wins, so an
/// earlier bad value is ignored when a later flag is good. The value `off` (no remote port) gives
/// `Ok(None)`, as when the flag is absent.
///
/// # Errors
///
/// Returns [`PortArgumentError`] when the last flag has no value or the value is not a port from
/// 1 to 65535 or `off`.
pub fn port_from_arguments(
    arguments: impl IntoIterator<Item = String>,
) -> Result<Option<u16>, PortArgumentError> {
    match last_port_value(arguments)? {
        None => Ok(None),
        Some(value) if value == PORT_OFF_VALUE => Ok(None),
        Some(value) => parse_port_value(&value).map(Some),
    }
}

/// Settings the startup systems read. Inserted only when the driver is active.
#[derive(Resource, Debug, Clone)]
pub struct DriverSettings {
    /// BRP HTTP port: the `--drive-port` argument, else the plugin's port, else bevy_remote's
    /// default. `None` when the driver reuses the game's own `RemotePlugin`, whose port the game
    /// chose.
    pub port: Option<u16>,
    /// Script to load at startup when `--drive-script` is absent.
    pub script_path: Option<PathBuf>,
    /// Whether injected cursor moves also write `Window::cursor_position`.
    pub update_window_cursor_position: bool,
    /// Whether a script run starts with the primary window off every monitor.
    pub off_screen_for_scripts: bool,
    /// Whether a screenshot taken while shader pipelines have failed to compile still counts as
    /// passed.
    pub allow_failed_pipelines: bool,
}

/// Present while the driver is idle: nothing activated it, so it adds no per-frame work.
#[derive(Resource, Debug)]
pub(crate) struct DriverIdle;

/// Present when the run has no remote-control port (`--drive-port off`): the driver still runs
/// its script, but serves no `drive/*` methods.
#[derive(Resource, Debug)]
pub(crate) struct DriverWithoutRemote;

/// A `--drive-port` problem found while building the plugin, reported once the status exists.
#[derive(Resource, Debug)]
struct PortArgumentProblem(String);

/// What the plugin decided from its fields and the process arguments.
#[derive(Debug, PartialEq, Eq)]
struct Activation {
    active: bool,
    /// False for `--drive-port off`: no `RemotePlugin` is added and no methods are served.
    remote: bool,
    port_requested: bool,
    port: u16,
    port_problem: Option<String>,
}

/// Lets an automated tester inject input and take screenshots in a running game.
///
/// The plugin stays idle unless something activates it: the `--drive-script <path>` or
/// `--drive-port <port>` process argument, [`InputDriverPlugin::script_path`], or
/// [`InputDriverPlugin::port`]. An idle plugin adds no BRP server, no input blocking, and no
/// driver systems except one change check on `DriverSeed` per frame, so a game can ship it behind a cargo feature and run plainly.
/// [`DriverSeed`](crate::DriverSeed) and the registration methods of
/// [`DriverAppExt`](crate::DriverAppExt) work either way.
///
/// An active driver adds `RemotePlugin` and `RemoteHttpPlugin` itself. A game that wants its own
/// BRP settings adds `RemotePlugin` first, and the driver then reuses it: it adds only its
/// `drive/*` methods and keeps the game's HTTP port, ignoring `--drive-port` and
/// [`InputDriverPlugin::port`] with a warning. The game's `RemotePlugin` must come before this
/// plugin; added after it, Bevy panics with "plugin already added".
///
/// ```ignore
/// app.add_plugins(RemotePlugin::default())          // the game's own BRP, first
///    .add_plugins(InputDriverPlugin::default());    // driver reuses it when active
/// ```
///
/// Add this plugin after `DefaultPlugins`.
#[derive(Debug, Clone)]
pub struct InputDriverPlugin {
    /// BRP HTTP port on 127.0.0.1. Setting it activates the driver. The `--drive-port <port>`
    /// process argument overrides it. A driver activated by a script alone uses bevy_remote's
    /// default, 15702.
    pub port: Option<u16>,
    /// Script of JSON Lines commands to run at startup. Setting it activates the driver. The
    /// `--drive-script <path>` process argument overrides it.
    pub script_path: Option<PathBuf>,
    /// Seed stored in `DriverSeed`. The `--seed <u64>` process argument overrides it. A seed alone
    /// does not activate the driver.
    pub seed: Option<u64>,
    /// Also write injected cursor positions to `Window::cursor_position`, for games that call
    /// `window.cursor_position()`. Defaults to false.
    ///
    /// The write bypasses change detection, but `bevy_winit` compares each changed window with
    /// a private cache, so any later change to the `Window` (a title, a cursor icon) warps the
    /// user's real OS cursor to the injected position. Turn it on only for unattended runs.
    pub update_window_cursor_position: bool,
    /// When a script is given (`--drive-script` or [`InputDriverPlugin::script_path`]) and the
    /// process arguments lack `--drive-on-screen`, start the primary window far off every monitor and
    /// unfocused, so it neither covers the user's screen nor steals focus. The `--drive-off-screen`
    /// argument does the same for a live run without a script; `--drive-on-screen` wins over it.
    /// Setting it to false also ignores `--drive-off-screen`. Defaults to true.
    pub off_screen_for_scripts: bool,
    /// Let a screenshot pass even while shader pipelines have failed to compile. Defaults to
    /// false: such a screenshot is still saved, but counts in `screenshots_failed`, since its
    /// image may be blank. Turn it on for a game with known, harmless pipeline failures. It does
    /// not change the pipeline check of `wait_until_drawn`.
    pub allow_failed_pipelines: bool,
}

impl Default for InputDriverPlugin {
    fn default() -> Self {
        Self {
            port: None,
            script_path: None,
            seed: None,
            update_window_cursor_position: false,
            off_screen_for_scripts: true,
            allow_failed_pipelines: false,
        }
    }
}

impl InputDriverPlugin {
    // A malformed flag still activates the driver, because the caller meant to use it: a bad
    // script flag then exits with the script-not-run code, and a bad port flag is reported and
    // falls back to the plugin's port.
    fn activation(&self, arguments: &[String]) -> Activation {
        let script = script_path_from_arguments(arguments.iter().cloned());
        let port = port_from_arguments(arguments.iter().cloned());
        let remote = !remote_turned_off(arguments.iter().cloned());
        // `off` beats the plugin's port, so a port alone never activates a run that said off.
        let port_requested = remote && (!matches!(port, Ok(None)) || self.port.is_some());
        let active = !matches!(script, Ok(None)) || self.script_path.is_some() || port_requested;
        let resolved_port = match port {
            Ok(Some(flag_port)) => flag_port,
            Ok(None) | Err(_) => self.port.unwrap_or(DEFAULT_PORT),
        };
        Activation {
            active,
            remote,
            port_requested,
            port: resolved_port,
            port_problem: port.err().map(|problem| problem.to_string()),
        }
    }
}

fn log_driver_idle() {
    info!("input driver idle; pass --drive-script <path> or --drive-port {DEFAULT_PORT} to use it");
}

fn report_port_argument_problem(
    problem: Res<PortArgumentProblem>,
    mut status: ResMut<DriverStatus>,
) {
    status.record_error(problem.0.clone());
}

impl Plugin for InputDriverPlugin {
    fn build(&self, app: &mut App) {
        let arguments: Vec<String> = std::env::args().skip(1).collect();
        self.build_with_arguments(app, &arguments);
    }

    // After every plugin was built, so the primary window exists, and before the runner creates
    // the operating system window, so it never shows on screen first.
    fn finish(&self, app: &mut App) {
        if app.world().contains_resource::<DriverIdle>() {
            warn_window_size_flag_when_idle();
            return;
        }
        apply_window_size_from_arguments(app.world_mut());
        place_window_off_screen_for_scripts(
            app.world_mut(),
            self.off_screen_for_scripts,
            self.script_path.as_deref(),
        );
    }
}

impl InputDriverPlugin {
    fn build_with_arguments(&self, app: &mut App, arguments: &[String]) {
        // Registration and the seed work in both modes. The status and queue are plain data that
        // the seed and the check helpers expect to exist.
        app.init_resource::<DriverStatus>()
            .init_resource::<DriverQueue>()
            .add_plugins((
                DriverSeedPlugin { seed: self.seed },
                DriverStateHandlersPlugin,
                DriverChecksPlugin,
                DriverHoverCheckPlugin,
                DriverClipboardCheckPlugin,
                DriverTargetsPlugin,
            ));

        let activation = self.activation(arguments);
        if !activation.active {
            // The status is not served while idle, so a bad `--seed` would otherwise be silent.
            if let Err(problem) = seed_from_arguments(arguments.iter().cloned()) {
                warn!("input driver: {problem}");
            }
            app.insert_resource(DriverIdle)
                .add_systems(Startup, log_driver_idle);
            return;
        }

        // A game that added its own `RemotePlugin` first keeps it, and its HTTP port.
        let reuse_game_remote = app.is_plugin_added::<RemotePlugin>();
        app.insert_resource(DriverSettings {
            port: (activation.remote && !reuse_game_remote).then_some(activation.port),
            script_path: self.script_path.clone(),
            update_window_cursor_position: self.update_window_cursor_position,
            off_screen_for_scripts: self.off_screen_for_scripts,
            allow_failed_pipelines: self.allow_failed_pipelines,
        })
        .add_plugins((
            DriverRealInputPlugin,
            DriverGamepadPlugin,
            DriverWindowEventPlugin,
            DriverClipboardPlugin,
            DriverExecutorPlugin,
            DriverTimeControlPlugin,
            DriverRenderReadinessPlugin,
        ))
        .add_systems(
            Startup,
            (load_script_file, log_driver_startup_with_remote).chain(),
        );

        if !activation.remote {
            app.insert_resource(DriverWithoutRemote);
        } else if reuse_game_remote {
            add_driver_methods_to_game_remote(app);
            if activation.port_requested {
                warn!(
                    "input driver: the game's own RemotePlugin settings decide the port, so \
                     --drive-port and the plugin's port are ignored"
                );
            }
        } else {
            app.add_plugins(DriverRemotePlugin {
                port: activation.port,
            });
        }

        if let Some(problem) = activation.port_problem {
            error!("input driver: {problem}");
            app.insert_resource(PortArgumentProblem(problem))
                .add_systems(Startup, report_port_argument_problem);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use bevy::remote::RemoteMethods;

    use super::*;
    use crate::{
        DriverAppExt, checks::DriverChecks, real_input::RealInputBlocking, seed::DriverSeed,
        targets::DriverTargets,
    };

    fn arguments(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn finds_port_argument_in_both_forms() {
        assert_eq!(
            port_from_arguments(arguments(&["--drive-port", "9000"])),
            Ok(Some(9000))
        );
        assert_eq!(
            port_from_arguments(arguments(&["--drive-port=8123"])),
            Ok(Some(8123))
        );
        assert_eq!(port_from_arguments(arguments(&["--other"])), Ok(None));
    }

    #[test]
    fn rejects_missing_and_invalid_port_values() {
        assert_eq!(
            port_from_arguments(arguments(&["--drive-port"])),
            Err(PortArgumentError::MissingValue)
        );
        assert_eq!(
            port_from_arguments(arguments(&["--drive-port", "70000"])),
            Err(PortArgumentError::InvalidValue("70000".to_owned()))
        );
        assert!(port_from_arguments(arguments(&["--drive-port=abc"])).is_err());
    }

    #[test]
    fn port_zero_is_refused_with_an_explanation() {
        let problem = port_from_arguments(arguments(&["--drive-port=0"]))
            .expect_err("port 0 should be refused");
        assert!(problem.to_string().contains("1 to 65535"), "{problem}");
    }

    #[test]
    fn the_last_port_flag_wins() {
        assert_eq!(
            port_from_arguments(arguments(&["--drive-port=abc", "--drive-port", "9001"])),
            Ok(Some(9001))
        );
        assert_eq!(
            port_from_arguments(arguments(&["--drive-port=9001", "--drive-port=abc"])),
            Err(PortArgumentError::InvalidValue("abc".to_owned()))
        );
    }

    #[test]
    fn no_flags_and_no_fields_stay_idle() {
        let activation = InputDriverPlugin::default().activation(&arguments(&["--seed", "4"]));
        assert!(!activation.active);
    }

    #[test]
    fn the_off_screen_flag_alone_stays_idle_and_with_a_port_activates() {
        let plugin = InputDriverPlugin::default();
        assert!(
            !plugin
                .activation(&arguments(&["--drive-off-screen"]))
                .active
        );
        let with_port = plugin.activation(&arguments(&["--drive-port", "7", "--drive-off-screen"]));
        assert!(with_port.active);
        assert_eq!(with_port.port, 7);
        let with_on_screen = plugin.activation(&arguments(&[
            "--drive-port",
            "7",
            "--drive-off-screen",
            "--drive-on-screen",
        ]));
        assert!(with_on_screen.active);
    }

    #[test]
    fn a_script_flag_or_field_activates_on_the_default_port() {
        let plugin = InputDriverPlugin::default();
        let from_flag = plugin.activation(&arguments(&["--drive-script", "a.jsonl"]));
        assert!(from_flag.active);
        assert_eq!(from_flag.port, DEFAULT_PORT);

        let from_old_flag = plugin.activation(&arguments(&["--input-script", "a.jsonl"]));
        assert!(from_old_flag.active);
        assert_eq!(from_old_flag.port, DEFAULT_PORT);

        let plugin = InputDriverPlugin {
            script_path: Some(Path::new("a.jsonl").to_path_buf()),
            ..InputDriverPlugin::default()
        };
        let from_field = plugin.activation(&[]);
        assert!(from_field.active);
        assert_eq!(from_field.port, DEFAULT_PORT);
    }

    #[test]
    fn a_port_flag_or_field_activates_and_the_flag_wins() {
        let plugin = InputDriverPlugin {
            port: Some(7000),
            ..InputDriverPlugin::default()
        };
        let from_field = plugin.activation(&[]);
        assert!(from_field.active);
        assert_eq!(from_field.port, 7000);

        let from_flag = plugin.activation(&arguments(&["--drive-port=7100"]));
        assert_eq!(from_flag.port, 7100);

        let from_flag_alone =
            InputDriverPlugin::default().activation(&arguments(&["--drive-port", "7200"]));
        assert!(from_flag_alone.active);
        assert_eq!(from_flag_alone.port, 7200);
    }

    #[test]
    fn a_bad_port_flag_activates_reports_and_falls_back() {
        let activation = InputDriverPlugin {
            port: Some(7000),
            ..InputDriverPlugin::default()
        }
        .activation(&arguments(&["--drive-port=abc"]));
        assert!(activation.active);
        assert_eq!(activation.port, 7000);
        assert!(
            activation
                .port_problem
                .is_some_and(|message| message.contains("abc"))
        );
    }

    #[test]
    fn port_off_is_read_in_both_forms_and_is_not_a_port() {
        assert_eq!(
            port_from_arguments(arguments(&["--drive-port", "off"])),
            Ok(None)
        );
        assert_eq!(
            port_from_arguments(arguments(&["--drive-port=off"])),
            Ok(None)
        );
        assert!(remote_turned_off(arguments(&["--drive-port=off"])));
        assert!(!remote_turned_off(arguments(&[
            "--drive-port=off",
            "--drive-port=9"
        ])));
        assert!(!remote_turned_off(arguments(&["--other"])));
    }

    #[test]
    fn port_off_alone_stays_idle_and_with_a_script_runs_without_the_remote() {
        let plugin = InputDriverPlugin {
            port: Some(7000),
            ..InputDriverPlugin::default()
        };
        let alone = plugin.activation(&arguments(&["--drive-port", "off"]));
        assert!(!alone.active);
        assert!(!alone.remote);

        let with_script = plugin.activation(&arguments(&[
            "--drive-port=off",
            "--drive-script",
            "a.drive",
        ]));
        assert!(with_script.active);
        assert!(!with_script.remote);
        assert!(with_script.port_problem.is_none());
    }

    #[test]
    fn a_script_run_with_port_off_adds_no_remote_plugin() {
        let mut app = App::new();
        InputDriverPlugin::default().build_with_arguments(
            &mut app,
            &arguments(&["--drive-port", "off", "--drive-script", "a.drive"]),
        );
        assert!(!app.is_plugin_added::<RemotePlugin>());
        assert!(!app.is_plugin_added::<bevy::remote::http::RemoteHttpPlugin>());
        assert!(app.world().contains_resource::<DriverWithoutRemote>());
        assert!(!app.world().contains_resource::<DriverIdle>());
        assert_eq!(app.world().resource::<DriverSettings>().port, None);
    }

    #[test]
    fn port_off_keeps_a_game_remote_plugin_free_of_driver_methods() {
        let mut app = App::new();
        app.add_plugins(RemotePlugin::default());
        InputDriverPlugin::default().build_with_arguments(
            &mut app,
            &arguments(&["--drive-port=off", "--drive-script", "a.drive"]),
        );
        assert!(remote_names(&app).is_empty());
    }

    #[test]
    fn a_bad_script_flag_still_activates() {
        let activation = InputDriverPlugin::default().activation(&arguments(&["--drive-script"]));
        assert!(activation.active);
    }

    fn echo_parameters(In(parameters): In<Option<serde_json::Value>>) -> bevy::remote::BrpResult {
        Ok(parameters.unwrap_or(serde_json::Value::Null))
    }

    fn origin() -> Vec2 {
        Vec2::ZERO
    }

    fn remote_names(app: &App) -> Vec<String> {
        let methods = app.world().resource::<RemoteMethods>();
        [
            "drive/send",
            "drive/status",
            "drive/clear",
            "drive/wait",
            "drive/list",
            "game/echo",
        ]
        .into_iter()
        .filter(|name| methods.get(name).is_some())
        .map(str::to_owned)
        .collect()
    }

    #[test]
    fn an_active_driver_reuses_a_remote_plugin_the_game_added_first() {
        let mut app = App::new();
        app.add_plugins(RemotePlugin::default())
            .add_remote_method("game/echo", echo_parameters);
        InputDriverPlugin::default()
            .build_with_arguments(&mut app, &arguments(&["--drive-port", "9000"]));
        assert_eq!(remote_names(&app).len(), 6);
        assert!(!app.is_plugin_added::<bevy::remote::http::RemoteHttpPlugin>());
        assert_eq!(app.world().resource::<DriverSettings>().port, None);
    }

    #[test]
    fn an_active_driver_without_a_game_remote_plugin_adds_its_own() {
        let mut app = App::new();
        InputDriverPlugin::default()
            .build_with_arguments(&mut app, &arguments(&["--drive-port", "9000"]));
        assert!(app.is_plugin_added::<RemotePlugin>());
        assert!(app.is_plugin_added::<bevy::remote::http::RemoteHttpPlugin>());
        assert_eq!(app.world().resource::<DriverSettings>().port, Some(9000));
    }

    #[test]
    fn an_active_driver_runs_in_an_app_without_window_or_input_plugins() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        InputDriverPlugin::default().build_with_arguments(
            &mut app,
            &arguments(&["--drive-port=off", "--drive-script", "a.drive"]),
        );
        for _ in 0..5 {
            app.update();
        }
    }

    fn idle_app() -> App {
        let mut app = App::new();
        app.add_plugins(InputDriverPlugin::default());
        app
    }

    #[test]
    fn an_idle_plugin_adds_no_remote_no_blocking_and_keeps_the_seed() {
        let app = idle_app();
        let world = app.world();
        assert!(world.contains_resource::<DriverIdle>());
        assert!(world.get_resource::<RemoteMethods>().is_none());
        assert!(world.get_resource::<RealInputBlocking>().is_none());
        assert!(world.get_resource::<DriverSettings>().is_none());
        assert!(world.contains_resource::<DriverSeed>());
    }

    #[test]
    fn registration_still_works_when_idle() {
        let mut app = idle_app();
        app.add_check("five", || 5_u32)
            .add_target("origin", origin)
            .add_remote_method("game/echo", echo_parameters)
            .add_save_hooks(
                |In(_path): In<PathBuf>| Ok(()),
                |In(_path): In<PathBuf>| Ok(()),
            );
        app.world_mut().run_schedule(Startup);
        let world = app.world();
        assert!(world.resource::<DriverChecks>().get("five").is_some());
        assert!(world.resource::<DriverTargets>().get("origin").is_some());
        assert!(world.get_resource::<RemoteMethods>().is_none());
    }
}
