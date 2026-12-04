//! The `remote` command: calling a Bevy Remote Protocol method in-process.

use std::fmt;

use bevy::{
    prelude::*,
    remote::{RemoteMethodSystemId, RemoteMethods},
};
use serde_json::Value;

use crate::{
    checks::truncate_message,
    entity_names::{EntityNameError, resolve_entity_names},
    status::DriverStatus,
};

/// Why a `remote` command did not get a value from its method.
#[derive(Debug, PartialEq, Eq)]
pub enum RemoteCallError {
    /// The app has no `RemoteMethods` resource, so remote methods are disabled.
    RemoteDisabled,
    /// No method has this name.
    UnknownMethod {
        /// The requested name.
        name: String,
        /// Every registered name, sorted.
        registered: Vec<String>,
    },
    /// The method is a watching method, which streams updates to a client.
    WatchingMethod,
    /// An `entity_named` marker in the parameters did not resolve to one entity.
    EntityName(EntityNameError),
    /// Bevy could not run the method's system.
    CannotRun(String),
    /// The method ran and returned a `BrpError`.
    Failed {
        /// The error's code.
        code: i16,
        /// The error's message.
        message: String,
        /// The error's extra detail, if the method gave any.
        data: Option<Value>,
    },
}

impl fmt::Display for RemoteCallError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RemoteDisabled => write!(
                formatter,
                "remote methods are disabled: the app has no RemotePlugin (the driver adds it when \
                 active, from --drive-script or --drive-port)"
            ),
            Self::UnknownMethod { name, registered } => write!(
                formatter,
                "no remote method named \"{name}\"; registered methods: {}",
                registered.join(", ")
            ),
            Self::WatchingMethod => write!(
                formatter,
                "watching methods stream updates and cannot run from a command"
            ),
            Self::EntityName(problem) => write!(formatter, "{problem}"),
            Self::CannotRun(problem) => write!(formatter, "cannot run method: {problem}"),
            Self::Failed {
                code,
                message,
                data,
            } => {
                write!(formatter, "failed with code {code}: {message}")?;
                match data {
                    Some(data) => write!(formatter, " (data: {data})"),
                    None => Ok(()),
                }
            }
        }
    }
}

impl std::error::Error for RemoteCallError {}

impl From<EntityNameError> for RemoteCallError {
    fn from(problem: EntityNameError) -> Self {
        Self::EntityName(problem)
    }
}

/// The `errors` line for a failed call: `remote <method>: <error>`, with control characters
/// escaped so a name or message cannot start a fake log line, and cut to the failure message
/// length.
#[must_use]
pub fn failure_message(method: &str, error: &RemoteCallError) -> String {
    let line = format!("remote {method}: {error}");
    truncate_message(&escape_control_characters(&line))
}

// U+2028 and U+2029 are not control characters, but log viewers and JavaScript treat them as
// line breaks, which would split one console line in two.
pub(crate) fn escape_control_characters(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() || matches!(character, '\u{2028}' | '\u{2029}') {
                character.escape_default().to_string()
            } else {
                character.to_string()
            }
        })
        .collect()
}

fn sorted_method_names(methods: &RemoteMethods) -> Vec<String> {
    let mut names = methods.methods();
    names.sort();
    names
}

/// Runs the instant method registered as `method` with `parameters`, as Bevy's remote transport
/// does, and returns its result.
///
/// # Errors
///
/// Returns [`RemoteCallError`] when remote methods are disabled, no method has that name, the
/// method is a watching method, an `entity_named` marker in the parameters cannot be resolved,
/// Bevy cannot run it, or it returns a `BrpError`.
pub fn run_remote_call(
    world: &mut World,
    method: &str,
    mut parameters: Option<Value>,
) -> Result<Value, RemoteCallError> {
    let methods = world
        .get_resource::<RemoteMethods>()
        .ok_or(RemoteCallError::RemoteDisabled)?;
    let system = match methods.get(method) {
        Some(RemoteMethodSystemId::Instant(system)) => *system,
        Some(RemoteMethodSystemId::Watching(_)) => return Err(RemoteCallError::WatchingMethod),
        None => {
            return Err(RemoteCallError::UnknownMethod {
                name: method.to_owned(),
                registered: sorted_method_names(methods),
            });
        }
    };
    if let Some(parameters) = parameters.as_mut() {
        resolve_entity_names(world, parameters)?;
    }
    world
        .run_system_with(system, parameters)
        .map_err(|problem| RemoteCallError::CannotRun(problem.to_string()))?
        .map_err(|error| RemoteCallError::Failed {
            code: error.code,
            message: error.message,
            data: error.data,
        })
}

