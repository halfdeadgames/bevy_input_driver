//! BRP methods: `drive/send`, `drive/status`, `drive/clear`, `drive/wait`, and `drive/list`.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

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
    checks::DriverChecks,
    commands::{DriverCommand, parse_marked_command_value},
    discovery::{Described, DescribedMarker, list_method},
    plugin::{DriverIdle, DriverWithoutRemote},
    real_input::RealInputBlocking,
    status::DriverStatus,
    steps::{CommandOrigin, DriverQueue, SourcedCommand},
    text_script::{closest, did_you_mean, parse_marked_text_line, strip_text_comment},
};

/// BRP method that queues one command or an array of commands.
pub const SEND_METHOD: &str = "drive/send";
/// BRP method that returns the driver status. It takes no params: leave them out, or send `null`
/// or `{}`; anything else is an invalid-params error.
pub const STATUS_METHOD: &str = "drive/status";
/// BRP method that empties the queue and releases everything held. Like [`STATUS_METHOD`], it
/// takes no params.
pub const CLEAR_METHOD: &str = "drive/clear";
/// BRP method that replies once the commands with the given ids have finished, or once the driver
/// is idle when no ids are given. It sends one reply, unless the method name is called with
/// `+watch`.
pub const WAIT_METHOD: &str = "drive/wait";

/// BRP method that lists the checks, targets, states, and named entities the game offers.
pub const LIST_METHOD: &str = "drive/list";

/// One-shot system id of a game-provided BRP method.
pub type RemoteMethodSystem = SystemId<In<Option<Value>>, BrpResult>;

/// Game methods registered before `RemotePlugin` built `RemoteMethods`.
#[derive(Resource, Debug, Default)]
pub struct PendingRemoteMethods {
    methods: Vec<(String, RemoteMethodSystem)>,
}

/// The game methods `drive/list` shows, with their descriptions. Refused names are not in it.
#[derive(Resource, Debug, Default)]
pub(crate) struct DriverRemoteMethods {
    /// Name and description; a repeated name replaces the earlier row, as it does in
    /// `RemoteMethods`.
    methods: Vec<(String, Option<String>)>,
}

impl DriverRemoteMethods {
    fn record(&mut self, name: &str, description: Option<String>) {
        match self.methods.iter_mut().find(|(known, _)| known == name) {
            Some(row) => row.1 = description,
            None => self.methods.push((name.to_owned(), description)),
        }
    }

    /// The rows sorted by name.
    pub(crate) fn listed(&self) -> Vec<(&str, Option<&str>)> {
        let mut rows: Vec<(&str, Option<&str>)> = self
            .methods
            .iter()
            .map(|(name, description)| (name.as_str(), description.as_deref()))
            .collect();
        rows.sort_unstable_by_key(|(name, _)| *name);
        rows
    }
}

/// Marker for remote methods written as plain systems.
#[doc(hidden)]
pub struct RemoteFromSystem;

/// A system [`DriverAppExt::add_remote_method`] accepts as a BRP method handler.
///
/// Either a plain function or closure that takes `In<Option<Value>>` first, may take any ordinary
/// system parameters after it, and returns `BrpResult`; or such a system with a description, made
/// with [`DriverDescribe::described`]:
///
/// ```ignore
/// app.add_remote_method("game/score", score.described("Returns the current score"));
/// app.add_remote_method("game/reset", reset);
/// ```
///
/// The description appears in the `methods` section of `drive/list`. The `Marker` type parameter
/// only tells the shapes apart; callers never name it.
///
/// [`DriverAppExt::add_remote_method`]: crate::DriverAppExt::add_remote_method
/// [`DriverDescribe::described`]: crate::DriverDescribe::described
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be registered as a BRP method handler",
    label = "not a system the driver can serve as a method",
    note = "use a system `fn(In<Option<Value>>, ..params) -> BrpResult`",
    note = "add a description with `.described(\"...\")`"
)]
pub trait IntoDriverRemoteMethod<Marker>: Sized + 'static {
    /// Registers the handler as a one-shot system in `world`.
    fn register_method_system(self, world: &mut World) -> RemoteMethodSystem;

    /// The text `drive/list` shows for this method; set with [`DriverDescribe::described`].
    ///
    /// [`DriverDescribe::described`]: crate::DriverDescribe::described
    fn description(&self) -> Option<String> {
        None
    }
}

