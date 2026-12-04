//! Game-provided save and load hooks, run by the `save_state` and `load_state` commands.

use std::{
    any::TypeId,
    fmt::{self, Display},
    marker::PhantomData,
    path::{Path, PathBuf},
};

use bevy::{
    ecs::system::{IsFunctionSystem, SystemId, SystemParamFunction},
    prelude::*,
};

use crate::{
    checks::{
        DriverChecks, IntoDriverCheck, register_driver_check, register_driver_check_in_world,
    },
    discovery::DriverDescribe,
    reflect_read::{current_state, current_state_text, short_type_name},
    remote::{IntoDriverRemoteMethod, register_remote_method},
    status::DriverStatus,
    targets::{IntoDriverTarget, register_driver_target},
};

/// One-shot system id of a hook that receives the file path from the command.
pub type StateHandlerId = SystemId<In<PathBuf>, Result<(), String>>;

/// One state type that `add_driver_state` registered.
pub(crate) struct RegisteredState {
    /// Used to look the type up in the type registry.
    pub(crate) type_id: TypeId,
    /// The short type name, which is also the check name.
    pub(crate) name: String,
    /// The `Debug` text of the current state, or none while `State<S>` does not exist.
    pub(crate) current: fn(&World) -> Option<String>,
}

/// The state types `add_driver_state` already registered, so a repeat call is a no-op, and what
/// `drive/list` shows for them.
#[derive(Resource, Default)]
pub(crate) struct RegisteredStateChecks(pub(crate) Vec<RegisteredState>);

/// Marker for save and load hooks written as one-shot systems that take `In<PathBuf>`.
#[doc(hidden)]
pub struct HookFromSystem;

/// Marker for save and load hooks written as plain functions `fn(&mut World, &Path)`.
#[doc(hidden)]
pub struct HookFromFunction<Error>(PhantomData<fn() -> Error>);

/// Something [`DriverAppExt::add_save_hooks`] accepts as a save or load hook.
///
/// Two shapes work, and save and load may use different ones:
///
/// - A one-shot system that takes `In<PathBuf>` first, may take any ordinary system parameters
///   after it, and returns `Result<(), String>`.
/// - A plain function or closure `fn(&mut World, &Path) -> Result<(), E>` where `E` implements
///   `Display`, such as a function from a save-state crate that returns its own error type.
///
/// Functions and closures must be `Send + Sync + 'static`. In both shapes the error text ends
/// up in `errors` of `drive/status`, behind the command and path.
///
/// ```ignore
/// fn save_to_path(world: &mut World, path: &Path) -> Result<(), SaveError> { /* ... */ }
/// app.add_save_hooks(save_to_path, load_from_path);
/// // A closure needs typed parameters:
/// app.add_save_hooks(
///     |world: &mut World, path: &Path| -> Result<(), std::io::Error> { /* ... */ },
///     load_from_path,
/// );
/// ```
///
/// This trait is sealed: use it as a bound, but only the two shapes above implement it.
///
/// [`DriverAppExt::add_save_hooks`]: crate::DriverAppExt::add_save_hooks
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be used as a save or load hook",
    label = "not a hook the driver can run",
    note = "use a system `fn(In<PathBuf>, ..params) -> Result<(), String>`",
    note = "or a function `fn(&mut World, &Path) -> Result<(), E>` where `E: Display`"
)]
pub trait IntoDriverSaveHook<Marker>: sealed::RegisterSaveHook<Marker> {}

impl<Hook, Marker> IntoDriverSaveHook<Marker> for Hook where Hook: sealed::RegisterSaveHook<Marker> {}

mod sealed {
    use bevy::prelude::World;

    use super::StateHandlerId;

    /// Private supertrait: it keeps outside code from implementing the public trait or calling
    /// its registration method.
    pub trait RegisterSaveHook<Marker>: Sized + 'static {
        /// Registers the hook as a one-shot system in `world` and returns its id.
        fn register_save_hook(self, world: &mut World) -> StateHandlerId;
    }
}