/// Queues a world command that calls the method and records a failure in [`DriverStatus`]. A
/// reply other than `null` becomes the running command's result `value`; a `null` reply records
/// nothing.
pub fn queue_remote_call(commands: &mut Commands, method: String, parameters: Option<Value>) {
    commands.queue(move |world: &mut World| {
        let error = match run_remote_call(world, &method, parameters) {
            Ok(Value::Null) => return,
            Ok(reply) => {
                // The called method may have removed `DriverStatus`; the reply is then dropped.
                if let Some(mut status) = world.get_resource_mut::<DriverStatus>() {
                    status.note_command_value(reply);
                }
                return;
            }
            Err(error) => error,
        };
        // The called method may have removed `DriverStatus`, and a failure must not crash.
        match world.get_resource_mut::<DriverStatus>() {
            Some(mut status) => status.note_remote_call_failure(&method, &error),
            None => error!("input driver: {}", failure_message(&method, &error)),
        }
    });
}

#[cfg(test)]
mod tests {
    use bevy::remote::{BrpError, BrpResult, RemotePlugin, error_codes};
    use serde_json::json;

    use super::*;

    fn echo_parameters(In(parameters): In<Option<Value>>) -> BrpResult {
        Ok(parameters.unwrap_or(Value::Null))
    }

    fn reports_absent_parameters(In(parameters): In<Option<Value>>) -> BrpResult {
        Ok(Value::Bool(parameters.is_none()))
    }

    fn always_fails(In(_parameters): In<Option<Value>>) -> BrpResult {
        Err(BrpError {
            code: error_codes::COMPONENT_ERROR,
            message: "bad component".to_owned(),
            data: None,
        })
    }

    fn replies_null(In(_parameters): In<Option<Value>>) -> BrpResult {
        Ok(Value::Null)
    }

    fn watches_nothing(In(_parameters): In<Option<Value>>) -> BrpResult<Option<Value>> {
        Ok(None)
    }

    fn app_with_methods() -> App {
        let mut app = App::new();
        app.add_plugins(
            RemotePlugin::default()
                .with_method_main("test/echo", echo_parameters)
                .with_method_main("test/absent", reports_absent_parameters)
                .with_method_main("test/fail", always_fails)
                .with_method_main("test/null", replies_null)
                .with_watching_method_main("test/watch", watches_nothing),
        )
        .init_resource::<DriverStatus>();
        app
    }

    fn call(world: &mut World, method: &str, parameters: Option<Value>) {
        queue_remote_call(&mut world.commands(), method.to_owned(), parameters);
        world.flush();
    }

    #[test]
    fn a_call_returns_the_method_value() {
        let mut app = app_with_methods();
        let value = run_remote_call(app.world_mut(), "test/echo", Some(json!({"a": 1})));
        assert_eq!(value, Ok(json!({"a": 1})));
    }

    #[test]
    fn absent_parameters_reach_the_method_as_none() {
        let mut app = app_with_methods();
        assert_eq!(
            run_remote_call(app.world_mut(), "test/absent", None),
            Ok(json!(true))
        );
        assert_eq!(
            run_remote_call(app.world_mut(), "test/absent", Some(json!(1))),
            Ok(json!(false))
        );
    }

    #[test]
    fn an_unknown_method_lists_the_registered_names_sorted() {
        let mut app = app_with_methods();
        let error = run_remote_call(app.world_mut(), "test/nope", None)
            .expect_err("an unknown method should fail");
        let RemoteCallError::UnknownMethod { name, registered } = &error else {
            panic!("expected UnknownMethod, got {error:?}");
        };
        assert_eq!(name, "test/nope");
        assert!(registered.is_sorted());
        for expected in ["test/absent", "test/echo", "test/fail", "test/watch"] {
            assert!(
                registered.iter().any(|known| known == expected),
                "{expected}"
            );
        }
        let message = error.to_string();
        assert!(
            message.contains("no remote method named \"test/nope\""),
            "{message}"
        );
        assert!(message.contains("test/absent, test/echo"), "{message}");
    }

