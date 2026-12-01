//! BRP methods: `drive/send`, `drive/status`, and `drive/clear`.

use bevy::{
    ecs::system::SystemId,
    prelude::*,
    remote::{
        BrpError, BrpResult, RemoteMethodSystemId, RemoteMethods, RemotePlugin, error_codes,
        http::RemoteHttpPlugin,
    },
};
use serde_json::{Value, json};

use crate::{
    commands::{DriverCommand, parse_marked_command_value},
    plugin::DriverIdle,
    real_input::RealInputBlocking,
    status::DriverStatus,
    steps::{DriverQueue, SourcedCommand},
    text_script::{parse_marked_text_line, strip_text_comment},
};

/// BRP method that queues one command or an array of commands.
pub const SEND_METHOD: &str = "drive/send";
/// BRP method that returns the driver status.
pub const STATUS_METHOD: &str = "drive/status";
/// BRP method that empties the queue and releases everything held.
pub const CLEAR_METHOD: &str = "drive/clear";

/// One-shot system id of a game-provided BRP method.
pub type RemoteMethodSystem = SystemId<In<Option<Value>>, BrpResult>;

/// Game methods registered before `RemotePlugin` built `RemoteMethods`.
#[derive(Resource, Debug, Default)]
pub struct PendingRemoteMethods {
    methods: Vec<(String, RemoteMethodSystem)>,
}

/// Registers the handler as the BRP method `name`, now if `RemoteMethods` exists, else when
/// [`DriverRemotePlugin`] builds or, at the latest, in `Startup`.
///
/// Names starting with `drive/` belong to the driver: they are refused with an error log and
/// nothing is registered.
pub fn register_remote_method<Marker>(
    app: &mut App,
    name: String,
    handler: impl IntoSystem<In<Option<Value>>, BrpResult, Marker> + 'static,
) {
    if name.starts_with(RESERVED_PREFIX) {
        error!(
            "input driver: refused game remote method \"{name}\": names starting with \
             \"{RESERVED_PREFIX}\" are reserved for the driver"
        );
        return;
    }
    let system = app.register_system(handler);
    if let Some(mut methods) = app.world_mut().get_resource_mut::<RemoteMethods>() {
        insert_game_method(&mut methods, name, system);
        return;
    }
    if !app.world().contains_resource::<PendingRemoteMethods>() {
        app.init_resource::<PendingRemoteMethods>()
            .add_systems(Startup, drain_pending_methods_at_startup);
    }
    app.world_mut()
        .resource_mut::<PendingRemoteMethods>()
        .methods
        .push((name, system));
}

pub(crate) const RESERVED_PREFIX: &str = "drive/";

fn insert_game_method(methods: &mut RemoteMethods, name: String, system: RemoteMethodSystem) {
    let replaced = methods.insert(name.clone(), RemoteMethodSystemId::Instant(system));
    if replaced.is_some() {
        warn!("input driver: game remote method \"{name}\" replaced an existing method");
    }
}

fn drain_pending_remote_methods(world: &mut World) {
    if !world.contains_resource::<RemoteMethods>() {
        return;
    }
    let Some(pending) = world.remove_resource::<PendingRemoteMethods>() else {
        return;
    };
    let mut methods = world.resource_mut::<RemoteMethods>();
    for (name, system) in pending.methods {
        insert_game_method(&mut methods, name, system);
    }
}

// Startup runs after every plugin is built, so a game-added `RemotePlugin` exists by now.
fn drain_pending_methods_at_startup(world: &mut World) {
    drain_pending_remote_methods(world);
    // An idle driver serves nothing by design, so unserved methods are not a problem to report.
    if world.contains_resource::<DriverIdle>() {
        return;
    }
    let Some(pending) = world.get_resource::<PendingRemoteMethods>() else {
        return;
    };
    let names: Vec<&str> = pending
        .methods
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    warn!(
        "input driver: remote methods not served because no RemotePlugin exists: {}",
        names.join(", ")
    );
}