// The output type is pinned to `BrpResult` so that inference does not see several ways to turn
// the function into a system.
impl<S, SystemMarker> IntoDriverRemoteMethod<(RemoteFromSystem, SystemMarker)> for S
where
    S: IntoSystem<In<Option<Value>>, BrpResult, SystemMarker> + 'static,
    SystemMarker: 'static,
{
    fn register_method_system(self, world: &mut World) -> RemoteMethodSystem {
        world.register_system(self)
    }
}

impl<S, Marker> IntoDriverRemoteMethod<(DescribedMarker, Marker)> for Described<S>
where
    S: IntoDriverRemoteMethod<Marker>,
{
    fn register_method_system(self, world: &mut World) -> RemoteMethodSystem {
        self.into_inner().register_method_system(world)
    }

    fn description(&self) -> Option<String> {
        Some(self.description_text().to_owned())
    }
}

/// Registers the handler as the BRP method `name`, now if `RemoteMethods` exists, else when
/// [`DriverRemotePlugin`] builds or, at the latest, in `Startup`.
///
/// Names starting with `drive/` belong to the driver: they are refused with an error log and
/// nothing is registered.
pub fn register_remote_method<Marker>(
    app: &mut App,
    name: String,
    handler: impl IntoDriverRemoteMethod<Marker>,
) {
    if name.starts_with(RESERVED_PREFIX) {
        error!(
            "input driver: refused game remote method \"{name}\": names starting with \
             \"{RESERVED_PREFIX}\" are reserved for the driver"
        );
        return;
    }
    app.world_mut()
        .get_resource_or_insert_with(DriverRemoteMethods::default)
        .record(&name, handler.description());
    let system = handler.register_method_system(app.world_mut());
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
    // An idle driver, or a run with `--drive-port off`, serves nothing by design, so unserved
    // methods are not a problem to report.
    if world.contains_resource::<DriverIdle>() || world.contains_resource::<DriverWithoutRemote>() {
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
                .with_method_main(CLEAR_METHOD, clear_method)
                .with_watching_method_main(WAIT_METHOD, wait_method)
                .with_method_main(LIST_METHOD, list_method),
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
    let wait = app.register_system(wait_method);
    let list = app.register_system(list_method);
    let mut methods = app.world_mut().resource_mut::<RemoteMethods>();
    for (name, system) in [
        (SEND_METHOD, RemoteMethodSystemId::Instant(send)),
        (STATUS_METHOD, RemoteMethodSystemId::Instant(status)),
        (CLEAR_METHOD, RemoteMethodSystemId::Instant(clear)),
        (WAIT_METHOD, RemoteMethodSystemId::Watching(wait)),
        (LIST_METHOD, RemoteMethodSystemId::Instant(list)),
    ] {
        if methods.insert(name.to_owned(), system).is_some() {
            warn!(
                "input driver: the game's remote method \"{name}\" was replaced by the driver's \
                 method of the same name; names starting with \"{RESERVED_PREFIX}\" are reserved \
                 for the driver"
            );
        }
    }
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
            let parsed =
                parse_marked_command_value(other).map_err(|problem| problem.to_string())?;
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
pub(crate) fn parse_send_commands(
    parameters: Option<Value>,
) -> Result<Vec<SourcedCommand>, BrpError> {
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

/// Rejects the batch when a command names a check nothing is registered under, the same rule a
/// launch script follows at load. Target and entity names are not checked here: they can appear
/// by the time the command runs. A game with no check registered counts as an empty list.
fn reject_unknown_checks(
    commands: &[SourcedCommand],
    checks: Option<&DriverChecks>,
) -> Result<(), BrpError> {
    let registered = checks.map(DriverChecks::names).unwrap_or_default();
    for (index, sourced) in commands.iter().enumerate() {
        let unknown = sourced
            .command
            .referenced_names()
            .checks
            .into_iter()
            .find(|name| !registered.contains(name));
        if let Some(name) = unknown {
            let suggestion = closest(&name, registered.iter().map(String::as_str));
            return Err(invalid_parameters_error(format!(
                "command {index}: no check named \"{name}\"{} (python tools/drive.py list checks \
                 lists them)",
                did_you_mean(suggestion)
            )));
        }
    }
    Ok(())
}

fn send_commands_method(
    In(parameters): In<Option<Value>>,
    mut queue: ResMut<DriverQueue>,
    mut blocking: ResMut<RealInputBlocking>,
    checks: Option<Res<DriverChecks>>,
) -> BrpResult {
    let commands = parse_send_commands(parameters)?;
    reject_unknown_checks(&commands, checks.as_deref())?;
    let ids = queue.enqueue_sourced_commands(commands);
    if !ids.is_empty() {
        blocking.block_for_first_command();
    }
    Ok(json!({ "queued": ids.len(), "queue_length": queue.step_count(), "ids": ids }))
}

/// Accepts no params, `null`, or an empty object, for methods that take none.
fn require_no_parameters(method: &str, parameters: Option<&Value>) -> Result<(), BrpError> {
    match parameters {
        None | Some(Value::Null) => Ok(()),
        Some(Value::Object(object)) if object.is_empty() => Ok(()),
        Some(other) => Err(invalid_parameters_error(format!(
            "{method} takes no params (leave them out, or send null or {{}}), got {other}"
        ))),
    }
}

fn status_method(
    In(parameters): In<Option<Value>>,
    mut status: ResMut<DriverStatus>,
    queue: Res<DriverQueue>,
    blocking: Res<RealInputBlocking>,
) -> BrpResult {
    require_no_parameters(STATUS_METHOD, parameters.as_ref())?;
    status.synchronize_with_queue(&queue);
    status.real_input_blocked = blocking.is_blocked();
    status_json(&status)
}

fn clear_method(
    In(parameters): In<Option<Value>>,
    mut status: ResMut<DriverStatus>,
    mut queue: ResMut<DriverQueue>,
    blocking: Res<RealInputBlocking>,
) -> BrpResult {
    require_no_parameters(CLEAR_METHOD, parameters.as_ref())?;
    clear_queue(&mut status, &mut queue);
    status.synchronize_with_queue(&queue);
    status.real_input_blocked = blocking.is_blocked();
    status_json(&status)
}

// Drops everything queued and records the dropped commands as skipped. A launch script's run must
// still end, so the queue keeps a `quit`, and dropping a command that came from a script line is
// a failure. The running command counts as dropped when it came from a script line and has not
// failed already, because the clear cuts off the rest of it.
pub(crate) fn clear_queue(status: &mut DriverStatus, queue: &mut DriverQueue) {
    let running = status.active_origin().cloned();
    // A running `quit` is never a dropped command: the clear keeps it, so a passing run passes.
    let running_failed = status.active_command_failed() || queue.running_command_only_quits();
    let dropped = queue.queued_command_origins();
    queue.clear_keeping_script_quit(running.as_ref());
    let dropped_script_commands: Vec<&CommandOrigin> = running
        .iter()
        .filter(|origin| origin.line.is_some() && !running_failed)
        .chain(
            dropped
                .iter()
                .map(|origin| &**origin)
                .filter(|origin| origin.line.is_some()),
        )
        .collect();
    let failure = dropped_script_commands
        .first()
        .map(|first| (dropped_script_commands.len(), first.source.clone()));
    status.note_cleared_commands(&dropped);
    if let Some((count, source)) = failure {
        status.note_script_clear_failure(count, &source);
    }
}

const DEFAULT_WAIT_TIMEOUT_SECONDS: f64 = 30.0;
const NEVER_SENT_REASON: &str = "no command with this id was sent yet";
const EVICTED_REASON: &str = "its result is no longer kept (drive/status keeps the latest 200)";
// A request is polled once per frame. An entry nobody polled for this many frames belonged to a
// request that ended, such as a client that hung up.
const WAIT_STALE_FRAMES: u64 = 1;

/// What a `drive/wait` request asked for.
#[derive(Debug, Clone, PartialEq)]
struct WaitRequest {
    /// Sorted and without duplicates; empty means wait for the driver to be idle.
    ids: Vec<u64>,
    timeout: Duration,
}

fn wait_parameters_error(message: String) -> BrpError {
    invalid_parameters_error(format!("drive/wait: {message}"))
}

fn parse_wait_ids(value: &Value) -> Result<Vec<u64>, BrpError> {
    let Value::Array(items) = value else {
        return Err(wait_parameters_error(format!(
            "ids must be an array of positive whole numbers, such as [3, 4], got {value}"
        )));
    };
    let mut ids = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        match item.as_u64().filter(|id| *id > 0) {
            Some(id) => ids.push(id),
            None => {
                return Err(wait_parameters_error(format!(
                    "ids[{index}] must be a positive whole number (command ids count from 1), \
                     got {item}"
                )));
            }
        }
    }
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

fn parse_wait_timeout(value: &Value) -> Result<Duration, BrpError> {
    let seconds = value
        .as_f64()
        .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
        .ok_or_else(|| {
            wait_parameters_error(format!(
                "timeout_seconds must be a positive number of seconds, got {value}"
            ))
        })?;
    Duration::try_from_secs_f64(seconds).map_err(|_| {
        wait_parameters_error(format!(
            "timeout_seconds is too large to wait for, got {value}"
        ))
    })
}

fn parse_wait_parameters(parameters: Option<&Value>) -> Result<WaitRequest, BrpError> {
    let mut request = WaitRequest {
        ids: Vec::new(),
        timeout: Duration::from_secs_f64(DEFAULT_WAIT_TIMEOUT_SECONDS),
    };
    let object = match parameters {
        None | Some(Value::Null) => return Ok(request),
        Some(Value::Object(object)) => object,
        Some(other) => {
            return Err(wait_parameters_error(format!(
                "params must be an object such as {{\"ids\": [3, 4], \"timeout_seconds\": 10}}, \
                 got {other}"
            )));
        }
    };
    for (key, value) in object {
        match key.as_str() {
            "ids" => request.ids = parse_wait_ids(value)?,
            "timeout_seconds" => request.timeout = parse_wait_timeout(value)?,
            unknown => {
                return Err(wait_parameters_error(format!(
                    "unknown key \"{unknown}\"; the keys are \"ids\" and \"timeout_seconds\""
                )));
            }
        }
    }
    Ok(request)
}

/// Answers a `drive/wait` request from the current driver state, or none when it should keep
/// waiting. `timed_out` says the request's time ran out.
fn wait_reply(
    request: &WaitRequest,
    status: &DriverStatus,
    queue: &DriverQueue,
    timed_out: bool,
) -> BrpResult<Option<Value>> {
    if request.ids.is_empty() {
        let idle = queue.is_idle() && status.pending_screenshots.is_empty();
        if !idle && !timed_out {
            return Ok(None);
        }
        return Ok(Some(
            json!({ "done": idle, "results": [], "pending": [], "missing": [] }),
        ));
    }
    let queued: Vec<u64> = queue
        .queued_command_origins()
        .iter()
        .map(|origin| origin.id)
        .collect();
    let running = status.active_origin().map(|origin| origin.id);
    let last_command_id = queue.last_command_id();
    let mut results = Vec::new();
    let mut pending = Vec::new();
    let mut missing = Vec::new();
    for &id in &request.ids {
        // A failed command under `on_failure continue` has its result while it still runs.
        if running == Some(id) {
            pending.push(id);
        } else if let Some(result) = status.results.iter().find(|result| result.id == id) {
            results.push(serde_json::to_value(result).map_err(BrpError::internal)?);
        } else if queued.contains(&id) {
            pending.push(id);
        } else {
            let reason = if id > last_command_id {
                NEVER_SENT_REASON
            } else {
                EVICTED_REASON
            };
            missing.push(json!({ "id": id, "reason": reason }));
        }
    }
    let done = pending.is_empty();
    if !done && !timed_out {
        return Ok(None);
    }
    Ok(Some(
        json!({ "done": done, "results": results, "pending": pending, "missing": missing }),
    ))
}

// bevy_remote registers one system for a watching method and runs it for every open request, so
// a `Local` is shared by all requests and the system sees only the request's params. Each
// request is therefore told apart by its params, and two clients that send identical params
// at the same time share one start time.
#[derive(Debug, Default)]
struct WaitTracker {
    entries: HashMap<String, WaitEntry>,
}

#[derive(Debug)]
struct WaitEntry {
    started: Instant,
    last_frame: u64,
    finished: bool,
}

impl WaitTracker {
    /// When the request with this key was first seen. A request is polled every frame, so an
    /// entry nobody polled lately is forgotten, and a finished entry restarts its start time: a
    /// later request with the same params starts a new wait.
    fn started_at(&mut self, key: &str, frame: u64, now: Instant) -> Instant {
        self.entries
            .retain(|_, entry| frame <= entry.last_frame + WAIT_STALE_FRAMES);
        let entry = self.entries.entry(key.to_owned()).or_insert(WaitEntry {
            started: now,
            last_frame: frame,
            finished: false,
        });
        if entry.finished {
            // The request that owned this entry already got its reply, so this is a new one.
            entry.started = now;
            entry.finished = false;
        }
        entry.last_frame = frame;
        entry.started
    }

    fn finish(&mut self, key: &str) {
        if let Some(entry) = self.entries.get_mut(key) {
            entry.finished = true;
        }
    }
}

fn wait_method(
    In(parameters): In<Option<Value>>,
    status: Res<DriverStatus>,
    queue: Res<DriverQueue>,
    mut tracker: Local<WaitTracker>,
) -> BrpResult<Option<Value>> {
    let request = parse_wait_parameters(parameters.as_ref())?;
    let key = parameters.map_or_else(String::new, |value| value.to_string());
    let now = Instant::now();
    let started = tracker.started_at(&key, status.frame_count, now);
    let timed_out = started
        .checked_add(request.timeout)
        .is_some_and(|deadline| now >= deadline);
    let reply = wait_reply(&request, &status, &queue, timed_out)?;
    if reply.is_some() {
        tracker.finish(&key);
    }
    Ok(reply)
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
        assert!(commands.iter().all(|sourced| sourced.source == SEND_SOURCE));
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

    #[test]
    fn status_and_clear_accept_no_params_null_or_an_empty_object() {
        for parameters in [None, Some(Value::Null), Some(json!({}))] {
            assert!(require_no_parameters(STATUS_METHOD, parameters.as_ref()).is_ok());
            assert!(require_no_parameters(CLEAR_METHOD, parameters.as_ref()).is_ok());
        }
    }

    #[test]
    fn status_and_clear_reject_any_other_params() {
        for parameters in [json!({"typo": 1}), json!(5), json!("x"), json!([])] {
            let error = require_no_parameters(STATUS_METHOD, Some(&parameters))
                .expect_err("params should be refused");
            assert_eq!(error.code, error_codes::INVALID_PARAMS);
            assert!(
                error.message.contains("takes no params"),
                "{}",
                error.message
            );
            assert!(require_no_parameters(CLEAR_METHOD, Some(&parameters)).is_err());
        }
    }

    #[test]
    fn the_status_method_rejects_params_it_does_not_take() {
        let mut world = World::new();
        world.init_resource::<DriverQueue>();
        world.init_resource::<DriverStatus>();
        world.init_resource::<RealInputBlocking>();
        let result = world
            .run_system_cached_with::<In<Option<Value>>, BrpResult, _, _>(
                status_method,
                Some(json!({"typo": 1})),
            )
            .expect("the status method should run");
        assert!(result.is_err());
    }

    #[test]
    fn a_game_method_with_a_driver_name_is_replaced_by_the_driver_method() {
        let mut app = App::new();
        app.add_plugins(RemotePlugin::default().with_method_main(STATUS_METHOD, echo_parameters));
        let game_id = instant_id(app.world().resource::<RemoteMethods>(), STATUS_METHOD);
        add_driver_methods_to_game_remote(&mut app);
        let driver_id = instant_id(app.world().resource::<RemoteMethods>(), STATUS_METHOD);
        assert!(driver_id.is_some());
        assert_ne!(driver_id, game_id);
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

    fn score() -> u32 {
        5
    }

    fn world_with_score_check() -> World {
        let mut world = World::new();
        world.init_resource::<DriverQueue>();
        world.init_resource::<RealInputBlocking>();
        crate::checks::register_driver_check_in_world(&mut world, "score".to_owned(), score);
        world
    }

    fn send_rejected(world: &mut World, parameters: Value) -> BrpError {
        world
            .run_system_cached_with::<In<Option<Value>>, BrpResult, _, _>(
                send_commands_method,
                Some(parameters),
            )
            .expect("the send method should run")
            .expect_err("the batch should be rejected")
    }

    #[test]
    fn an_unknown_check_rejects_the_whole_batch_and_suggests_the_close_name() {
        let mut world = world_with_score_check();
        let error = send_rejected(
            &mut world,
            json!([
                {"command": "quit"},
                {"command": "expect", "check": "scor", "equals": 5}
            ]),
        );
        assert_eq!(error.code, error_codes::INVALID_PARAMS);
        assert_eq!(
            error.message,
            "command 1: no check named \"scor\"; did you mean \"score\"? (python tools/drive.py \
             list checks lists them)"
        );
        assert_eq!(world.resource::<DriverQueue>().step_count(), 0);
    }

    #[test]
    fn a_read_of_an_unknown_check_is_rejected_without_a_suggestion_when_nothing_is_close() {
        let mut world = world_with_score_check();
        let error = send_rejected(&mut world, json!({"command": "read", "check": "zzzzzzzz"}));
        assert_eq!(
            error.message,
            "command 0: no check named \"zzzzzzzz\" (python tools/drive.py list checks lists \
             them)"
        );
    }

    #[test]
    fn a_registered_check_is_accepted() {
        let mut world = world_with_score_check();
        let reply = send(
            &mut world,
            json!({"command": "expect", "check": "score", "equals": 5}),
        );
        assert_eq!(reply["queued"], 1);
    }

    #[test]
    fn a_game_without_checks_rejects_any_check_name() {
        let mut world = World::new();
        world.init_resource::<DriverQueue>();
        world.init_resource::<RealInputBlocking>();
        let error = send_rejected(&mut world, json!({"command": "read", "check": "score"}));
        assert!(
            error
                .message
                .starts_with("command 0: no check named \"score\""),
            "{}",
            error.message
        );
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

    fn queue_with_commands(count: usize) -> DriverQueue {
        let mut queue = DriverQueue::default();
        let items: Vec<Value> = (0..count).map(|_| json!("release_all")).collect();
        let commands = parse_send_commands(Some(Value::Array(items))).expect("commands parse");
        queue.enqueue_sourced_commands(commands);
        queue
    }

    fn finished(id: u64) -> crate::status::CommandResult {
        crate::status::CommandResult {
            id,
            source: SEND_SOURCE.to_owned(),
            line: None,
            text: "release_all".to_owned(),
            outcome: crate::status::CommandOutcome::Ok,
            message: None,
            value: None,
        }
    }

    fn wait_request(parameters: Value) -> WaitRequest {
        parse_wait_parameters(Some(&parameters)).expect("wait params should parse")
    }

    #[test]
    fn a_wait_is_done_at_once_when_every_result_exists() {
        let mut queue = queue_with_commands(2);
        queue.clear_and_release_all();
        let status = DriverStatus {
            results: vec![finished(1), finished(2)],
            ..DriverStatus::default()
        };
        let reply = wait_reply(
            &wait_request(json!({"ids": [2, 1]})),
            &status,
            &queue,
            false,
        )
        .expect("reply")
        .expect("done");
        assert_eq!(reply["done"], true);
        assert_eq!(reply["results"][0]["id"], 1);
        assert_eq!(reply["results"][1]["id"], 2);
        assert_eq!(reply["pending"], json!([]));
        assert_eq!(reply["missing"], json!([]));
    }

    #[test]
    fn a_wait_keeps_waiting_while_a_command_is_queued() {
        let queue = queue_with_commands(2);
        let status = DriverStatus {
            results: vec![finished(1)],
            ..DriverStatus::default()
        };
        let request = wait_request(json!({"ids": [1, 2]}));
        assert_eq!(
            wait_reply(&request, &status, &queue, false).expect("ok"),
            None
        );
    }

    #[test]
    fn a_failed_command_that_still_runs_is_pending_despite_its_result() {
        let mut queue = queue_with_commands(1);
        let origin = queue.queued_command_origins().remove(0);
        queue.clear_and_release_all();
        let mut status = DriverStatus::default();
        status.begin_command(origin);
        status.note_target_failure("click: no target named \"Start\"".to_owned());
        assert_eq!(status.results.len(), 1);
        let request = wait_request(json!({"ids": [1]}));
        assert_eq!(
            wait_reply(&request, &status, &queue, false).expect("ok"),
            None
        );
        let reply = wait_reply(&request, &status, &queue, true)
            .expect("ok")
            .expect("a reply");
        assert_eq!(reply["pending"], json!([1]));
        assert_eq!(reply["results"], json!([]));
    }

    #[test]
    fn a_timed_out_wait_replies_not_done_with_the_pending_ids() {
        let queue = queue_with_commands(2);
        let status = DriverStatus {
            results: vec![finished(1)],
            ..DriverStatus::default()
        };
        let request = wait_request(json!({"ids": [1, 2]}));
        let reply = wait_reply(&request, &status, &queue, true)
            .expect("ok")
            .expect("a reply");
        assert_eq!(reply["done"], false);
        assert_eq!(reply["results"].as_array().map(Vec::len), Some(1));
        assert_eq!(reply["pending"], json!([2]));
    }

    #[test]
    fn never_sent_and_evicted_ids_are_missing_with_a_reason_and_do_not_block() {
        let mut queue = queue_with_commands(3);
        queue.clear_and_release_all();
        let status = DriverStatus::default();
        let request = wait_request(json!({"ids": [2, 9]}));
        let reply = wait_reply(&request, &status, &queue, false)
            .expect("ok")
            .expect("done");
        assert_eq!(reply["done"], true);
        assert_eq!(
            reply["missing"],
            json!([
                {"id": 2, "reason": EVICTED_REASON},
                {"id": 9, "reason": NEVER_SENT_REASON}
            ])
        );
    }

    #[test]
    fn a_wait_without_ids_waits_for_an_idle_driver() {
        let request = wait_request(json!({}));
        let status = DriverStatus::default();
        let busy = queue_with_commands(1);
        assert_eq!(
            wait_reply(&request, &status, &busy, false).expect("ok"),
            None
        );
        let timed_out = wait_reply(&request, &status, &busy, true)
            .expect("ok")
            .expect("a reply");
        assert_eq!(timed_out["done"], false);
        assert_eq!(timed_out["results"], json!([]));
        let idle = wait_reply(&request, &status, &DriverQueue::default(), false)
            .expect("ok")
            .expect("a reply");
        assert_eq!(idle["done"], true);
    }

    #[test]
    fn bad_wait_parameters_are_errors_that_name_the_problem() {
        for (parameters, expected) in [
            (json!({"idz": [1]}), "unknown key \"idz\""),
            (json!({"ids": 3}), "ids must be an array"),
            (
                json!({"ids": [1, 0]}),
                "ids[1] must be a positive whole number",
            ),
            (json!({"ids": [-2]}), "ids[0]"),
            (
                json!({"timeout_seconds": 0}),
                "timeout_seconds must be a positive",
            ),
            (
                json!({"timeout_seconds": "ten"}),
                "timeout_seconds must be a positive",
            ),
            (json!({"timeout_seconds": 1e300}), "too large"),
            (json!(5), "params must be an object"),
        ] {
            let error = parse_wait_parameters(Some(&parameters)).expect_err("should be refused");
            assert_eq!(error.code, error_codes::INVALID_PARAMS);
            assert!(error.message.contains(expected), "{}", error.message);
        }
        let defaults = parse_wait_parameters(None).expect("no params is fine");
        assert_eq!(defaults.timeout, Duration::from_secs(30));
        assert!(defaults.ids.is_empty());
    }

    #[test]
    fn the_wait_method_reports_bad_parameters_as_an_error() {
        let mut world = World::new();
        world.init_resource::<DriverQueue>();
        world.init_resource::<DriverStatus>();
        let result = world
            .run_system_cached_with::<In<Option<Value>>, BrpResult<Option<Value>>, _, _>(
                wait_method,
                Some(json!({"timeout_seconds": -1})),
            )
            .expect("the wait method should run");
        assert!(result.is_err());
    }

    #[test]
    fn a_wait_timer_starts_at_the_first_poll_and_ends_with_the_reply() {
        let mut tracker = WaitTracker::default();
        let first = Instant::now();
        let later = first + Duration::from_secs(5);
        assert_eq!(tracker.started_at("a", 10, first), first);
        assert_eq!(tracker.started_at("a", 11, later), first);
        // A second client with other params keeps its own start.
        assert_eq!(tracker.started_at("b", 11, later), later);
        tracker.finish("a");
        // A request that finds a finished entry restarts its start time, in any frame.
        assert_eq!(tracker.started_at("a", 11, later), later);
        tracker.finish("a");
        let much_later = later + Duration::from_secs(9);
        assert_eq!(tracker.started_at("a", 12, much_later), much_later);
        // An entry nobody polled for more than one frame is forgotten.
        assert_eq!(tracker.started_at("b", 20, much_later), much_later);
    }

    #[test]
    fn clearing_writes_skipped_results_for_the_dropped_commands() {
        let mut world = World::new();
        world.insert_resource(queue_with_commands(2));
        world.init_resource::<DriverStatus>();
        world.init_resource::<RealInputBlocking>();
        world
            .run_system_cached_with(clear_method, None)
            .expect("the clear method should run")
            .expect("clear should reply");
        let status = world.resource::<DriverStatus>();
        let ids: Vec<u64> = status.results.iter().map(|result| result.id).collect();
        assert_eq!(ids, vec![1, 2]);
        assert!(status.results.iter().all(|result| {
            result.outcome == crate::status::CommandOutcome::Skipped
                && result.message.as_deref() == Some("dropped by drive/clear")
        }));
        assert_eq!(status.commands_skipped, 0);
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