    #[test]
    fn a_method_error_reports_its_message_and_code() {
        let mut app = app_with_methods();
        let error = run_remote_call(app.world_mut(), "test/fail", None)
            .expect_err("the method returns an error");
        assert_eq!(
            error,
            RemoteCallError::Failed {
                code: error_codes::COMPONENT_ERROR,
                message: "bad component".to_owned(),
                data: None
            }
        );
        assert_eq!(error.to_string(), "failed with code -23402: bad component");
    }

    fn fails_with_data(In(_parameters): In<Option<Value>>) -> BrpResult {
        Err(BrpError {
            code: error_codes::COMPONENT_ERROR,
            message: "bad component".to_owned(),
            data: Some(json!({"field": "points"})),
        })
    }

    #[test]
    fn a_method_error_keeps_its_data() {
        let mut app = App::new();
        app.add_plugins(RemotePlugin::default().with_method_main("test/data", fails_with_data));
        let error = run_remote_call(app.world_mut(), "test/data", None)
            .expect_err("the method returns an error");
        assert_eq!(
            error.to_string(),
            r#"failed with code -23402: bad component (data: {"field":"points"})"#
        );
    }

    #[test]
    fn the_failure_line_escapes_control_characters_and_is_cut() {
        let error = RemoteCallError::CannotRun("first\nsecond".to_owned());
        assert_eq!(
            failure_message("a\nERROR fake", &error),
            r"remote a\nERROR fake: cannot run method: first\nsecond"
        );
        let long_error = RemoteCallError::CannotRun("x".repeat(5000));
        let line = failure_message("game/long", &long_error);
        assert!(line.chars().count() <= 1003, "{}", line.chars().count());
        assert!(line.ends_with("..."));
    }

    fn removes_driver_status_then_fails(world: &mut World) -> BrpResult {
        world.remove_resource::<DriverStatus>();
        Err(BrpError {
            code: error_codes::INTERNAL_ERROR,
            message: "gone".to_owned(),
            data: None,
        })
    }

    #[test]
    fn a_failure_after_the_method_removed_driver_status_does_not_panic() {
        let mut app = App::new();
        app.add_plugins(RemotePlugin::default().with_method_main(
            "test/remove_status",
            |In(_parameters): In<Option<Value>>, world: &mut World| {
                removes_driver_status_then_fails(world)
            },
        ))
        .init_resource::<DriverStatus>();
        call(app.world_mut(), "test/remove_status", None);
        assert!(app.world().get_resource::<DriverStatus>().is_none());
    }

    #[test]
    fn a_watching_method_is_refused() {
        let mut app = app_with_methods();
        let error = run_remote_call(app.world_mut(), "test/watch", None)
            .expect_err("a watching method should be refused");
        assert_eq!(error, RemoteCallError::WatchingMethod);
        assert!(error.to_string().contains("stream updates"), "{error}");
    }

    #[test]
    fn without_remote_methods_the_call_says_remote_is_disabled() {
        let mut world = World::new();
        let error = run_remote_call(&mut world, "test/echo", None)
            .expect_err("no RemoteMethods should fail");
        assert_eq!(error, RemoteCallError::RemoteDisabled);
        assert!(error.to_string().contains("disabled"), "{error}");
    }