use sealed::RegisterSaveHook;

// The output type is pinned to `Result<(), String>` so that inference does not see several
// ways to turn the function into a system.
impl<F, SystemMarker> RegisterSaveHook<(HookFromSystem, SystemMarker)> for F
where
    F: SystemParamFunction<SystemMarker, In = In<PathBuf>, Out = Result<(), String>>,
    SystemMarker: 'static,
{
    fn register_save_hook(self, world: &mut World) -> StateHandlerId {
        let system = <F as IntoSystem<
            In<PathBuf>,
            Result<(), String>,
            (IsFunctionSystem, SystemMarker),
        >>::into_system(self);
        world.register_system(system)
    }
}

impl<F, Error> RegisterSaveHook<HookFromFunction<Error>> for F
where
    F: Fn(&mut World, &Path) -> Result<(), Error> + Send + Sync + 'static,
    Error: Display + 'static,
{
    fn register_save_hook(self, world: &mut World) -> StateHandlerId {
        world.register_system(
            move |In(path): In<PathBuf>, world: &mut World| -> Result<(), String> {
                self(world, &path).map_err(|problem| problem.to_string())
            },
        )
    }
}

/// The registered save and load hooks. Fill it with
/// [`DriverAppExt::add_save_hooks`].
#[derive(Resource, Debug, Default, Clone, Copy)]
pub struct DriverStateHandlers {
    /// Hook run by `save_state`.
    pub save: Option<StateHandlerId>,
    /// Hook run by `load_state`.
    pub load: Option<StateHandlerId>,
}

/// Which hook a state command runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateOperation {
    /// Run the save hook.
    Save,
    /// Run the load hook.
    Load,
}

impl StateOperation {
    fn command_name(self) -> &'static str {
        match self {
            Self::Save => "save_state",
            Self::Load => "load_state",
        }
    }

    fn past_tense(self) -> &'static str {
        match self {
            Self::Save => "saved",
            Self::Load => "loaded",
        }
    }

    fn hook_name(self) -> &'static str {
        match self {
            Self::Save => "save",
            Self::Load => "load",
        }
    }
}

/// Why a state operation failed.
#[derive(Debug, PartialEq, Eq)]
pub enum StateOperationError {
    /// No hook of this kind is registered.
    NoHandler(StateOperation),
    /// Bevy could not run the registered system.
    CannotRun(String),
    /// The hook ran and returned an error.
    HandlerFailed(String),
}

impl fmt::Display for StateOperationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoHandler(operation) => write!(
                formatter,
                "no {} system registered: call add_save_hooks",
                operation.hook_name()
            ),
            Self::CannotRun(problem) => write!(formatter, "cannot run handler: {problem}"),
            Self::HandlerFailed(problem) => write!(formatter, "handler failed: {problem}"),
        }
    }
}

impl std::error::Error for StateOperationError {}

/// Runs the registered hook for `operation` with `path`.
///
/// # Errors
///
/// Returns [`StateOperationError`] when no hook is registered, the hook cannot run, or the
/// hook returns an error.
pub fn run_state_operation(
    world: &mut World,
    operation: StateOperation,
    path: &str,
) -> Result<(), StateOperationError> {
    let handlers = world
        .get_resource::<DriverStateHandlers>()
        .copied()
        .unwrap_or_default();
    let handler = match operation {
        StateOperation::Save => handlers.save,
        StateOperation::Load => handlers.load,
    }
    .ok_or(StateOperationError::NoHandler(operation))?;
    world
        .run_system_with::<In<PathBuf>, Result<(), String>>(handler, PathBuf::from(path))
        .map_err(|problem| StateOperationError::CannotRun(problem.to_string()))?
        .map_err(StateOperationError::HandlerFailed)
}