/// Adds `RemotePlugin` with the driver methods, and the HTTP transport on `port`.
///
/// The driver adds this only when the game did not add its own `RemotePlugin` first.
pub struct DriverRemotePlugin {
    /// TCP port on 127.0.0.1.
    pub port: u16,
}

impl Plugin for DriverRemotePlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins((
            RemotePlugin::default()
                .with_method_main(SEND_METHOD, send_commands_method)
                .with_method_main(STATUS_METHOD, status_method)
                .with_method_main(CLEAR_METHOD, clear_method),
            RemoteHttpPlugin::default().with_port(self.port),
        ));
        drain_pending_remote_methods(app.world_mut());
    }
}

/// Adds the `drive/*` methods, and any game methods registered earlier, to the `RemoteMethods` of
/// a `RemotePlugin` the game added itself, which keeps its own HTTP settings.
///
/// Call it only after that plugin was added, so `RemoteMethods` exists.
pub(crate) fn add_driver_methods_to_game_remote(app: &mut App) {
    let send = app.register_system(send_commands_method);
    let status = app.register_system(status_method);
    let clear = app.register_system(clear_method);
    let mut methods = app.world_mut().resource_mut::<RemoteMethods>();
    methods.insert(SEND_METHOD.to_owned(), RemoteMethodSystemId::Instant(send));
    methods.insert(
        STATUS_METHOD.to_owned(),
        RemoteMethodSystemId::Instant(status),
    );
    methods.insert(
        CLEAR_METHOD.to_owned(),
        RemoteMethodSystemId::Instant(clear),
    );
    drain_pending_remote_methods(app.world_mut());
}

fn invalid_parameters_error(message: String) -> BrpError {
    BrpError {
        code: error_codes::INVALID_PARAMS,
        message,
        data: None,
    }
}

/// The `source` of every command that arrives through `drive/send`.
pub(crate) const SEND_SOURCE: &str = "drive/send";

// One `drive/send` item: a JSON command object, or a string holding one `.drive` text line.
fn parse_send_item(item: Value) -> Result<SourcedCommand, String> {
    let (text, parsed) = match item {
        // A client may send file lines with their line endings still attached.
        Value::String(line) => {
            let line = line.trim_end_matches(['\r', '\n']);
            let parsed = match parse_marked_text_line(line) {
                Ok(Some(parsed)) => parsed,
                Ok(None) => return Err("the text line holds no command".to_owned()),
                Err(problem) => return Err(problem.to_string()),
            };
            (strip_text_comment(line).trim().to_owned(), parsed)
        }
        other => {
            let text = other.to_string();
            let parsed = parse_marked_command_value(other).map_err(|problem| problem.to_string())?;
            (text, parsed)
        }
    };
    Ok(SourcedCommand {
        source: SEND_SOURCE.to_owned(),
        line: None,
        text,
        always: parsed.always,
        command: parsed.command,
    })
}

/// Parses `drive/send` params: one command, or an array of them. All or nothing.
///
/// A command is a JSON command object or a string holding one `.drive` text line, such as
/// `"key_tap Space"`. The two kinds can mix in one array.
///
/// # Errors
///
/// Returns a [`BrpError`] with the invalid-params code naming the failing array index. A command
/// marked `always` is an error here, because this function returns bare commands that have
/// nowhere to keep the mark; `drive/send` itself accepts it.
pub fn parse_send_parameters(parameters: Option<Value>) -> Result<Vec<DriverCommand>, BrpError> {
    let commands = parse_send_commands(parameters)?;
    if let Some(index) = commands.iter().position(|sourced| sourced.always) {
        return Err(invalid_parameters_error(format!(
            "command {index}: `always` is only kept by drive/send, not by this parser"
        )));
    }
    Ok(commands
        .into_iter()
        .map(|sourced| sourced.command)
        .collect())
}