    #[test]
    fn a_failed_call_is_counted_and_recorded() {
        let mut app = app_with_methods();
        call(app.world_mut(), "test/fail", None);
        call(app.world_mut(), "test/nope", None);
        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.remote_calls_failed, 2);
        assert_eq!(status.errors.len(), 2);
        assert_eq!(
            status.errors[0],
            "remote test/fail: failed with code -23402: bad component"
        );
        assert!(status.errors[1].starts_with("remote test/nope: no remote method"));
    }

    #[test]
    fn clearing_the_queue_keeps_the_failure_count_and_the_error_exit() {
        let mut app = app_with_methods();
        call(app.world_mut(), "test/fail", None);
        let mut queue = crate::steps::DriverQueue::default();
        queue.clear_and_release_all();
        let mut status = app.world_mut().resource_mut::<DriverStatus>();
        status.synchronize_with_queue(&queue);
        assert_eq!(status.remote_calls_failed, 1);
        // Only `remote_calls_failed` is set in this app, so the whole status decides the same way.
        assert_eq!(crate::checks::exit_for_failures(&status), AppExit::error());
    }

    #[test]
    fn padded_or_capitalized_driver_names_do_not_reach_driver_methods() {
        let mut app = App::new();
        app.add_plugins(RemotePlugin::default().with_method_main("drive/clear", echo_parameters));
        for name in [" drive/clear", "Drive/clear", "drive/clear "] {
            let error = run_remote_call(app.world_mut(), name, None)
                .expect_err("only the exact name matches");
            assert!(
                matches!(error, RemoteCallError::UnknownMethod { .. }),
                "{name}: {error:?}"
            );
        }
    }

    #[test]
    fn a_missing_entity_name_fails_the_call_and_is_recorded() {
        let mut app = app_with_methods();
        call(
            app.world_mut(),
            "test/echo",
            Some(json!({"entity": {"entity_named": "missing"}})),
        );
        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.remote_calls_failed, 1);
        assert_eq!(status.errors.len(), 1);
        assert!(
            status.errors[0].starts_with(r#"remote test/echo: no entity named "missing" ("#),
            "{}",
            status.errors[0]
        );
    }

    #[test]
    fn a_resolved_entity_name_reaches_the_method_as_bits() {
        let mut app = app_with_methods();
        let entity = app.world_mut().spawn(Name::new("button")).id();
        let value = run_remote_call(
            app.world_mut(),
            "test/echo",
            Some(json!({"entity": {"entity_named": "button"}})),
        );
        assert_eq!(value, Ok(json!({"entity": entity.to_bits()})));
    }

    #[test]
    fn an_unknown_method_is_reported_before_a_missing_entity_name() {
        let mut app = app_with_methods();
        let error = run_remote_call(
            app.world_mut(),
            "test/nope",
            Some(json!({"entity": {"entity_named": "missing"}})),
        )
        .expect_err("an unknown method should fail");
        assert!(
            matches!(error, RemoteCallError::UnknownMethod { .. }),
            "{error:?}"
        );
    }

    #[test]
    fn a_marker_that_is_not_a_string_is_counted_and_recorded() {
        let mut app = app_with_methods();
        call(
            app.world_mut(),
            "test/echo",
            Some(json!({"entity": {"entity_named": 5}})),
        );
        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.remote_calls_failed, 1);
        assert_eq!(
            status.errors,
            vec!["remote test/echo: entity_named must be a string, got 5".to_owned()]
        );
    }

    #[test]
    fn a_successful_call_records_nothing() {
        let mut app = app_with_methods();
        call(app.world_mut(), "test/echo", Some(json!(1)));
        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.remote_calls_failed, 0);
        assert!(status.errors.is_empty());
    }

    fn run_as_command(app: &mut App, method: &str) -> Option<Value> {
        let origin = std::sync::Arc::new(crate::steps::CommandOrigin {
            id: 1,
            source: "drive/send".to_owned(),
            line: None,
            text: format!("remote {method}"),
            always: false,
            is_wait: false,
        });
        app.world_mut()
            .resource_mut::<DriverStatus>()
            .begin_command(origin);
        call(app.world_mut(), method, Some(json!({"a": 1})));
        let mut status = app.world_mut().resource_mut::<DriverStatus>();
        status.finish_command();
        assert_eq!(status.results.len(), 1);
        status.results[0].value.clone()
    }

    #[test]
    fn a_reply_becomes_the_command_result_value() {
        let mut app = app_with_methods();
        assert_eq!(run_as_command(&mut app, "test/echo"), Some(json!({"a": 1})));
    }

    #[test]
    fn a_null_reply_stores_no_value() {
        let mut app = app_with_methods();
        assert_eq!(run_as_command(&mut app, "test/null"), None);
    }
}