/// Queues a world command that runs the hook and records the outcome in [`DriverStatus`]. A
/// failure counts in [`DriverStatus::state_operations_failed`] and fails the running command.
pub fn queue_state_operation(commands: &mut Commands, operation: StateOperation, path: String) {
    commands.queue(
        move |world: &mut World| match run_state_operation(world, operation, &path) {
            Ok(()) => world
                .resource_mut::<DriverStatus>()
                .note_state_operation(format!("{} {path}", operation.past_tense())),
            Err(problem) => world
                .resource_mut::<DriverStatus>()
                .note_state_operation_failure(
                    &format!("{} {path}", operation.command_name()),
                    &problem.to_string(),
                ),
        },
    );
}

/// Registers [`DriverStateHandlers`].
pub struct DriverStateHandlersPlugin;

impl Plugin for DriverStateHandlersPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<DriverStateHandlers>();
    }
}

/// App methods for connecting a game's save and load code to the driver.
pub trait DriverAppExt {
    /// Registers the hooks that `save_state` and `load_state` run.
    ///
    /// Each hook is either a plain function `fn(&mut World, &Path) -> Result<(), E>` with
    /// `E: Display`, or a one-shot system that receives the file path as `In<PathBuf>`, may take
    /// any ordinary system parameters after it, and returns `Result<(), String>` (see
    /// [`IntoDriverSaveHook`]). Save and load may use different shapes. A returned error is
    /// recorded as its `Display` text. A hook should return an `Err` rather than panic (for
    /// example, do not `unwrap` a missing file): a panic crashes the game with a non-zero exit code
    /// and is not recorded as a failed command.
    ///
    /// Functions and closures must be `Send + Sync + 'static`; a closure needs typed parameters:
    ///
    /// ```ignore
    /// app.add_save_hooks(save_to_path, load_from_path);
    /// app.add_save_hooks(
    ///     |world: &mut World, path: &Path| -> Result<(), std::io::Error> { /* ... */ },
    ///     load_from_path,
    /// );
    /// ```
    ///
    /// # Panics
    ///
    /// Panics with `driver save hooks are registered twice` when hooks were already registered.
    fn add_save_hooks<SaveMarker, LoadMarker>(
        &mut self,
        save_hook: impl IntoDriverSaveHook<SaveMarker>,
        load_hook: impl IntoDriverSaveHook<LoadMarker>,
    ) -> &mut Self;

    /// Registers a check the `expect` command can run by `name`.
    ///
    /// The check is an ordinary Bevy system (see [`IntoDriverCheck`]). It takes either no `In`, or
    /// `In<T>` where `T` implements `Deserialize` and is read from the command's `arguments`
    /// (`In<Value>` takes them as they are). It returns any `Serialize` value, or bevy's
    /// `Result<T>`, where an `Err` fails the check with the error's message:
    ///
    /// ```ignore
    /// fn player_health(player: Single<&Health, With<Player>>) -> u32 { player.0 }
    /// fn cell_color(In(cell): In<Cell>, grid: Res<Grid>) -> Result<String> { /* ... */ }
    /// app.add_check("player_health", player_health)
    ///     .add_check("cell_color", cell_color.described("Color name of a board cell"));
    /// ```
    ///
    /// [`DriverDescribe::described`] adds a description, which `drive/list` shows next to the
    /// name.
    ///
    /// A check without `In` fails with "check NAME takes no arguments, got ARGUMENTS" when the
    /// script gives it arguments other than `null`, nothing, or `{}`. Arguments that do not
    /// deserialize into `T`, and a system whose parameters cannot be fetched (a `Single` with no
    /// match, or several), fail the check with a message naming it; nothing panics.
    ///
    /// Returning `Result<T, String>` does not compile ("type annotations needed"), because that
    /// type is itself serializable and would silently become `{"Ok": ...}`. Return bevy's
    /// `Result<T>`, or convert with `.map_err(BevyError::from)`.
    ///
    /// Registering a name the game already registered panics at startup with
    /// `driver check "NAME" is registered twice`. A name that belongs to a built-in check
    /// (`resource`, `component`, `hovered_entities`) replaces the built-in and logs an info line
    /// naming it. Works before or after adding [`InputDriverPlugin`]. A check should return `Err`
    /// rather than panic: a panic crashes the game with a non-zero exit code and is not recorded
    /// as a failed check.
    ///
    /// # Panics
    ///
    /// Panics when the game already registered a check under `name`.
    ///
    /// [`InputDriverPlugin`]: crate::InputDriverPlugin
    /// [`IntoDriverCheck`]: crate::checks::IntoDriverCheck
    /// [`DriverDescribe::described`]: crate::DriverDescribe::described
    fn add_check<Marker>(
        &mut self,
        name: impl Into<String>,
        check: impl IntoDriverCheck<Marker>,
    ) -> &mut Self;