/// Parses `drive/send` params like [`parse_send_parameters`], keeping each command's source, text,
/// and `always` mark so the queue can report failures against it.
pub(crate) fn parse_send_commands(parameters: Option<Value>) -> Result<Vec<SourcedCommand>, BrpError> {
    match parameters {
        None | Some(Value::Null) => Err(invalid_parameters_error(
            "drive/send needs params: a command, or an array of commands, each a command object \
             or a text line"
                .to_owned(),
        )),
        Some(Value::Array(items)) => items
            .into_iter()
            .enumerate()
            .map(|(index, item)| {
                parse_send_item(item).map_err(|problem| {
                    invalid_parameters_error(format!("command {index}: {problem}"))
                })
            })
            .collect(),
        Some(single @ (Value::Object(_) | Value::String(_))) => parse_send_item(single)
            .map(|command| vec![command])
            .map_err(|problem| invalid_parameters_error(format!("command: {problem}"))),
        Some(other) => Err(invalid_parameters_error(format!(
            "drive/send params must be a command object, a text line, or an array of them, got \
             {other}"
        ))),
    }
}

fn status_json(status: &DriverStatus) -> BrpResult {
    serde_json::to_value(status).map_err(BrpError::internal)
}

fn send_commands_method(
    In(parameters): In<Option<Value>>,
    mut queue: ResMut<DriverQueue>,
    mut blocking: ResMut<RealInputBlocking>,
) -> BrpResult {
    let commands = parse_send_commands(parameters)?;
    let ids = queue.enqueue_sourced_commands(commands);
    if !ids.is_empty() {
        blocking.block_for_first_command();
    }
    Ok(json!({ "queued": ids.len(), "queue_length": queue.step_count(), "ids": ids }))
}

fn status_method(
    In(_parameters): In<Option<Value>>,
    mut status: ResMut<DriverStatus>,
    queue: Res<DriverQueue>,
    blocking: Res<RealInputBlocking>,
) -> BrpResult {
    status.synchronize_with_queue(&queue);
    status.real_input_blocked = blocking.is_blocked();
    status_json(&status)
}

fn clear_method(
    In(_parameters): In<Option<Value>>,
    mut status: ResMut<DriverStatus>,
    mut queue: ResMut<DriverQueue>,
    blocking: Res<RealInputBlocking>,
) -> BrpResult {
    queue.clear_and_release_all();
    status.abandon_current_command();
    status.synchronize_with_queue(&queue);
    status.real_input_blocked = blocking.is_blocked();
    status_json(&status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::parse_command_value;

    #[test]
    fn accepts_one_object_or_an_array() {
        let one =
            parse_send_parameters(Some(json!({"command": "quit"}))).expect("object should parse");
        assert_eq!(one, vec![DriverCommand::Quit {}]);
        let many = parse_send_parameters(Some(
            json!([{"command": "quit"}, {"command": "release_all"}]),
        ))
        .expect("array should parse");
        assert_eq!(many.len(), 2);
    }

    #[test]
    fn rejects_everything_when_one_command_is_bad() {
        let error = parse_send_parameters(Some(json!([{"command": "quit"}, {"command": "nope"}])))
            .expect_err("bad command should fail");
        assert_eq!(error.code, error_codes::INVALID_PARAMS);
        assert!(error.message.contains("command 1"), "{}", error.message);
    }

    fn echo_parameters(In(parameters): In<Option<Value>>) -> BrpResult {
        Ok(parameters.unwrap_or(Value::Null))
    }

    fn send(world: &mut World, parameters: Value) -> Value {
        world
            .run_system_cached_with::<In<Option<Value>>, BrpResult, _, _>(
                send_commands_method,
                Some(parameters),
            )
            .expect("the send method should run")
            .expect("the commands should parse")
    }

    #[test]
    fn the_send_reply_lists_the_ids_of_the_new_commands() {
        let mut world = World::new();
        world.init_resource::<DriverQueue>();
        world.init_resource::<RealInputBlocking>();
        let first = send(&mut world, json!([{"command": "quit"}, "release_all"]));
        assert_eq!(first["queued"], 2);
        assert_eq!(first["ids"], json!([1, 2]));
        let second = send(&mut world, json!({"command": "quit"}));
        assert_eq!(second["ids"], json!([3]));
        assert_eq!(second["queued"], 1);
    }

    #[test]
    fn send_items_keep_their_text_and_the_always_mark() {
        let commands = parse_send_commands(Some(json!([
            "always quit # done",
            {"command": "quit", "always": true},
            {"command": "quit"}
        ])))
        .expect("items should parse");
        assert_eq!(
            commands
                .iter()
                .map(|sourced| sourced.always)
                .collect::<Vec<_>>(),
            vec![true, true, false]
        );
        assert_eq!(commands[0].text, "always quit");
        assert_eq!(commands[2].text, r#"{"command":"quit"}"#);
        assert!(commands.iter().all(|sourced| sourced.line.is_none()));
        assert!(
            commands
                .iter()
                .all(|sourced| sourced.source == SEND_SOURCE)
        );
        assert!(parse_send_commands(Some(json!(["always"]))).is_err());
        assert!(parse_send_commands(Some(json!(["always always quit"]))).is_err());
    }

    #[test]
    fn game_methods_registered_before_the_remote_plugin_are_added_when_it_builds() {
        let mut app = App::new();
        register_remote_method(&mut app, "game/echo".to_owned(), echo_parameters);
        app.add_plugins(RemotePlugin::default());
        drain_pending_remote_methods(app.world_mut());
        let methods = app.world().resource::<RemoteMethods>();
        assert!(methods.get("game/echo").is_some());
        assert!(app.world().get_resource::<PendingRemoteMethods>().is_none());
    }

    #[test]
    fn game_methods_registered_after_the_remote_plugin_are_added_at_once() {
        let mut app = App::new();
        app.add_plugins(RemotePlugin::default());
        register_remote_method(&mut app, "game/echo".to_owned(), echo_parameters);
        let methods = app.world().resource::<RemoteMethods>();
        assert!(methods.get("game/echo").is_some());
        assert!(app.world().get_resource::<PendingRemoteMethods>().is_none());
    }

    #[test]
    fn startup_serves_pending_methods_for_a_remote_plugin_added_afterward() {
        let mut app = App::new();
        register_remote_method(&mut app, "game/echo".to_owned(), echo_parameters);
        app.add_plugins(RemotePlugin::default());
        app.world_mut().run_schedule(Startup);
        let methods = app.world().resource::<RemoteMethods>();
        assert!(methods.get("game/echo").is_some());
        assert!(app.world().get_resource::<PendingRemoteMethods>().is_none());
    }

    #[test]
    fn startup_without_a_remote_plugin_keeps_the_pending_methods() {
        let mut app = App::new();
        register_remote_method(&mut app, "game/echo".to_owned(), echo_parameters);
        app.world_mut().run_schedule(Startup);
        assert!(app.world().get_resource::<PendingRemoteMethods>().is_some());
    }

    fn instant_id(methods: &RemoteMethods, name: &str) -> Option<RemoteMethodSystem> {
        match methods.get(name) {
            Some(RemoteMethodSystemId::Instant(id)) => Some(*id),
            _ => None,
        }
    }

    #[test]
    fn game_methods_cannot_take_driver_names() {
        let mut app = App::new();
        app.add_plugins(
            RemotePlugin::default().with_method_main(SEND_METHOD, send_commands_method),
        );
        let driver_id = instant_id(app.world().resource::<RemoteMethods>(), SEND_METHOD);
        assert!(driver_id.is_some());
        register_remote_method(&mut app, SEND_METHOD.to_owned(), echo_parameters);
        register_remote_method(&mut app, "drive/other".to_owned(), echo_parameters);
        let methods = app.world().resource::<RemoteMethods>();
        assert_eq!(instant_id(methods, SEND_METHOD), driver_id);
        assert!(methods.get("drive/other").is_none());
    }

    fn send_through_a_world(world: &mut World, parameters: Value) {
        world
            .run_system_cached_with(send_commands_method, Some(parameters))
            .expect("system should run")
            .expect("commands should be accepted");
    }

    #[test]
    fn the_first_live_command_turns_real_input_blocking_on() {
        let mut world = World::new();
        world.init_resource::<DriverQueue>();
        world.init_resource::<RealInputBlocking>();
        assert!(!world.resource::<RealInputBlocking>().is_blocked());

        send_through_a_world(&mut world, json!({"command": "release_all"}));
        assert!(world.resource::<RealInputBlocking>().is_blocked());

        world.resource_mut::<RealInputBlocking>().set_blocked(false);
        send_through_a_world(&mut world, json!([{"command": "release_all"}]));
        assert!(!world.resource::<RealInputBlocking>().is_blocked());
    }

    #[test]
    fn an_empty_batch_does_not_turn_blocking_on() {
        let mut world = World::new();
        world.init_resource::<DriverQueue>();
        world.init_resource::<RealInputBlocking>();
        send_through_a_world(&mut world, json!([]));
        assert!(!world.resource::<RealInputBlocking>().is_blocked());
    }

    #[test]
    fn a_remote_command_for_a_driver_method_rejects_the_whole_batch() {
        let error = parse_send_parameters(Some(json!([
            {"command": "quit"},
            {"command": "remote", "method": "drive/clear"}
        ])))
        .expect_err("a reserved method should fail");
        assert_eq!(error.code, error_codes::INVALID_PARAMS);
        assert!(error.message.contains("command 1"), "{}", error.message);
        assert!(error.message.contains("reserved"), "{}", error.message);
    }

    #[test]
    fn rejects_missing_and_scalar_parameters() {
        assert!(parse_send_parameters(None).is_err());
        assert!(parse_send_parameters(Some(json!(5))).is_err());
    }

    #[test]
    fn accepts_a_text_line_alone_or_mixed_with_objects() {
        let one = parse_send_parameters(Some(json!("key_tap Space hold_frames=2")))
            .expect("text line should parse");
        assert_eq!(
            one,
            vec![
                parse_command_value(
                    json!({"command": "key_tap", "key": "Space", "hold_frames": 2})
                )
                .expect("json should parse")
            ]
        );
        let mixed = parse_send_parameters(Some(json!([
            "wait_seconds 250ms  # settle",
            {"command": "quit"},
            "expect hp >= 3"
        ])))
        .expect("mixed array should parse");
        assert_eq!(mixed.len(), 3);
        assert_eq!(mixed[0], DriverCommand::WaitSeconds { seconds: 0.25 });
        assert_eq!(mixed[1], DriverCommand::Quit {});
    }

    #[test]
    fn a_bad_text_line_names_its_index_and_column() {
        let error = parse_send_parameters(Some(json!([{"command": "quit"}, "key_tapp Space"])))
            .expect_err("bad text line should fail");
        assert_eq!(error.code, error_codes::INVALID_PARAMS);
        assert!(
            error
                .message
                .starts_with("command 1: column 1: unknown command"),
            "{}",
            error.message
        );
        let single =
            parse_send_parameters(Some(json!("quit now"))).expect_err("extra value should fail");
        assert!(
            single.message.starts_with("command: column"),
            "{}",
            single.message
        );
    }

    #[test]
    fn trailing_line_endings_on_a_text_item_are_ignored() {
        let commands = parse_send_parameters(Some(json!(["quit\n", "release_all\r\n"])))
            .expect("lines with endings should parse");
        assert_eq!(
            commands,
            vec![DriverCommand::Quit {}, DriverCommand::ReleaseAll {}]
        );
    }

    #[test]
    fn a_blank_or_comment_text_line_is_not_a_command() {
        for line in ["", "   ", "# note"] {
            let error = parse_send_parameters(Some(json!([line]))).expect_err("no command");
            assert!(
                error.message.contains("holds no command"),
                "{}",
                error.message
            );
        }
    }
}