    /// Registers a check named after the short name of the `States` type `S` (`GameState` for
    /// `my_game::GameState`) that returns the current state as its `Debug` text, so no check
    /// system is needed. It also makes the state appear in the `states` list of `drive/list`.
    ///
    /// ```ignore
    /// app.add_driver_state::<GameState>();
    /// // script: {"command":"expect","check":"GameState","equals":"Playing"}
    /// ```
    ///
    /// A unit variant gives `"Playing"`; a variant with data gives its `Debug` text, such as
    /// `"Level(3)"`. This is `Debug` text; the built-in `resource` and `component` checks give
    /// reflect-serialized JSON instead (`{"Level":3}`). Unit variants read `"Playing"` in both.
    /// While `State<S>` does not exist (not entered yet, or a sub-state that is
    /// off) the check fails with "GameState does not exist right now". Calling this again for
    /// the same state type does nothing. Two different state types with the same short name
    /// share one check name, so registering the second panics like any other duplicate check
    /// name.
    ///
    /// # Panics
    ///
    /// Panics when a check with the state's short name is already registered by the game, unless
    /// that check came from this method for the same `S`.
    fn add_driver_state<S: States>(&mut self) -> &mut Self;

    /// Registers a target that `click`, `mouse_move`, `touch`, `drag`, and `touch_drag` can aim
    /// at by `name`, such as `{"command":"click","at":{"target":"cell","column":3,"row":5}}`.
    ///
    /// The target is an ordinary Bevy system (see [`IntoDriverTarget`]). It takes either no `In`,
    /// or `In<T>` where `T` implements `Deserialize` and is read from every key of the `at`
    /// object except `target` (`In<Value>` takes the object as it is). It returns a logical window
    /// position (origin top left) as `Vec2`, or bevy's `Result<Vec2>`:
    ///
    /// ```ignore
    /// fn cell(In(cell): In<Cell>, grid: Res<Grid>) -> Result<Vec2> { /* ... */ }
    /// app.add_target("cell", cell.described("Center of a board cell (column, row)"));
    /// ```
    ///
    /// [`DriverDescribe::described`] adds a description, which `drive/list` shows next to the
    /// name.
    ///
    /// A target without `In` fails with `target "NAME" takes no arguments, got ARGUMENTS` when
    /// `at` has keys other than `target`. It runs right before its command's input is sent, so
    /// it sees the layout as earlier commands left it. On an error, bad arguments, or an unknown
    /// name, the command sends no input and the failure is recorded in `errors` and
    /// `targets_failed` of `drive/status`. Registering a name the game already registered panics
    /// at startup with `driver target "NAME" is registered twice`. The built-in target `name`
    /// is replaced by a game target of that name, and an info line names it. Works before or
    /// after adding [`InputDriverPlugin`].
    ///
    /// # Panics
    ///
    /// Panics when the game already registered a target under `name`.
    ///
    /// [`InputDriverPlugin`]: crate::InputDriverPlugin
    /// [`IntoDriverTarget`]: crate::targets::IntoDriverTarget
    /// [`DriverDescribe::described`]: crate::DriverDescribe::described
    fn add_target<Marker>(
        &mut self,
        name: impl Into<String>,
        target: impl IntoDriverTarget<Marker>,
    ) -> &mut Self;

    /// Registers a BRP method served next to the `drive/*` methods, such as `game/score`.
    ///
    /// The handler receives the request params. Add `.described("...")` to the system to show a
    /// description in the `methods` section of `drive/list`. Works before or after adding
    /// [`InputDriverPlugin`]. The methods are served only while a `RemotePlugin` exists: the
    /// driver's, once a `--drive-script` or `--drive-port` argument or a plugin field activates
    /// it, or one the game adds itself. An idle driver serves nothing and does not warn.
    /// Methods registered before any `RemoteMethods` exists are added when the driver's
    /// `RemotePlugin` builds or in `Startup`; if no `RemotePlugin` exists by then, a warning
    /// names them.
    ///
    /// Names starting with `drive/` are reserved: such a method is refused with an error log and
    /// not registered. A name that replaces an existing method, built in or from an earlier
    /// call, logs a warning.
    ///
    /// [`InputDriverPlugin`]: crate::InputDriverPlugin
    fn add_remote_method<Marker>(
        &mut self,
        name: impl Into<String>,
        handler: impl IntoDriverRemoteMethod<Marker>,
    ) -> &mut Self;
}

/// Registers the check named after `S` and records `S` for `drive/list`. A repeat call for the
/// same type does nothing.
///
/// # Panics
///
/// Panics when the game already registered a check with the state's short name.
pub(crate) fn register_driver_state_in_world<S: States>(world: &mut World) {
    let type_id = TypeId::of::<S>();
    let mut registered = world.get_resource_or_insert_with(RegisteredStateChecks::default);
    if registered.0.iter().any(|state| state.type_id == type_id) {
        return;
    }
    let name = short_type_name::<S>().to_owned();
    registered.0.push(RegisteredState {
        type_id,
        name: name.clone(),
        current: current_state_text::<S>,
    });
    let described = current_state::<S>.described(format!("current {name}"));
    register_driver_check_in_world(world, name.clone(), described);
    world.resource_mut::<DriverChecks>().mark_state(&name);
}

impl DriverAppExt for App {
    fn add_check<Marker>(
        &mut self,
        name: impl Into<String>,
        check: impl IntoDriverCheck<Marker>,
    ) -> &mut Self {
        register_driver_check(self, name.into(), check);
        self
    }

    fn add_driver_state<S: States>(&mut self) -> &mut Self {
        register_driver_state_in_world::<S>(self.world_mut());
        self
    }

    fn add_target<Marker>(
        &mut self,
        name: impl Into<String>,
        target: impl IntoDriverTarget<Marker>,
    ) -> &mut Self {
        register_driver_target(self, name.into(), target);
        self
    }

    fn add_remote_method<Marker>(
        &mut self,
        name: impl Into<String>,
        handler: impl IntoDriverRemoteMethod<Marker>,
    ) -> &mut Self {
        register_remote_method(self, name.into(), handler);
        self
    }

    fn add_save_hooks<SaveMarker, LoadMarker>(
        &mut self,
        save_hook: impl IntoDriverSaveHook<SaveMarker>,
        load_hook: impl IntoDriverSaveHook<LoadMarker>,
    ) -> &mut Self {
        let already_registered = self
            .world()
            .get_resource::<DriverStateHandlers>()
            .is_some_and(|handlers| handlers.save.is_some() || handlers.load.is_some());
        assert!(
            !already_registered,
            "driver save hooks are registered twice"
        );
        let save = save_hook.register_save_hook(self.world_mut());
        let load = load_hook.register_save_hook(self.world_mut());
        self.insert_resource(DriverStateHandlers {
            save: Some(save),
            load: Some(load),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::checks::{CheckError, DriverChecks, run_check};

    #[derive(Resource, Default)]
    struct LastPath(Option<PathBuf>);

    fn remember_path(In(path): In<PathBuf>, mut last: ResMut<LastPath>) -> Result<(), String> {
        last.0 = Some(path);
        Ok(())
    }

    fn always_fail(In(_path): In<PathBuf>) -> Result<(), String> {
        Err("disk full".to_owned())
    }

    #[derive(States, Debug, Clone, PartialEq, Eq, Hash)]
    enum Phase {
        Menu,
        Level(u8),
    }

    #[test]
    fn a_state_check_returns_the_debug_text_of_the_current_state() {
        let mut app = App::new();
        app.add_driver_state::<Phase>();
        app.insert_resource(State::new(Phase::Menu));
        assert_eq!(
            run_check(app.world_mut(), "Phase", Value::Null),
            Ok(Value::String("Menu".to_owned()))
        );
        app.insert_resource(State::new(Phase::Level(3)));
        assert_eq!(
            run_check(app.world_mut(), "Phase", Value::Null),
            Ok(Value::String("Level(3)".to_owned()))
        );
    }

    mod other_module {
        use bevy::prelude::States;

        #[derive(States, Debug, Default, Clone, PartialEq, Eq, Hash)]
        pub enum Phase {
            #[default]
            Intro,
        }
    }

    #[test]
    fn registering_a_state_check_twice_for_the_same_type_does_nothing() {
        let mut app = App::new();
        app.add_driver_state::<Phase>().add_driver_state::<Phase>();
        assert_eq!(
            app.world().resource::<DriverChecks>().names(),
            vec!["Phase".to_owned()]
        );
    }

    #[test]
    #[should_panic(expected = "driver check \"Phase\" is registered twice")]
    fn two_state_types_with_the_same_short_name_panic() {
        let mut app = App::new();
        app.add_driver_state::<Phase>()
            .add_driver_state::<other_module::Phase>();
    }

    #[test]
    #[should_panic(expected = "driver save hooks are registered twice")]
    fn registering_save_hooks_twice_panics() {
        let mut app = App::new();
        app.add_plugins(DriverStateHandlersPlugin);
        app.add_save_hooks(remember_path, always_fail)
            .add_save_hooks(remember_path, always_fail);
    }

    #[test]
    fn a_state_check_fails_while_the_state_does_not_exist() {
        let mut app = App::new();
        app.add_driver_state::<Phase>();
        assert_eq!(
            run_check(app.world_mut(), "Phase", Value::Null),
            Err(CheckError::Failed(
                "Phase does not exist right now".to_owned()
            ))
        );
    }

    #[test]
    fn missing_handlers_name_the_fix() {
        let mut world = World::new();
        let problem = run_state_operation(&mut world, StateOperation::Save, "a.txt")
            .expect_err("no handler is registered");
        assert_eq!(
            problem,
            StateOperationError::NoHandler(StateOperation::Save)
        );
        assert_eq!(
            problem.to_string(),
            "no save system registered: call add_save_hooks"
        );
    }

    #[test]
    fn runs_the_matching_handler_with_the_path() {
        let mut world = World::new();
        world.init_resource::<LastPath>();
        let handlers = DriverStateHandlers {
            save: Some(world.register_system(remember_path)),
            load: Some(world.register_system(always_fail)),
        };
        world.insert_resource(handlers);

        run_state_operation(&mut world, StateOperation::Save, "slot.txt").expect("save works");
        assert_eq!(
            world.resource::<LastPath>().0.as_deref(),
            Some(std::path::Path::new("slot.txt"))
        );
        assert_eq!(
            run_state_operation(&mut world, StateOperation::Load, "slot.txt"),
            Err(StateOperationError::HandlerFailed("disk full".to_owned()))
        );
    }
}
