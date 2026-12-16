//! Game-provided targets: named systems that turn JSON arguments into a logical window position,
//! so a script can say where to point by meaning (a board cell) instead of by pixel.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    marker::PhantomData,
};

#[cfg(feature = "ui")]
use accesskit::Role;
#[cfg(feature = "ui")]
use bevy::{
    a11y::AccessibilityNode,
    picking::hover::Hovered,
    text::TextSpan,
    ui::{
        ComputedNode, ComputedUiTargetCamera, Display, IsDefaultUiCamera, UiGlobalTransform,
        UiTargetCamera, widget::Text,
    },
};
use bevy::{
    camera::{RenderTarget, visibility::RenderLayers},
    ecs::{
        entity_disabling::Disabled,
        error::BevyError,
        query::Allow,
        system::{
            Adapt, AdapterSystem, FunctionSystem, IsFunctionSystem, RunSystemError, System,
            SystemId, SystemIn, SystemParam, SystemParamFunction,
        },
    },
    log::info,
    prelude::*,
    window::{PrimaryWindow, WindowRef},
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;

use crate::{
    checks::{bevy_error_message, truncate_message},
    commands::{DriverCommand, DriverTarget, RegionSource},
    discovery::{
        Described, DescribedMarker, DriverDescribe, EntryDetails, ListedName, listed_names,
    },
    entity_names::{EntityNameError, find_matches, named_path, resolve_entity_names},
    reflect_read::short_type_name,
    status::DriverStatus,
    steps::{DriverQueue, expand_command},
    text_script::{closest, did_you_mean},
};

/// One-shot system id of a target that receives the script's arguments and returns a logical
/// window position.
pub type TargetSystemId = SystemId<In<Value>, Result<Vec2, String>>;

/// The registered targets by name. Fill it with [`DriverAppExt::add_target`].
///
/// [`DriverAppExt::add_target`]: crate::DriverAppExt::add_target
#[derive(Resource, Debug, Default)]
pub struct DriverTargets {
    systems: BTreeMap<String, TargetSystemId>,
    /// Names whose current target is one of the driver's own, which a game may replace.
    built_in: BTreeSet<String>,
    /// What `drive/list` shows next to each name.
    details: BTreeMap<String, EntryDetails>,
}

impl DriverTargets {
    /// Registers `system` under `name`, replacing any target with that name, and returns the
    /// replaced system so the caller can unregister it.
    ///
    /// This is the raw map operation: it does not apply the duplicate-name rule that
    /// [`DriverAppExt::add_target`] enforces.
    ///
    /// [`DriverAppExt::add_target`]: crate::DriverAppExt::add_target
    pub fn insert(&mut self, name: String, system: TargetSystemId) -> Option<TargetSystemId> {
        self.built_in.remove(&name);
        self.details.remove(&name);
        self.systems.insert(name, system)
    }

    /// Stores what `drive/list` shows for the target under `name`.
    pub(crate) fn set_details(&mut self, name: String, details: EntryDetails) {
        self.details.insert(name, details);
    }

    /// Every target with its source, input type, and description, sorted by name.
    pub(crate) fn listed(&self) -> Vec<ListedName> {
        listed_names(self.systems.keys(), &self.built_in, &self.details)
    }

    /// Registers a target of the driver's own, so a game target may replace it later.
    pub(crate) fn insert_built_in(&mut self, name: String, system: TargetSystemId) {
        self.built_in.insert(name.clone());
        self.systems.insert(name, system);
    }

    /// Whether the target under `name` is one of the driver's own.
    pub(crate) fn is_built_in(&self, name: &str) -> bool {
        self.built_in.contains(name)
    }

    /// The system registered under `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<TargetSystemId> {
        self.systems.get(name).copied()
    }

    /// Every registered name, sorted.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        self.systems.keys().cloned().collect()
    }
}

/// Why a target did not give a position.
#[derive(Debug, PartialEq)]
pub enum TargetError {
    /// No target has this name.
    Unknown {
        /// The requested name.
        name: String,
        /// Every registered name, sorted.
        registered: Vec<String>,
    },
    /// An `entity_named` marker in the arguments did not resolve to one entity.
    EntityName {
        /// Name of the target.
        name: String,
        /// Why the marker did not resolve.
        problem: EntityNameError,
    },
    /// Bevy could not run the registered system.
    CannotRun {
        /// Name of the target.
        name: String,
        /// What Bevy reported.
        problem: String,
    },
    /// The target ran and returned an error.
    Failed {
        /// Name of the target.
        name: String,
        /// The message the target returned.
        problem: String,
    },
    /// A `screenshot` region by `Name` or target did not give a rectangle.
    Region {
        /// Output path of the screenshot.
        path: String,
        /// Why there is no rectangle.
        problem: String,
    },
    /// The target returned a position with a NaN or infinite coordinate.
    NotFinite {
        /// Name of the target.
        name: String,
        /// The position it returned.
        position: Vec2,
    },
}

const NO_ARGUMENTS_PREFIX: &str = "takes no arguments";
const BAD_ARGUMENTS_PREFIX: &str = "has bad arguments";

fn is_argument_problem(problem: &str) -> bool {
    problem.starts_with(NO_ARGUMENTS_PREFIX) || problem.starts_with(BAD_ARGUMENTS_PREFIX)
}

impl fmt::Display for TargetError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown { name, registered } if registered.is_empty() => write!(
                formatter,
                "no target named \"{name}\"; registered targets: none (register one with \
                 add_target)"
            ),
            Self::Unknown { name, registered } => {
                let suggestion = closest(name, registered.iter().map(String::as_str));
                match suggestion {
                    Some(_) => write!(
                        formatter,
                        "no target named \"{name}\"{} Registered targets: {}",
                        did_you_mean(suggestion),
                        registered.join(", ")
                    ),
                    None => write!(
                        formatter,
                        "no target named \"{name}\"; registered targets: {}",
                        registered.join(", ")
                    ),
                }
            }
            Self::EntityName { name, problem } => {
                write!(formatter, "target \"{name}\": {problem}")
            }
            Self::CannotRun { name, problem } => {
                write!(formatter, "target \"{name}\" cannot run: {problem}")
            }
            // The driver's own argument problems read as a sentence about the target; a message
            // from the game's system follows a colon.
            Self::Failed { name, problem } if is_argument_problem(problem) => {
                write!(formatter, "target \"{name}\" {problem}")
            }
            Self::Failed { name, problem } => write!(formatter, "target \"{name}\": {problem}"),
            Self::Region { path, problem } => {
                write!(formatter, "region of \"{path}\": {problem}")
            }
            Self::NotFinite { name, position } => write!(
                formatter,
                "target \"{name}\" returned a position that is not finite: {position}"
            ),
        }
    }
}

impl std::error::Error for TargetError {}

/// Runs the target system named by `target` with its arguments.
///
/// A missing [`DriverTargets`] resource counts as no target being registered.
///
/// # Errors
///
/// Returns [`TargetError`] when no target has that name, an `entity_named` marker in the arguments
/// cannot be resolved, Bevy cannot run it, it returns an error, or its position is not finite.
pub fn resolve_target(world: &mut World, target: &DriverTarget) -> Result<Vec2, TargetError> {
    let name = &target.target;
    let registered = world.get_resource::<DriverTargets>();
    let Some(system) = registered.and_then(|targets| targets.get(name)) else {
        return Err(TargetError::Unknown {
            name: name.clone(),
            registered: registered.map(DriverTargets::names).unwrap_or_default(),
        });
    };
    let mut arguments = target.arguments.clone();
    // Each value is resolved on its own so an argument that is itself named `entity_named` is
    // not mistaken for a marker covering the whole map.
    for value in arguments.values_mut() {
        resolve_entity_names(world, value).map_err(|problem| TargetError::EntityName {
            name: name.clone(),
            problem,
        })?;
    }
    let arguments = Value::Object(arguments);
    let position = world
        .run_system_with::<In<Value>, Result<Vec2, String>>(system, arguments)
        .map_err(|problem| TargetError::CannotRun {
            name: name.clone(),
            problem: problem.to_string(),
        })?
        .map_err(|problem| TargetError::Failed {
            name: name.clone(),
            problem,
        })?;
    if position.is_finite() {
        Ok(position)
    } else {
        Err(TargetError::NotFinite {
            name: name.clone(),
            position,
        })
    }
}

/// Replaces every target in `command` with the position its system returns. A `screenshot`
/// region that names a UI node becomes that node's `[x, y, width, height]` instead.
///
/// # Errors
///
/// Returns the first [`TargetError`] from [`resolve_target`], or [`TargetError::Region`] when a
/// screenshot region has no rectangle.
pub fn resolve_command(
    world: &mut World,
    command: DriverCommand,
) -> Result<DriverCommand, TargetError> {
    if let DriverCommand::Screenshot {
        path,
        region: Some(RegionSource::Target(target)),
        padding,
    } = &command
    {
        let rectangle =
            resolve_region_target(world, target).map_err(|problem| TargetError::Region {
                path: path.clone(),
                problem,
            })?;
        return Ok(DriverCommand::Screenshot {
            path: path.clone(),
            region: Some(RegionSource::Pixels(rectangle)),
            padding: *padding,
        });
    }
    command.resolve_targets(|target| resolve_target(world, target))
}

const REGION_NEEDS_RECTANGLE: &str = "region needs a UI node or [x, y, width, height]";

/// The logical `[x, y, width, height]` of the UI node a region names. Any other target only yields
/// a point, so it is refused without running it (a game target may have side effects).
fn resolve_region_target(world: &mut World, target: &DriverTarget) -> Result<[f32; 4], String> {
    let Some(selector) = region_selector(target) else {
        let kinds = if cfg!(feature = "ui") {
            "\"name\" or \"ui_text\""
        } else {
            "\"name\""
        };
        return Err(format!(
            "{REGION_NEEDS_RECTANGLE}; target {:?} only gives a point, so use a {kinds} target \
             instead, or write the region as [x, y, width, height]",
            target.target
        ));
    };
    world
        .run_system_cached_with::<In<NodeSelector>, Result<[f32; 4], String>, _, _>(
            region_rectangle,
            selector?,
        )
        .map_err(|problem| problem.to_string())?
}

/// How a region picks its UI node: by `Name`, or (with the `ui` feature) by visible text.
#[derive(Clone)]
enum NodeSelector {
    Name(String),
    #[cfg(feature = "ui")]
    Text(String),
}

/// None when the target is not one that can give a rectangle.
fn region_selector(target: &DriverTarget) -> Option<Result<NodeSelector, String>> {
    if target.target == NAME_TARGET {
        return Some(
            single_string_argument(target, "name", "a Name region", "a name")
                .map(NodeSelector::Name),
        );
    }
    #[cfg(feature = "ui")]
    {
        if target.target == UI_TEXT_TARGET {
            return Some(
                single_string_argument(target, "text", "a ui_text region", "text")
                    .map(NodeSelector::Text),
            );
        }
    }
    None
}

/// The one string argument `key` of a region target, and an error when anything else is given.
fn single_string_argument(
    target: &DriverTarget,
    key: &str,
    kind: &str,
    noun: &str,
) -> Result<String, String> {
    if let Some(other) = target.arguments.keys().find(|other| other.as_str() != key) {
        return Err(format!("{kind} takes only {noun}, not {other:?}"));
    }
    target
        .arguments
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("{kind} needs a {key} string"))
}

// A clear between queueing and running means the script was abandoned, so the command must not
// come back to life.
fn resolve_in_world(world: &mut World, command: DriverCommand, generation: u64) {
    let mut queue = world.resource_mut::<DriverQueue>();
    queue.finish_target_resolution();
    if queue.generation() != generation {
        return;
    }
    let name = command.name();
    let resolved = match command {
        // Each step resolves on its own so a failure can name the step. Nothing is sent unless
        // every step resolves.
        DriverCommand::SameFrame { steps } => resolve_group_steps(world, steps),
        other => resolve_command(world, other).map_err(|problem| format!("{name}: {problem}")),
    };
    match resolved {
        Ok(resolved) => world
            .resource_mut::<DriverQueue>()
            .push_steps_to_front(expand_command(&resolved)),
        Err(message) => world
            .resource_mut::<DriverStatus>()
            .note_target_failure(truncate_message(&message)),
    }
}

fn resolve_group_steps(
    world: &mut World,
    steps: Vec<DriverCommand>,
) -> Result<DriverCommand, String> {
    let mut resolved = Vec::with_capacity(steps.len());
    for (index, step) in steps.into_iter().enumerate() {
        let step = resolve_command(world, step)
            .map_err(|problem| format!("same_frame step {}: {problem}", index + 1))?;
        resolved.push(step);
    }
    Ok(DriverCommand::SameFrame { steps: resolved })
}

/// Queues a world command that resolves the command's targets and puts its steps at the front of
/// the queue, or records the failure in [`DriverStatus`] and sends no input.
///
/// `generation` is [`DriverQueue::generation`] when this was queued; if the queue was cleared
/// since, nothing happens.
pub fn queue_target_resolution(commands: &mut Commands, command: DriverCommand, generation: u64) {
    commands.queue(move |world: &mut World| resolve_in_world(world, command, generation));
}

/// What a target system may return: a [`Vec2`] logical window position, or bevy's
/// `Result<Vec2>` where an `Err` fails the target with the error's message.
///
/// `Result<Vec2, String>` is not accepted; return bevy's `Result<Vec2>`, or map the error with
/// `.map_err(BevyError::from)`.
///
/// [`BevyError`]: bevy::ecs::error::BevyError
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be the output of a driver target",
    label = "a target returns a `Vec2` or bevy's `Result<Vec2>`",
    note = "`Result<Vec2, String>` is not accepted: return bevy's `Result<Vec2>` instead"
)]
pub trait TargetOutput {
    /// The position, or the failure message.
    ///
    /// # Errors
    ///
    /// Returns the failure message when the target returned an error.
    fn into_target_position(self) -> Result<Vec2, String>;
}

impl TargetOutput for Vec2 {
    fn into_target_position(self) -> Result<Vec2, String> {
        Ok(self)
    }
}

impl TargetOutput for Result<Vec2, BevyError> {
    fn into_target_position(self) -> Result<Vec2, String> {
        self.map_err(|problem| bevy_error_message(&problem))
    }
}

/// Marker for targets whose system takes no `In` input.
#[doc(hidden)]
pub struct WithoutArguments;

/// Marker for targets whose system takes `In<T>`.
#[doc(hidden)]
pub struct WithArguments;

/// Runs a target system that takes no `In`: an `at` object with only `target` is fine, and so is
/// `null`.
#[doc(hidden)]
pub struct WithoutArgumentsAdapter;

impl<S> Adapt<S> for WithoutArgumentsAdapter
where
    S: System<In = ()>,
    S::Out: TargetOutput,
{
    type In = In<Value>;
    type Out = Result<Vec2, String>;

    fn adapt(
        &mut self,
        input: Value,
        run_system: impl FnOnce(SystemIn<'_, S>) -> Result<S::Out, RunSystemError>,
    ) -> Result<Self::Out, RunSystemError> {
        let has_arguments = match &input {
            Value::Null => false,
            Value::Object(fields) => !fields.is_empty(),
            _ => true,
        };
        if has_arguments {
            return Ok(Err(format!("{NO_ARGUMENTS_PREFIX}, got {input}")));
        }
        Ok(run_system(())?.into_target_position())
    }
}

/// Runs a target system that takes `In<T>`, deserializing `T` from the `at` object.
#[doc(hidden)]
pub struct WithArgumentsAdapter<Arguments> {
    arguments: PhantomData<fn() -> Arguments>,
}

impl<S, Arguments> Adapt<S> for WithArgumentsAdapter<Arguments>
where
    S: System<In = In<Arguments>>,
    S::Out: TargetOutput,
    Arguments: DeserializeOwned + 'static,
{
    type In = In<Value>;
    type Out = Result<Vec2, String>;

    fn adapt(
        &mut self,
        input: Value,
        run_system: impl FnOnce(SystemIn<'_, S>) -> Result<S::Out, RunSystemError>,
    ) -> Result<Self::Out, RunSystemError> {
        let arguments = match serde_json::from_value::<Arguments>(input) {
            Ok(arguments) => arguments,
            Err(problem) => {
                return Ok(Err(format!("{BAD_ARGUMENTS_PREFIX}: {problem}")));
            }
        };
        Ok(run_system(arguments)?.into_target_position())
    }
}

/// An ordinary Bevy system that [`DriverAppExt::add_target`] accepts.
///
/// Its input is either no `In` at all (the target takes no arguments) or `In<T>` where `T`
/// implements [`DeserializeOwned`]; its output is a [`Vec2`] or bevy's `Result<Vec2>`. The
/// `Marker` type parameter only tells the two shapes apart; callers never name it. Only plain
/// functions and closures qualify, not piped or chained systems.
///
/// [`DriverAppExt::add_target`]: crate::DriverAppExt::add_target
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be registered as a driver target",
    label = "not a plain function or closure the driver can use as a target",
    note = "a target is a plain fn or closure with no `In` or `In<T>` where `T: DeserializeOwned`",
    note = "it returns a `Vec2` or bevy's `Result<Vec2>`, not `Result<Vec2, String>`"
)]
pub trait IntoDriverTarget<Marker>: Sized + 'static {
    /// The erased system the driver stores.
    type System: System<In = In<Value>, Out = Result<Vec2, String>>;

    /// Wraps the system so it reads the `at` object as JSON.
    fn into_driver_target_system(self) -> Self::System;

    /// The text `drive/list` shows for this target; set with [`DriverDescribe::described`].
    ///
    /// [`DriverDescribe::described`]: crate::DriverDescribe::described
    fn description(&self) -> Option<String> {
        None
    }

    /// The short type name of the `In<T>` input, or none when the system takes no input. Shown by
    /// `drive/list` as a hint only.
    fn takes(&self) -> Option<String> {
        None
    }

    /// Whether the system takes an `In` input. Shown by `drive/list` as `takes_arguments`.
    fn takes_arguments(&self) -> bool {
        false
    }
}

impl<S, Marker> IntoDriverTarget<(DescribedMarker, Marker)> for Described<S>
where
    S: IntoDriverTarget<Marker>,
{
    type System = S::System;

    fn into_driver_target_system(self) -> Self::System {
        self.into_inner().into_driver_target_system()
    }

    fn description(&self) -> Option<String> {
        Some(self.description_text().to_owned())
    }

    fn takes(&self) -> Option<String> {
        self.inner().takes()
    }

    fn takes_arguments(&self) -> bool {
        self.inner().takes_arguments()
    }
}

impl<F, SystemMarker> IntoDriverTarget<(WithoutArguments, SystemMarker)> for F
where
    F: SystemParamFunction<SystemMarker, In = ()>,
    F::Out: TargetOutput + 'static,
    SystemMarker: 'static,
{
    type System =
        AdapterSystem<WithoutArgumentsAdapter, FunctionSystem<SystemMarker, (), F::Out, F>>;

    fn into_driver_target_system(self) -> Self::System {
        // The output type is pinned to the function's own: bevy_ecs would also accept
        // `Result<T, BevyError>` as an unwrapped `T`, which makes inference ambiguous.
        let system =
            <F as IntoSystem<(), F::Out, (IsFunctionSystem, SystemMarker)>>::into_system(self);
        let debug_name = system.name();
        AdapterSystem::new(WithoutArgumentsAdapter, system, debug_name)
    }
}

impl<F, Arguments, SystemMarker> IntoDriverTarget<(WithArguments, Arguments, SystemMarker)> for F
where
    F: SystemParamFunction<SystemMarker, In = In<Arguments>>,
    Arguments: DeserializeOwned + 'static,
    F::Out: TargetOutput + 'static,
    SystemMarker: 'static,
{
    type System = AdapterSystem<
        WithArgumentsAdapter<Arguments>,
        FunctionSystem<SystemMarker, In<Arguments>, F::Out, F>,
    >;

    fn into_driver_target_system(self) -> Self::System {
        let system =
            <F as IntoSystem<In<Arguments>, F::Out, (IsFunctionSystem, SystemMarker)>>::into_system(
                self,
            );
        let debug_name = system.name();
        let adapter = WithArgumentsAdapter {
            arguments: PhantomData,
        };
        AdapterSystem::new(adapter, system, debug_name)
    }

    fn takes(&self) -> Option<String> {
        Some(short_type_name::<Arguments>().to_owned())
    }

    fn takes_arguments(&self) -> bool {
        true
    }
}

/// Stores a game's target under `name` in `world`, creating [`DriverTargets`] if it does not
/// exist yet.
///
/// # Panics
///
/// Panics when the game already registered a target under `name`. A driver built-in under that
/// name is replaced instead, and the replacement is logged.
pub(crate) fn register_driver_target_in_world<Marker>(
    world: &mut World,
    name: String,
    target: impl IntoDriverTarget<Marker>,
) {
    let existing = world
        .get_resource::<DriverTargets>()
        .and_then(|targets| targets.get(&name).map(|_| targets.is_built_in(&name)));
    assert!(
        existing.is_none_or(|built_in| built_in),
        "driver target \"{name}\" is registered twice"
    );
    let details = EntryDetails::new(
        target.description(),
        target.takes(),
        target.takes_arguments(),
    );
    let system = target.into_driver_target_system();
    let system_id: TargetSystemId = world.register_system(system);
    let mut targets = world.get_resource_or_insert_with(DriverTargets::default);
    let replaced_system = targets.insert(name.clone(), system_id);
    targets.set_details(name.clone(), details);
    if let Some(replaced_system) = replaced_system {
        info!("driver target \"{name}\" from the game replaces the built-in target");
        // Already gone only if the game unregistered it itself, which leaves nothing to clean up.
        let _already_unregistered = world.unregister_system(replaced_system);
    }
}

/// Stores a driver built-in target under `name`, unless a target with that name exists already,
/// so the game's own target wins whichever order the two are registered in.
fn register_built_in_target_in_world<Marker>(
    world: &mut World,
    name: &str,
    target: impl IntoDriverTarget<Marker>,
) {
    let present = world
        .get_resource::<DriverTargets>()
        .is_some_and(|targets| targets.get(name).is_some());
    if present {
        return;
    }
    let details = EntryDetails::new(
        target.description(),
        target.takes(),
        target.takes_arguments(),
    )
    .without_takes_hint();
    let system_id: TargetSystemId = world.register_system(target.into_driver_target_system());
    let mut targets = world.get_resource_or_insert_with(DriverTargets::default);
    targets.insert_built_in(name.to_owned(), system_id);
    targets.set_details(name.to_owned(), details);
}

/// Stores the target under `name`, creating [`DriverTargets`] if it does not exist yet.
///
/// # Panics
///
/// Panics when a target is already registered under `name`, unless it is a driver built-in,
/// which the new target replaces.
pub(crate) fn register_driver_target<Marker>(
    app: &mut App,
    name: String,
    target: impl IntoDriverTarget<Marker>,
) {
    register_driver_target_in_world(app.world_mut(), name, target);
}

/// Name of the built-in target that points at an entity by its `Name`.
///
/// A bare string such as `"New Game"` in a position slot means
/// `{"target":"name","name":"New Game"}`. The object form also takes `fraction`, `[fx, fy]` from 0
/// to 1 measured from a UI node's top-left corner, default `[0.5, 0.5]`. It also takes `camera`,
/// the `Name` of the camera that projects an entity without a UI node; without it, the driver picks
/// the camera itself and fails when that is ambiguous. A game that registers its own target under
/// this name replaces the built-in one, and the replacement is logged.
pub const NAME_TARGET: &str = "name";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NameArguments {
    name: String,
    #[serde(default)]
    fraction: Option<[f32; 2]>,
    #[serde(default)]
    camera: Option<String>,
}

fn validate_fraction(fraction: [f32; 2]) -> Result<Vec2, String> {
    let valid = fraction
        .iter()
        .all(|component| component.is_finite() && (0.0..=1.0).contains(component));
    if valid {
        Ok(Vec2::from(fraction))
    } else {
        Err(format!(
            "fraction must be two numbers from 0 to 1, got [{}, {}]",
            fraction[0], fraction[1]
        ))
    }
}

/// The point at `fraction` of a node, in logical pixels. `transform` maps the node's physical
/// pixel space, centered on the node, to the window, so rotation and scale apply.
#[cfg(feature = "ui")]
fn point_in_node(
    transform: bevy::math::Affine2,
    physical_size: Vec2,
    inverse_scale_factor: f32,
    fraction: Vec2,
) -> Vec2 {
    transform.transform_point2((fraction - Vec2::splat(0.5)) * physical_size) * inverse_scale_factor
}

#[cfg(feature = "ui")]
type UiPart = UiItem<'static>;
#[cfg(not(feature = "ui"))]
type UiPart = ();

/// What a UI node's position needs: its transform and size, and the camera it is drawn by.
#[cfg(feature = "ui")]
type UiItem<'a> = (
    Option<(&'a UiGlobalTransform, &'a ComputedNode)>,
    Option<&'a ComputedUiTargetCamera>,
);

/// Where the camera's viewport starts in the window, in logical pixels. Zero without a camera,
/// without a viewport, or before the camera knows its render target.
#[cfg(feature = "ui")]
fn viewport_origin(camera: Option<&Camera>) -> Vec2 {
    camera
        .and_then(Camera::logical_viewport_rect)
        .map_or(Vec2::ZERO, |rectangle| rectangle.min)
}

/// `UiGlobalTransform` is relative to the viewport of the node's camera, so a window position
/// adds that viewport's origin.
#[cfg(feature = "ui")]
fn ui_viewport_origin(target: Option<&ComputedUiTargetCamera>, cameras: &Query<&Camera>) -> Vec2 {
    let camera = target
        .and_then(ComputedUiTargetCamera::get)
        .and_then(|entity| cameras.get(entity).ok());
    viewport_origin(camera)
}

// `ComputedNode::inverse_scale_factor` is 1 / (window scale factor * `UiScale`), so physical
// pixels times it are UI units. Multiplying by `UiScale` again gives logical window pixels.
#[cfg(feature = "ui")]
type UiScaleParam<'w> = Option<Res<'w, bevy::ui::UiScale>>;
#[cfg(not(feature = "ui"))]
type UiScaleParam<'w> = ();

/// `UiScale`, or 1 when the app has no UI plugin and so no UI scaling.
#[cfg(feature = "ui")]
fn ui_scale_value(ui_scale: &UiScaleParam) -> f32 {
    ui_scale.as_ref().map_or(1.0, |scale| scale.0)
}

#[cfg(not(feature = "ui"))]
fn ui_scale_value(_ui_scale: &UiScaleParam) -> f32 {
    1.0
}

/// None when the entity is not a UI node.
#[cfg(feature = "ui")]
fn ui_position(
    ui: UiItem,
    cameras: &Query<&Camera>,
    ui_scale: f32,
    fraction: Vec2,
    name: &str,
) -> Option<Result<Vec2, String>> {
    let (node, target) = ui;
    let (transform, computed) = node?;
    if computed.size.x <= 0.0 || computed.size.y <= 0.0 {
        return Some(Err(format!(
            "{name:?} is not laid out yet or has display none"
        )));
    }
    Some(Ok(point_in_node(
        transform.affine(),
        computed.size,
        computed.inverse_scale_factor * ui_scale,
        fraction,
    ) + ui_viewport_origin(target, cameras)))
}

#[cfg(not(feature = "ui"))]
fn ui_position(
    _ui: (),
    _cameras: &Query<&Camera>,
    _ui_scale: f32,
    _fraction: Vec2,
    _name: &str,
) -> Option<Result<Vec2, String>> {
    None
}

#[cfg(feature = "ui")]
const FRACTION_ONLY_FOR_UI: &str = "fraction only applies to UI nodes";
#[cfg(not(feature = "ui"))]
const FRACTION_ONLY_FOR_UI: &str = "fraction needs the `ui` feature of bevy_input_driver";

type NamedEntityData = (
    Has<Disabled>,
    Option<&'static InheritedVisibility>,
    Option<&'static GlobalTransform>,
    UiPart,
);

/// Every entity, named or not: a path lookup walks unnamed ancestors too, and an unnamed entity
/// has no `Name`.
type NamedEntities<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        Option<&'static Name>,
        Has<Disabled>,
        Option<&'static ChildOf>,
    ),
    Allow<Disabled>,
>;

/// How many matching entities a several-matches message lists before saying "and N more".
const MAXIMUM_LISTED_MATCHES: usize = 5;

/// The one entity with this `Name`. Disabled entities count only when every match is disabled,
/// so the caller can say so.
fn single_entity_named(
    names: &NamedEntities,
    targets: Option<&DriverTargets>,
    name: &str,
) -> Result<Entity, NamedLookupFailure> {
    let parent_of = |entity: Entity| {
        names
            .get(entity)
            .ok()
            .and_then(|(_, _, _, child_of)| child_of.map(ChildOf::parent))
    };
    let name_of = |entity: Entity| {
        names
            .get(entity)
            .ok()
            .and_then(|(_, entity_name, _, _)| entity_name.map(|found| found.as_str().to_owned()))
    };
    let entries: Vec<(Entity, &str)> = names
        .iter()
        .filter_map(|(entity, entity_name, _, _)| entity_name.map(|found| (entity, found.as_str())))
        .collect();
    let is_disabled = |entity: Entity| names.get(entity).is_ok_and(|(_, _, disabled, _)| disabled);
    // The whole-name and path readings are compared across enabled and disabled entities, so a
    // disabled match on one reading and an enabled match on the other still fail as ambiguous.
    // Only then do disabled entities count solely when every match is disabled.
    match find_matches(&entries, &parent_of, &name_of, name) {
        Ok(matches) => {
            let enabled: Vec<Entity> = matches
                .iter()
                .copied()
                .filter(|entity| !is_disabled(*entity))
                .collect();
            match (enabled.as_slice(), matches.first()) {
                ([entity], _) => Ok(*entity),
                ([], Some(first_disabled)) => Ok(*first_disabled),
                (several, _) => Err(NamedLookupFailure::Other(several_matches_message(
                    names,
                    several,
                    name,
                    several.len(),
                ))),
            }
        }
        Err(error) if error.is_not_found() => {
            let hint = if targets.is_some_and(|targets| targets.get(name).is_some()) {
                format!("; to use the target {name:?}, write {{\"target\":{name:?}, ...}}")
            } else {
                String::new()
            };
            Err(NamedLookupFailure::NotFound { error, hint })
        }
        Err(problem) => Err(NamedLookupFailure::Other(problem.to_string())),
    }
}

/// Why [`single_entity_named`] found no usable entity. Nothing found is told apart so a lookup
/// can try visible UI text before it gives up.
enum NamedLookupFailure {
    NotFound {
        error: EntityNameError,
        hint: String,
    },
    Other(String),
}

impl fmt::Display for NamedLookupFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { error, hint } => write!(formatter, "{error}{hint}"),
            Self::Other(message) => formatter.write_str(message),
        }
    }
}

/// The entity with this `Name`; only when nothing has it, the node showing this visible UI text.
#[cfg(feature = "ui")]
fn entity_named_or_text(
    names: &NamedEntities,
    targets: Option<&DriverTargets>,
    texts: &UiTexts,
    name: &str,
) -> Result<Entity, String> {
    let (error, hint) = match single_entity_named(names, targets, name) {
        Ok(entity) => return Ok(entity),
        Err(NamedLookupFailure::NotFound { error, hint }) => (error, hint),
        Err(other) => return Err(other.to_string()),
    };
    if let Some(entity) = texts.find_one(names, name)? {
        return Ok(entity);
    }
    let message = match error {
        EntityNameError::NotFound { .. } | EntityNameError::NotFoundSimilar { .. } => {
            let shown = texts.shown_texts();
            let suggestion = closest(
                name,
                names
                    .iter()
                    .filter_map(|(_, entity_name, _, _)| entity_name.map(Name::as_str))
                    .chain(shown.iter().map(String::as_str)),
            );
            format!(
                "no entity named {name:?} and no UI text {name:?}{} (UI texts now: {})",
                did_you_mean(suggestion),
                quoted_listed_texts(&shown)
            )
        }
        EntityNameError::EmptyPathPart(path_problem) => {
            format!("{path_problem}, and no UI text {name:?} is shown either")
        }
        other => other.to_string(),
    };
    Err(format!("{message}{hint}"))
}

#[cfg(not(feature = "ui"))]
fn entity_named_or_text(
    names: &NamedEntities,
    targets: Option<&DriverTargets>,
    _texts: &UiTexts,
    name: &str,
) -> Result<Entity, String> {
    single_entity_named(names, targets, name).map_err(|failure| failure.to_string())
}

/// What the visible-text lookups read: every `Text` with its spans, and the hierarchy, `Node`s, and
/// button markers that say which node a click on the text should land on. Without the `ui` feature
/// this is `()` and no text is looked at.
#[cfg(feature = "ui")]
#[derive(SystemParam)]
pub(crate) struct UiTexts<'w, 's> {
    texts: Query<
        'w,
        's,
        (Entity, &'static Text, Option<&'static InheritedVisibility>),
        Allow<Disabled>,
    >,
    spans: Query<'w, 's, &'static TextSpan, Allow<Disabled>>,
    children: Query<'w, 's, &'static Children, Allow<Disabled>>,
    parents: Query<'w, 's, &'static ChildOf, Allow<Disabled>>,
    nodes: Query<'w, 's, &'static Node, Allow<Disabled>>,
    disabled: Query<'w, 's, Has<Disabled>, Allow<Disabled>>,
    roles: Query<'w, 's, &'static AccessibilityNode, Allow<Disabled>>,
    hoverable: Query<'w, 's, (), (With<Hovered>, Allow<Disabled>)>,
    legacy_buttons: LegacyInteractionQuery<'w, 's>,
}

// Games that still use the old `Button` have `Interaction` and neither of the newer markers, so it
// stays a way to find a button. The alias keeps the deprecation allowance in one place.
#[cfg(feature = "ui")]
#[allow(deprecated)]
type LegacyInteractionQuery<'w, 's> = Query<'w, 's, (), (With<Interaction>, Allow<Disabled>)>;
#[cfg(not(feature = "ui"))]
pub(crate) type UiTexts<'w, 's> = ();

/// Where a visible-text search ended.
#[cfg(feature = "ui")]
enum TextMatch {
    Missing,
    /// Only hidden texts match; this is the first one.
    Hidden(Entity),
    One(Entity),
    /// Several different nodes to click, sorted by entity.
    Several(Vec<Entity>),
}

#[cfg(feature = "ui")]
impl UiTexts<'_, '_> {
    /// The text of `root` followed by the text of its `TextSpan` descendants, in hierarchy order.
    /// Only the root and spans are walked, so a nested `Text` or a plain child node keeps its
    /// own text out of the parent's.
    fn joined_text(&self, root: Entity, own: &str) -> String {
        let mut joined = own.to_owned();
        let mut pending: Vec<Entity> = vec![root];
        while let Some(entity) = pending.pop() {
            let span = self.spans.get(entity).ok();
            if let Some(span) = span {
                joined.push_str(&span.0);
            }
            if (entity == root || span.is_some())
                && let Ok(children) = self.children.get(entity)
            {
                let list: &[Entity] = children;
                pending.extend(list.iter().rev().copied());
            }
        }
        joined
    }

    /// Hidden by visibility, or inside a node whose `Display` is `None`.
    fn is_hidden(&self, entity: Entity, visibility: Option<&InheritedVisibility>) -> bool {
        if visibility.is_some_and(|visibility| !visibility.get()) {
            return true;
        }
        let mut current = Some(entity);
        while let Some(next) = current {
            if self
                .nodes
                .get(next)
                .is_ok_and(|node| node.display == Display::None)
            {
                return true;
            }
            current = self.parents.get(next).ok().map(ChildOf::parent);
        }
        false
    }

    /// A button: the accessibility role Button (every Bevy button has it), `Hovered`, or the
    /// older `Interaction`.
    fn is_button(&self, entity: Entity) -> bool {
        self.roles
            .get(entity)
            .is_ok_and(|node| node.role() == Role::Button)
            || self.hoverable.contains(entity)
            || self.legacy_buttons.contains(entity)
    }

    /// The nearest ancestor of `text_entity`, itself included, that is a button; else itself. The
    /// walk stops at the first ancestor that is not a UI node.
    fn clickable(&self, text_entity: Entity) -> Entity {
        let mut current = text_entity;
        loop {
            if self.is_button(current) {
                return current;
            }
            match self.parents.get(current) {
                Ok(parent) if self.nodes.contains(parent.parent()) => current = parent.parent(),
                _ => return text_entity,
            }
        }
    }

    fn is_disabled(&self, entity: Entity) -> bool {
        self.disabled.get(entity).unwrap_or(false)
    }

    /// The node a shown text leads to, and whether that node (or the text) is `Disabled`. A
    /// disabled text counts as its own node, so the click fails with the disabled error.
    fn target_of(&self, text_entity: Entity) -> (Entity, bool) {
        if self.is_disabled(text_entity) {
            return (text_entity, true);
        }
        let clickable = self.clickable(text_entity);
        (clickable, self.is_disabled(clickable))
    }

    /// Whether some enabled, shown node has this text. Stops at the first one.
    pub(crate) fn is_shown(&self, wanted: &str) -> bool {
        let wanted = wanted.trim();
        self.texts.iter().any(|(entity, text, visibility)| {
            self.joined_text(entity, &text.0).trim() == wanted
                && !self.is_hidden(entity, visibility)
                && !self.target_of(entity).1
        })
    }

    fn find(&self, wanted: &str) -> TextMatch {
        let wanted = wanted.trim();
        let mut enabled: Vec<Entity> = Vec::new();
        let mut disabled: Vec<Entity> = Vec::new();
        let mut hidden: Option<Entity> = None;
        for (entity, text, visibility) in &self.texts {
            if self.joined_text(entity, &text.0).trim() != wanted {
                continue;
            }
            if self.is_hidden(entity, visibility) {
                hidden.get_or_insert(entity);
            } else {
                let (target, is_disabled) = self.target_of(entity);
                let list = if is_disabled {
                    &mut disabled
                } else {
                    &mut enabled
                };
                if !list.contains(&target) {
                    list.push(target);
                }
            }
        }
        // Like a `Name` lookup, disabled nodes count only when no enabled node matches.
        let mut visible = if enabled.is_empty() {
            disabled
        } else {
            enabled
        };
        visible.sort_by_key(|entity| (entity.index_u32(), entity.generation().to_bits()));
        match (visible.as_slice(), hidden) {
            ([], None) => TextMatch::Missing,
            ([], Some(entity)) => TextMatch::Hidden(entity),
            ([entity], _) => TextMatch::One(*entity),
            _ => TextMatch::Several(visible),
        }
    }

    /// The node to click for this text; `None` when no text matches. Hidden-only and several
    /// matches are errors.
    fn find_one(&self, names: &NamedEntities, wanted: &str) -> Result<Option<Entity>, String> {
        match self.find(wanted) {
            TextMatch::Missing => Ok(None),
            TextMatch::One(entity) => Ok(Some(entity)),
            TextMatch::Hidden(entity) => {
                Err(format!("the UI text {wanted:?} ({entity}) is hidden"))
            }
            TextMatch::Several(entities) => {
                let listed: Vec<String> = entities
                    .iter()
                    .take(MAXIMUM_LISTED_MATCHES)
                    .map(|entity| format!("{entity} ({})", parent_label(names, *entity)))
                    .collect();
                let more = match entities.len().saturating_sub(MAXIMUM_LISTED_MATCHES) {
                    0 => String::new(),
                    hidden => format!(", and {hidden} more"),
                };
                Err(format!(
                    "{} nodes show the UI text {wanted:?}: {}{more}; give one of them a Name and \
                     click that Name",
                    entities.len(),
                    listed.join(", ")
                ))
            }
        }
    }

    /// Every visible text, trimmed, for suggestions.
    fn shown_texts(&self) -> Vec<String> {
        self.texts
            .iter()
            .filter(|(entity, _, visibility)| !self.is_hidden(*entity, *visibility))
            .map(|(entity, text, _)| self.joined_text(entity, &text.0).trim().to_owned())
            .filter(|joined| !joined.is_empty())
            .collect()
    }
}

/// Names each matching entity with its parent, so the script writer can tell them apart. For a
/// name with `/` it shows each match's full named path instead, which is what to write to pick it.
fn several_matches_message(
    names: &NamedEntities,
    matches: &[Entity],
    name: &str,
    count: usize,
) -> String {
    let parent_of = |entity: Entity| {
        names
            .get(entity)
            .ok()
            .and_then(|(_, _, _, child_of)| child_of.map(ChildOf::parent))
    };
    let name_of = |entity: Entity| {
        names
            .get(entity)
            .ok()
            .and_then(|(_, entity_name, _, _)| entity_name.map(|found| found.as_str().to_owned()))
    };
    let listed: Vec<String> = matches
        .iter()
        .take(MAXIMUM_LISTED_MATCHES)
        .map(|entity| {
            let label = if name.contains('/') {
                named_path(*entity, &parent_of, &name_of)
            } else {
                parent_label(names, *entity)
            };
            format!("{entity} ({label})")
        })
        .collect();
    let hidden = count.saturating_sub(MAXIMUM_LISTED_MATCHES);
    let more = if hidden > 0 {
        format!(", and {hidden} more")
    } else {
        String::new()
    };
    let advice = match unique_path_hint(matches, name, &parent_of, &name_of) {
        Some(path) => format!("write a path such as {path:?}, or give each a unique Name"),
        None => "give each a unique Name".to_owned(),
    };
    format!(
        "{count} entities named {name:?}: {}{more}; {advice}",
        listed.join(", ")
    )
}

/// The named path of the first match that picks only that match, if one is longer than `name`.
fn unique_path_hint(
    matches: &[Entity],
    name: &str,
    parent_of: &dyn Fn(Entity) -> Option<Entity>,
    name_of: &dyn Fn(Entity) -> Option<String>,
) -> Option<String> {
    let paths: Vec<Vec<String>> = matches
        .iter()
        .map(|entity| {
            let mut parts: Vec<String> = name_of(*entity).into_iter().collect();
            let mut current = *entity;
            while let Some(parent) = parent_of(current) {
                parts.extend(name_of(parent));
                current = parent;
            }
            parts.reverse();
            parts
        })
        .collect();
    paths.iter().find_map(|candidate| {
        let text = candidate.join("/");
        let readable = candidate.len() > 1 && candidate.iter().all(|part| !part.contains('/'));
        let picks_one = paths
            .iter()
            .filter(|other| is_ordered_subsequence(candidate, other))
            .count()
            == 1;
        (readable && text != name && picks_one).then_some(text)
    })
}

/// True when `wanted` ends with the same leaf as `path` and its other parts appear in `path` in
/// order, the way a name path matches an entity's named ancestors.
fn is_ordered_subsequence(wanted: &[String], path: &[String]) -> bool {
    if wanted.last() != path.last() {
        return false;
    }
    let mut remaining = path[..path.len().saturating_sub(1)].iter();
    wanted[..wanted.len().saturating_sub(1)]
        .iter()
        .all(|part| remaining.any(|candidate| candidate == part))
}

/// `under Inventory` for a named parent, `under 7v0` for an unnamed one, else `no parent`.
fn parent_label(names: &NamedEntities, entity: Entity) -> String {
    let Ok((_, _, _, child_of)) = names.get(entity) else {
        return "no parent".to_owned();
    };
    let Some(child_of) = child_of else {
        return "no parent".to_owned();
    };
    let parent = child_of.parent();
    names.get(parent).map_or_else(
        |_| format!("under {parent}"),
        |(_, parent_name, _, _)| {
            parent_name.map_or_else(
                || format!("under {parent}"),
                |found| format!("under {found}"),
            )
        },
    )
}

/// `[x, y, width, height]` in logical pixels of the axis-aligned box around a node's four
/// transformed corners.
#[cfg(feature = "ui")]
fn node_rectangle(
    transform: bevy::math::Affine2,
    physical_size: Vec2,
    inverse_scale_factor: f32,
) -> [f32; 4] {
    let corners = [
        Vec2::new(0.0, 0.0),
        Vec2::new(1.0, 0.0),
        Vec2::new(1.0, 1.0),
        Vec2::new(0.0, 1.0),
    ]
    .map(|fraction| point_in_node(transform, physical_size, inverse_scale_factor, fraction));
    let minimum = corners[1..]
        .iter()
        .fold(corners[0], |lowest, corner| lowest.min(*corner));
    let maximum = corners[1..]
        .iter()
        .fold(corners[0], |highest, corner| highest.max(*corner));
    let size = maximum - minimum;
    [minimum.x, minimum.y, size.x, size.y]
}

/// None when the entity is not a UI node.
#[cfg(feature = "ui")]
fn ui_rectangle(
    ui: UiItem,
    cameras: &Query<&Camera>,
    ui_scale: f32,
    name: &str,
) -> Option<Result<[f32; 4], String>> {
    let (node, target) = ui;
    let (transform, computed) = node?;
    if computed.size.x <= 0.0 || computed.size.y <= 0.0 {
        return Some(Err(format!(
            "{name:?} is not laid out yet or has display none"
        )));
    }
    let [x, y, width, height] = node_rectangle(
        transform.affine(),
        computed.size,
        computed.inverse_scale_factor * ui_scale,
    );
    let origin = ui_viewport_origin(target, cameras);
    Some(Ok([x + origin.x, y + origin.y, width, height]))
}

#[cfg(not(feature = "ui"))]
fn ui_rectangle(
    _ui: (),
    _cameras: &Query<&Camera>,
    _ui_scale: f32,
    _name: &str,
) -> Option<Result<[f32; 4], String>> {
    None
}

#[cfg(feature = "ui")]
const UI_FEATURE_NOTE: &str = "";
#[cfg(not(feature = "ui"))]
const UI_FEATURE_NOTE: &str =
    " (the `ui` feature of bevy_input_driver is off, so no entity counts as a UI node)";

/// What [`region_rectangle`] reads from each named entity, disabled ones included.
type RegionEntities<'w, 's> =
    Query<'w, 's, (Has<Disabled>, Option<&'static InheritedVisibility>, UiPart), Allow<Disabled>>;

/// The built-in region lookup: the logical rectangle of the one UI node the selector names.
fn region_rectangle(
    In(selector): In<NodeSelector>,
    names: NamedEntities,
    entities: RegionEntities,
    targets: Option<Res<DriverTargets>>,
    texts: UiTexts,
    ui_scale: UiScaleParam,
    cameras: Query<&Camera>,
) -> Result<[f32; 4], String> {
    let (entity, name, subject) = match &selector {
        NodeSelector::Name(name) => {
            if name.is_empty() {
                return Err("a Name region needs a non-empty name".to_owned());
            }
            let entity = entity_named_or_text(&names, targets.as_deref(), &texts, name)?;
            (entity, name, format!("the entity named {name:?}"))
        }
        #[cfg(feature = "ui")]
        NodeSelector::Text(text) => {
            if text.trim().is_empty() {
                return Err("a ui_text region needs non-empty text".to_owned());
            }
            let entity = entity_with_text(&names, &texts, text)?;
            (entity, text, format!("the UI text {text:?}"))
        }
    };
    let (is_disabled, visibility, ui) = entities
        .get(entity)
        .map_err(|_| format!("{subject} ({entity}) disappeared while looking it up"))?;
    if is_disabled {
        return Err(format!("{subject} ({entity}) is disabled"));
    }
    if visibility.is_some_and(|visibility| !visibility.get()) {
        return Err(format!("{subject} ({entity}) is hidden"));
    }
    ui_rectangle(ui, &cameras, ui_scale_value(&ui_scale), name).unwrap_or_else(|| {
        Err(format!(
            "{REGION_NEEDS_RECTANGLE}; {name:?} ({entity}) is not a UI node{UI_FEATURE_NOTE}"
        ))
    })
}

/// The node to click for this visible UI text; an error when none, several, or only hidden ones.
#[cfg(feature = "ui")]
fn entity_with_text(
    names: &NamedEntities,
    texts: &UiTexts,
    wanted: &str,
) -> Result<Entity, String> {
    if let Some(entity) = texts.find_one(names, wanted)? {
        return Ok(entity);
    }
    let shown = texts.shown_texts();
    let suggestion = closest(wanted, shown.iter().map(String::as_str));
    Err(format!(
        "no UI text {wanted:?}{} (UI texts now: {})",
        did_you_mean(suggestion),
        quoted_listed_texts(&shown)
    ))
}

/// The visible texts quoted, sorted, and cut for a one-line not-found message.
#[cfg(feature = "ui")]
fn quoted_listed_texts(shown: &[String]) -> String {
    crate::entity_names::listed_names_text(
        shown
            .iter()
            .map(|text| format!("{:?}", crate::entity_names::shortened_for_list(text)))
            .collect(),
    )
}

/// The furthest apart, in logical window pixels, that two cameras' projections of one point can be
/// and still count as the same point.
const SAME_POINT_TOLERANCE: f32 = 0.5;

/// What the camera choice reads from each camera, inactive ones included.
type CameraData = (
    Entity,
    &'static Camera,
    &'static GlobalTransform,
    &'static RenderTarget,
    Option<&'static Name>,
    Option<&'static RenderLayers>,
);

/// An active camera that renders to the primary window.
struct WindowCamera<'a> {
    entity: Entity,
    camera: &'a Camera,
    transform: &'a GlobalTransform,
    name: Option<&'a str>,
    layers: &'a RenderLayers,
}

impl WindowCamera<'_> {
    /// The camera's `Name` in quotes, or its entity when it has none.
    fn label(&self) -> String {
        self.name
            .map_or_else(|| self.entity.to_string(), |name| format!("{name:?}"))
    }

    /// Where `world_position` is in the window, in logical pixels. `subject` names what is placed.
    fn project(&self, subject: &str, world_position: Vec3) -> Result<Vec2, String> {
        // `world_to_viewport` is relative to the camera's viewport, so add its origin.
        self.camera
            .world_to_viewport(self.transform, world_position)
            .map(|position| {
                position
                    + self
                        .camera
                        .logical_viewport_rect()
                        .map_or(Vec2::ZERO, |rectangle| rectangle.min)
            })
            .map_err(|problem| format!("cannot project {subject:?} to the window: {problem}"))
    }
}

fn renders_to_primary_window(target: &RenderTarget, primary_window: Entity) -> bool {
    match target {
        RenderTarget::Window(WindowRef::Primary) => true,
        RenderTarget::Window(WindowRef::Entity(window)) => *window == primary_window,
        _ => false,
    }
}

/// Drops each UI-only camera that is drawn above every other camera in `cameras`: an overlay that
/// shows no world content. A UI-only camera at or below another camera's order stays.
fn drop_overlay_cameras(cameras: &mut Vec<WindowCamera>, marks: &UiCameraMarks) {
    let orders: Vec<isize> = cameras
        .iter()
        .map(|candidate| candidate.camera.order)
        .collect();
    let mut position = 0;
    cameras.retain(|candidate| {
        let own_position = position;
        position += 1;
        let above_all_others = orders.len() > 1
            && orders
                .iter()
                .enumerate()
                .all(|(other, order)| other == own_position || *order < candidate.camera.order);
        !(above_all_others && is_ui_only_camera(marks, candidate.entity))
    });
}

/// Which cameras the game uses only for UI: the one marked `IsDefaultUiCamera` and any that a
/// `UiTargetCamera` names.
#[cfg(feature = "ui")]
#[derive(SystemParam)]
struct UiCameraMarks<'w, 's> {
    default_cameras: Query<'w, 's, Entity, With<IsDefaultUiCamera>>,
    targets: Query<'w, 's, &'static UiTargetCamera>,
}
#[cfg(not(feature = "ui"))]
type UiCameraMarks<'w, 's> = ();

#[cfg(feature = "ui")]
fn is_ui_only_camera(marks: &UiCameraMarks, camera: Entity) -> bool {
    marks.default_cameras.contains(camera)
        || marks.targets.iter().any(|target| target.entity() == camera)
}

#[cfg(not(feature = "ui"))]
fn is_ui_only_camera(_marks: &UiCameraMarks, _camera: Entity) -> bool {
    false
}

/// Where a world entity at `world_position` is in the window, in logical pixels.
///
/// With `wanted`, only the active camera with that `Name` that renders to the primary window is
/// used. Otherwise the cameras are narrowed in this order: those whose render layers meet
/// `entity_layers` (an error when none do), then those not used only for UI as an overlay (see
/// [`drop_overlay_cameras`]). Cameras are ordered by `Camera::order`, then by entity. Cameras that
/// cannot project the point are ignored while another can. When the rest all project the point to
/// the same place, the first gives it; otherwise the choice is ambiguous and the error says so.
fn camera_position(
    lookup: &ScreenLookup,
    primary_window: Entity,
    subject: &str,
    world_position: Vec3,
    entity_layers: &RenderLayers,
    wanted: Option<&str>,
) -> Result<Vec2, String> {
    let mut rendering: Vec<WindowCamera> = lookup
        .cameras
        .iter()
        .filter(|(_, camera, _, target, _, _)| {
            camera.is_active && renders_to_primary_window(target, primary_window)
        })
        .map(
            |(entity, camera, transform, _, name, layers)| WindowCamera {
                entity,
                camera,
                transform,
                name: name.map(Name::as_str),
                layers: layers.unwrap_or_default(),
            },
        )
        .collect();
    rendering.sort_by_key(|candidate| (candidate.camera.order, entity_sort_key(candidate.entity)));
    match wanted {
        Some(wanted) => {
            rendering.retain(|candidate| candidate.name == Some(wanted));
            if rendering.is_empty() {
                return Err(unusable_camera_message(
                    lookup,
                    primary_window,
                    subject,
                    wanted,
                ));
            }
        }
        None => {
            if rendering.is_empty() {
                return Err(format!(
                    "{subject:?} has no UI node, and no active camera renders to the primary \
                     window to project it"
                ));
            }
            let all_cameras = std::mem::take(&mut rendering);
            let (drawing, others): (Vec<_>, Vec<_>) = all_cameras
                .into_iter()
                .partition(|candidate| candidate.layers.intersects(entity_layers));
            if drawing.is_empty() {
                return Err(no_layer_match_message(subject, entity_layers, &others));
            }
            rendering = drawing;
            drop_overlay_cameras(&mut rendering, &lookup.ui_cameras);
        }
    }
    let mut placed = Vec::new();
    let mut problems = Vec::new();
    for candidate in &rendering {
        match candidate.project(subject, world_position) {
            Ok(point) => placed.push((candidate, point)),
            Err(problem) => problems.push(problem),
        }
    }
    let points: Vec<Vec2> = placed.iter().map(|(_, point)| *point).collect();
    match placed.first() {
        None => Err(problems.join("; ")),
        Some((_, first)) if all_within_tolerance(&points) => Ok(*first),
        Some(_) => {
            let cameras: Vec<&WindowCamera> =
                placed.iter().map(|(candidate, _)| *candidate).collect();
            Err(match wanted {
                Some(wanted) => format!(
                    "{} active cameras are named {wanted:?}; rename one so camera={wanted:?} \
                     picks one",
                    cameras.len()
                ),
                None => ambiguous_cameras_message(subject, &cameras),
            })
        }
    }
}

/// The error for a world entity whose render layers no active window camera draws.
fn no_layer_match_message(
    subject: &str,
    entity_layers: &RenderLayers,
    cameras: &[WindowCamera],
) -> String {
    let advice = match cameras.iter().find_map(|candidate| candidate.name) {
        Some(camera_name) => format!("pick one with camera={camera_name:?}"),
        None => "give a camera a Name and pick it with camera=\"...\"".to_owned(),
    };
    format!(
        "{subject:?} has no UI node and is on render layers {entity_layers:?}, but none of the {} \
         active cameras that render to the primary window draws them; {advice}",
        cameras.len()
    )
}

fn entity_sort_key(entity: Entity) -> (u32, u32) {
    (entity.index_u32(), entity.generation().to_bits())
}

fn all_within_tolerance(points: &[Vec2]) -> bool {
    points.iter().all(|point| {
        points
            .iter()
            .all(|other| point.distance(*other) <= SAME_POINT_TOLERANCE)
    })
}

/// The error for a world entity that several cameras project to different places.
fn ambiguous_cameras_message(subject: &str, cameras: &[&WindowCamera]) -> String {
    let listed: Vec<String> = cameras.iter().map(|candidate| candidate.label()).collect();
    let advice = match cameras.iter().find_map(|candidate| candidate.name) {
        Some(camera_name) => format!("pick one with camera={camera_name:?}"),
        None => "give a camera a Name and pick it with camera=\"...\"".to_owned(),
    };
    format!(
        "{subject:?} has no UI node, and {} active cameras render to the primary window ({}), so \
         its screen position is ambiguous; {advice}",
        cameras.len(),
        listed.join(", ")
    )
}

/// Why `camera=wanted` names no active camera that renders to the primary window.
fn unusable_camera_message(
    lookup: &ScreenLookup,
    primary_window: Entity,
    subject: &str,
    wanted: &str,
) -> String {
    let mut known_names = BTreeSet::new();
    let mut named_active = false;
    let mut named_on_primary_window = false;
    for (_, camera, _, target, name, _) in &lookup.cameras {
        let Some(name) = name else { continue };
        known_names.insert(name.as_str());
        if name.as_str() == wanted {
            named_active |= camera.is_active;
            named_on_primary_window |= renders_to_primary_window(target, primary_window);
        }
    }
    if !known_names.contains(wanted) {
        let suggestion = closest(wanted, known_names.iter().copied());
        let hidden = known_names.len().saturating_sub(MAXIMUM_LISTED_MATCHES);
        let mut listed: Vec<String> = known_names
            .iter()
            .take(MAXIMUM_LISTED_MATCHES)
            .map(|known| format!("{known:?}"))
            .collect();
        if hidden > 0 {
            listed.push(format!("and {hidden} more"));
        }
        let listed = if listed.is_empty() {
            "none".to_owned()
        } else {
            listed.join(", ")
        };
        return format!(
            "no camera named {wanted:?}{} (cameras with a Name now: {listed})",
            did_you_mean(suggestion)
        );
    }
    if named_on_primary_window && !named_active {
        format!(
            "camera {wanted:?} is not active, so it cannot place {subject:?}; activate it or \
             pick another camera"
        )
    } else {
        format!(
            "camera {wanted:?} does not render to the primary window, so it cannot place \
             {subject:?}; pick a camera that does"
        )
    }
}

/// The built-in target `name`: where the one entity with `Name` `name` is on screen, in logical
/// window pixels.
fn name_target(
    In(arguments): In<NameArguments>,
    names: NamedEntities,
    screen: ScreenLookup,
    targets: Option<Res<DriverTargets>>,
    texts: UiTexts,
) -> Result<Vec2> {
    let name = arguments.name.as_str();
    if name.is_empty() {
        return Err("a Name target needs a non-empty name".into());
    }
    let fraction = arguments.fraction.map(validate_fraction).transpose()?;
    if arguments.camera.as_deref().is_some_and(str::is_empty) {
        return Err("a Name target's camera needs a non-empty camera name".into());
    }
    let entity = entity_named_or_text(&names, targets.as_deref(), &texts, name)?;
    screen.position(
        entity,
        name,
        &format!("the entity named {name:?}"),
        fraction,
        arguments.camera.as_deref(),
    )
}

/// Everything needed to turn an entity into a logical window position.
#[derive(SystemParam)]
struct ScreenLookup<'w, 's> {
    entities: Query<'w, 's, NamedEntityData, Allow<Disabled>>,
    cameras: Query<'w, 's, CameraData>,
    ui_cameras: UiCameraMarks<'w, 's>,
    entity_layers: Query<'w, 's, Option<&'static RenderLayers>>,
    primary_window: Query<'w, 's, Entity, With<PrimaryWindow>>,
    ui_scale: UiScaleParam<'w>,
    viewport_cameras: Query<'w, 's, &'static Camera>,
}

impl ScreenLookup<'_, '_> {
    /// Where `entity` is on screen. `subject` says what was looked up, for messages. A UI node
    /// gives the point at `fraction` (its center by default); anything else is projected through
    /// a camera that renders to the primary window: `camera` names it, and without it the driver
    /// chooses (see [`camera_position`]). A UI node refuses `camera`, as a world entity refuses
    /// `fraction`.
    fn position(
        &self,
        entity: Entity,
        name: &str,
        subject: &str,
        fraction: Option<Vec2>,
        camera: Option<&str>,
    ) -> Result<Vec2> {
        let (is_disabled, visibility, global_transform, ui) = self
            .entities
            .get(entity)
            .map_err(|_| format!("{subject} ({entity}) disappeared while looking it up"))?;
        if is_disabled {
            return Err(format!("{subject} ({entity}) is disabled").into());
        }
        if visibility.is_some_and(|visibility| !visibility.get()) {
            return Err(format!("{subject} ({entity}) is hidden").into());
        }
        let fraction_or_center = fraction.unwrap_or(Vec2::splat(0.5));
        if let Some(position) = ui_position(
            ui,
            &self.viewport_cameras,
            ui_scale_value(&self.ui_scale),
            fraction_or_center,
            name,
        ) {
            if let Some(camera) = camera {
                return Err(format!(
                    "camera only applies to entities without a UI node: {name:?} ({entity}) is a \
                     UI node, so remove camera={camera:?}"
                )
                .into());
            }
            return Ok(position?);
        }
        if fraction.is_some() {
            return Err(
                format!("{FRACTION_ONLY_FOR_UI}: {name:?} ({entity}) is not a UI node").into(),
            );
        }
        let global_transform = global_transform.ok_or_else(|| {
            format!("{subject} ({entity}) has neither a UI node nor a GlobalTransform")
        })?;
        let primary_window = self
            .primary_window
            .single()
            .map_err(|_| format!("no single primary window to place {name:?} on"))?;
        let layers = self
            .entity_layers
            .get(entity)
            .map_err(|_| format!("{subject} ({entity}) disappeared while looking it up"))?
            .unwrap_or_default();
        Ok(camera_position(
            self,
            primary_window,
            name,
            global_transform.translation(),
            layers,
            camera,
        )?)
    }
}

/// Name of the built-in target that points at a node by the visible text on it.
///
/// `{"target":"ui_text","text":"New Game"}` clicks the center of the nearest button (a node with the
/// accessibility role Button, `Hovered`, or the older `Interaction`) around the text, or the text node itself when it has no such ancestor. The
/// text of a `Text` is its own text joined with the text of its `TextSpan` descendants. It matches
/// exactly and case-sensitively, after spaces are trimmed at both ends, and hidden nodes are
/// skipped. Needs the `ui` feature.
#[cfg(feature = "ui")]
pub const UI_TEXT_TARGET: &str = "ui_text";

#[cfg(feature = "ui")]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UiTextArguments {
    text: String,
}

/// The built-in target `ui_text`: where the node showing this visible text is on screen.
#[cfg(feature = "ui")]
fn ui_text_target(
    In(arguments): In<UiTextArguments>,
    names: NamedEntities,
    screen: ScreenLookup,
    texts: UiTexts,
) -> Result<Vec2> {
    let wanted = arguments.text.as_str();
    if wanted.trim().is_empty() {
        return Err("a ui_text target needs non-empty text".into());
    }
    let entity = entity_with_text(&names, &texts, wanted)?;
    screen.position(
        entity,
        wanted,
        &format!("the UI text {wanted:?}"),
        None,
        None,
    )
}

/// Creates [`DriverTargets`] when no target was registered before the plugin was added, and adds
/// the built-in [`NAME_TARGET`]. A game target under that name replaces the built-in, and the
/// replacement is logged, whether the game registers it before or after this plugin is added.
pub struct DriverTargetsPlugin;

impl Plugin for DriverTargetsPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<DriverTargets>();
        register_built_in_target_in_world(
            app.world_mut(),
            NAME_TARGET,
            name_target.described(
                "Where the entity with this Name is on screen. Arguments: name, and an optional \
                 fraction [x, y] from 0 to 1 inside a UI node. When no Name matches, a visible UI \
                 text with the same string counts",
            ),
        );
        #[cfg(feature = "ui")]
        register_built_in_target_in_world(
            app.world_mut(),
            UI_TEXT_TARGET,
            ui_text_target.described(
                "Where the button or node showing this visible UI text is on screen. Arguments: \
                 text (exact, case-sensitive)",
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use bevy::{
        camera::{ComputedCameraValues, RenderTargetInfo},
        input::{
            gestures::{DoubleTapGesture, PanGesture, PinchGesture, RotationGesture},
            keyboard::KeyboardInput,
            mouse::{MouseButtonInput, MouseMotion, MouseWheel},
            touch::TouchInput,
        },
        window::{CursorMoved, PrimaryWindow, WindowEvent},
    };

    use super::*;
    use crate::{
        commands::parse_command_text, executor::execute_driver_steps,
        gamepad_injection::DriverGamepadPlugin, injection::DriverWindowEventPlugin,
        plugin::DriverSettings, real_input::RealInputBlocking,
    };

    #[derive(serde::Deserialize)]
    struct Cell {
        column: f32,
        row: f32,
    }

    fn cell_position(In(cell): In<Cell>) -> Vec2 {
        Vec2::new(cell.column * 10.0, cell.row * 10.0)
    }

    fn always_fails() -> Result<Vec2> {
        Err("the board is not shown".into())
    }

    fn board_origin() -> Vec2 {
        Vec2::new(5.0, 6.0)
    }

    /// Every cursor move seen, kept because messages expire after two frames.
    #[derive(Resource, Default)]
    struct RecordedCursorPositions(Vec<Vec2>);

    fn record_cursor_positions(
        mut cursor_moves: MessageReader<CursorMoved>,
        mut recorded: ResMut<RecordedCursorPositions>,
    ) {
        recorded
            .0
            .extend(cursor_moves.read().map(|moved| moved.position));
    }

    fn driver_app() -> App {
        let mut app = App::new();
        app.add_message::<CursorMoved>()
            .add_message::<MouseMotion>()
            .add_message::<KeyboardInput>()
            .add_message::<MouseButtonInput>()
            .add_message::<MouseWheel>()
            .add_message::<TouchInput>()
            .add_message::<PinchGesture>()
            .add_message::<RotationGesture>()
            .add_message::<PanGesture>()
            .add_message::<DoubleTapGesture>()
            .add_message::<WindowEvent>()
            .add_plugins((DriverGamepadPlugin, DriverWindowEventPlugin))
            .insert_resource(DriverSettings {
                port: None,
                script_path: None,
                update_window_cursor_position: false,
                off_screen_for_scripts: false,
                allow_failed_pipelines: false,
            })
            .init_resource::<DriverQueue>()
            .init_resource::<DriverStatus>()
            .init_resource::<RealInputBlocking>()
            .init_resource::<RecordedCursorPositions>()
            .add_systems(
                Update,
                (execute_driver_steps, record_cursor_positions).chain(),
            );
        app.world_mut().spawn((Window::default(), PrimaryWindow));
        register_driver_target(&mut app, "cell".to_owned(), cell_position);
        register_driver_target(&mut app, "broken".to_owned(), always_fails);
        app
    }

    fn run_script(app: &mut App, lines: &[&str]) {
        let commands: Vec<DriverCommand> = lines
            .iter()
            .map(|line| parse_command_text(line).expect("command should parse"))
            .collect();
        app.world_mut()
            .resource_mut::<DriverQueue>()
            .enqueue_commands(&commands);
        for _ in 0..60 {
            app.update();
        }
    }

    fn cursor_positions(app: &App) -> Vec<Vec2> {
        app.world().resource::<RecordedCursorPositions>().0.clone()
    }

    #[test]
    fn registering_and_looking_up_targets() {
        let mut app = App::new();
        register_driver_target(&mut app, "cell".to_owned(), cell_position);
        assert!(
            app.world()
                .resource::<DriverTargets>()
                .get("cell")
                .is_some()
        );
        assert_eq!(app.world().resource::<DriverTargets>().get("other"), None);
        assert_eq!(
            app.world().resource::<DriverTargets>().names(),
            vec!["cell".to_owned()]
        );
    }

    #[test]
    #[should_panic(expected = "driver target \"cell\" is registered twice")]
    fn registering_a_game_target_twice_panics() {
        let mut app = App::new();
        register_driver_target(&mut app, "cell".to_owned(), cell_position);
        register_driver_target(&mut app, "cell".to_owned(), always_fails);
    }

    #[test]
    fn a_game_target_replaces_a_built_in_registered_first() {
        let mut world = World::new();
        register_built_in_target_in_world(&mut world, "cell", cell_position);
        let built_in = world.resource::<DriverTargets>().get("cell");
        register_driver_target_in_world(&mut world, "cell".to_owned(), always_fails);
        let game = world.resource::<DriverTargets>().get("cell");
        assert_ne!(built_in, game);
        assert!(
            world
                .run_system_with::<In<Value>, Result<Vec2, String>>(
                    game.expect("the game target was registered"),
                    Value::Null
                )
                .is_ok_and(|result| result.is_err())
        );
    }

    #[test]
    fn a_built_in_registered_after_a_game_target_is_skipped() {
        let mut world = World::new();
        register_driver_target_in_world(&mut world, "cell".to_owned(), always_fails);
        let game = world.resource::<DriverTargets>().get("cell");
        register_built_in_target_in_world(&mut world, "cell", cell_position);
        assert_eq!(world.resource::<DriverTargets>().get("cell"), game);
    }

    #[test]
    fn a_click_moves_the_cursor_to_the_target_position() {
        let mut app = driver_app();
        run_script(
            &mut app,
            &[r#"{"command":"click","at":{"target":"cell","column":3,"row":5}}"#],
        );
        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.cursor_position, Some([30.0, 50.0]));
        assert_eq!(status.targets_failed, 0);
        assert!(status.errors.is_empty());
    }

    #[test]
    fn a_drag_starts_and_ends_at_its_target_positions() {
        let mut app = driver_app();
        run_script(
            &mut app,
            &[
                r#"{"command":"drag","from":{"target":"cell","column":1,"row":1},"to":{"target":"cell","column":4,"row":2},"frames":2}"#,
            ],
        );
        let positions = cursor_positions(&app);
        assert_eq!(positions.first(), Some(&Vec2::new(10.0, 10.0)));
        assert_eq!(positions.last(), Some(&Vec2::new(40.0, 20.0)));
        assert_eq!(app.world().resource::<DriverStatus>().targets_failed, 0);
    }

    #[test]
    fn an_unregistered_name_and_an_erroring_system_fail_without_input() {
        let mut app = driver_app();
        run_script(
            &mut app,
            &[
                r#"{"command":"click","at":{"target":"nowhere"}}"#,
                r#"{"command":"touch_drag","from":[0,0],"to":{"target":"broken"}}"#,
                r#"{"command":"mouse_move","x":3,"y":4}"#,
            ],
        );
        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.targets_failed, 2);
        assert_eq!(status.errors.len(), 2);
        assert!(
            status.errors[0].starts_with("click: no target named \"nowhere\""),
            "{:?}",
            status.errors
        );
        assert_eq!(
            status.errors[1],
            "touch_drag: target \"broken\": the board is not shown"
        );
        assert_eq!(status.cursor_position, Some([3.0, 4.0]));
        assert!(status.held_touches.is_empty());
        assert!(
            app.world()
                .resource::<Messages<MouseButtonInput>>()
                .is_empty()
        );
        assert!(app.world().resource::<Messages<TouchInput>>().is_empty());
    }

    fn entity_cell(In(arguments): In<Value>) -> Result<Vec2> {
        let bits = arguments
            .get("entity")
            .and_then(Value::as_u64)
            .ok_or("entity must be an ID number")?;
        Ok(Vec2::new(bits as f32, 0.0))
    }

    #[test]
    fn entity_markers_in_target_arguments_are_resolved() {
        let mut app = driver_app();
        register_driver_target(&mut app, "entity_cell".to_owned(), entity_cell);
        let entity = app.world_mut().spawn(Name::new("node")).id();
        let mut arguments = serde_json::Map::new();
        arguments.insert(
            "entity".to_owned(),
            serde_json::json!({"entity_named": "node"}),
        );
        let target = DriverTarget {
            target: "entity_cell".to_owned(),
            arguments,
        };
        let position = resolve_target(app.world_mut(), &target).expect("the name resolves");
        assert_eq!(position, Vec2::new(entity.to_bits() as f32, 0.0));
    }

    fn needs_literal_marker_key(In(arguments): In<Value>) -> Result<Vec2> {
        match arguments.get("entity_named").and_then(Value::as_str) {
            Some("button") => Ok(Vec2::new(1.0, 2.0)),
            other => Err(format!("entity_named was changed to {other:?}").into()),
        }
    }

    #[test]
    fn an_unknown_target_is_reported_before_a_missing_entity_name() {
        let mut world = World::new();
        let mut arguments = serde_json::Map::new();
        arguments.insert(
            "entity".to_owned(),
            serde_json::json!({"entity_named": "missing"}),
        );
        let target = DriverTarget {
            target: "nowhere".to_owned(),
            arguments,
        };
        let problem = resolve_target(&mut world, &target).expect_err("nothing is registered");
        assert!(
            matches!(problem, TargetError::Unknown { .. }),
            "{problem:?}"
        );
    }

    #[test]
    fn a_plain_argument_key_named_entity_named_is_left_alone() {
        let mut app = driver_app();
        register_driver_target(&mut app, "literal".to_owned(), needs_literal_marker_key);
        for arguments in [
            serde_json::json!({"entity_named": "button"}),
            serde_json::json!({"entity_named": "button", "x": 1}),
        ] {
            let Value::Object(arguments) = arguments else {
                unreachable!("the literals above are objects");
            };
            let target = DriverTarget {
                target: "literal".to_owned(),
                arguments,
            };
            assert_eq!(
                resolve_target(app.world_mut(), &target),
                Ok(Vec2::new(1.0, 2.0))
            );
        }
    }

    #[test]
    fn a_very_long_target_failure_message_is_cut() {
        let mut app = driver_app();
        let long_name = "n".repeat(5000);
        let line = format!(r#"{{"command":"click","at":{{"target":"{long_name}"}}}}"#);
        run_script(&mut app, &[line.as_str()]);
        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.targets_failed, 1);
        let message = &status.errors[0];
        assert!(
            message.chars().count() <= 1003,
            "{}",
            message.chars().count()
        );
        assert!(message.ends_with("..."));
    }

    #[test]
    fn a_missing_entity_name_fails_the_target_without_input() {
        let mut app = driver_app();
        register_driver_target(&mut app, "entity_cell".to_owned(), entity_cell);
        run_script(
            &mut app,
            &[
                r#"{"command":"click","at":{"target":"entity_cell","entity":{"entity_named":"missing"}}}"#,
            ],
        );
        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.targets_failed, 1);
        assert_eq!(status.errors.len(), 1);
        assert!(
            status.errors[0]
                .starts_with(r#"click: target "entity_cell": no entity named "missing" ("#),
            "{}",
            status.errors[0]
        );
        assert_eq!(status.cursor_position, None);
    }

    fn target_named(name: &str, arguments: Value) -> DriverTarget {
        let Value::Object(arguments) = arguments else {
            unreachable!("the callers pass objects");
        };
        DriverTarget {
            target: name.to_owned(),
            arguments,
        }
    }

    #[test]
    fn a_target_without_input_works_with_no_arguments() {
        let mut app = driver_app();
        register_driver_target(&mut app, "origin".to_owned(), board_origin);
        let target = target_named("origin", serde_json::json!({}));
        assert_eq!(
            resolve_target(app.world_mut(), &target),
            Ok(Vec2::new(5.0, 6.0))
        );
    }

    #[test]
    fn a_target_without_input_rejects_arguments() {
        let mut app = driver_app();
        register_driver_target(&mut app, "origin".to_owned(), board_origin);
        let target = target_named("origin", serde_json::json!({"column": 1}));
        let problem = resolve_target(app.world_mut(), &target).expect_err("arguments are refused");
        assert_eq!(
            problem,
            TargetError::Failed {
                name: "origin".to_owned(),
                problem: r#"takes no arguments, got {"column":1}"#.to_owned(),
            }
        );
    }

    #[test]
    fn the_final_status_text_names_the_target_once() {
        let mut app = driver_app();
        register_driver_target(&mut app, "origin".to_owned(), board_origin);
        run_script(
            &mut app,
            &[
                r#"{"command":"click","at":{"target":"origin","size":3}}"#,
                r#"{"command":"click","at":{"target":"cell","column":"left","row":1}}"#,
            ],
        );
        let errors = &app.world().resource::<DriverStatus>().errors;
        assert_eq!(
            errors[0],
            r#"click: target "origin" takes no arguments, got {"size":3}"#
        );
        assert!(
            errors[1].starts_with(r#"click: target "cell" has bad arguments: "#),
            "{errors:?}"
        );
    }

    #[test]
    fn unparsable_target_arguments_name_the_target_and_the_serde_message() {
        let mut app = driver_app();
        let target = target_named("cell", serde_json::json!({"column": "left", "row": 1}));
        let TargetError::Failed { problem, .. } =
            resolve_target(app.world_mut(), &target).expect_err("the column is not a number")
        else {
            unreachable!("the target ran and failed");
        };
        assert!(problem.starts_with("has bad arguments: "), "{problem}");
        assert!(problem.contains("invalid type: string"), "{problem}");
    }

    #[test]
    fn a_target_with_missing_parameters_names_itself_instead_of_panicking() {
        fn needs_a_marker(_marker: Single<&Name, With<Window>>) -> Vec2 {
            Vec2::ZERO
        }
        let mut app = driver_app();
        register_driver_target(&mut app, "marker".to_owned(), needs_a_marker);
        let target = target_named("marker", serde_json::json!({}));
        let problem = resolve_target(app.world_mut(), &target).expect_err("no window has a name");
        let TargetError::CannotRun { name, problem } = problem else {
            unreachable!("the system could not run");
        };
        assert_eq!(name, "marker");
        assert!(problem.contains("parameter validation"), "{problem}");
    }

    #[test]
    fn an_unknown_target_close_to_a_registered_one_suggests_it() {
        let mut app = driver_app();
        let target = target_named("cel", serde_json::json!({}));
        let problem = resolve_target(app.world_mut(), &target).expect_err("no such target");
        assert_eq!(
            problem.to_string(),
            "no target named \"cel\"; did you mean \"cell\"? Registered targets: broken, cell"
        );
        let far = target_named("zzzzzz", serde_json::json!({}));
        let message = resolve_target(app.world_mut(), &far)
            .expect_err("no such target")
            .to_string();
        assert!(!message.contains("did you mean"), "{message}");
    }

    #[test]
    fn descriptions_and_input_types_are_stored_with_the_target() {
        let mut world = World::new();
        register_driver_target_in_world(
            &mut world,
            "cell".to_owned(),
            cell_position.described("A cell"),
        );
        register_driver_target_in_world(&mut world, "origin".to_owned(), board_origin);
        let listed = world.resource::<DriverTargets>().listed();
        assert_eq!(listed[0].name, "cell");
        assert_eq!(listed[0].description.as_deref(), Some("A cell"));
        assert_eq!(listed[0].takes.as_deref(), Some("Cell"));
        assert!(listed[0].takes_arguments);
        assert!(!listed[1].takes_arguments);
        assert_eq!(listed[1].description, None);
        assert_eq!(listed[1].takes, None);
    }

    #[test]
    fn a_missing_registry_counts_as_no_target() {
        let mut world = World::new();
        let target = DriverTarget {
            target: "cell".to_owned(),
            arguments: serde_json::Map::new(),
        };
        let problem = resolve_target(&mut world, &target).expect_err("nothing is registered");
        assert!(matches!(problem, TargetError::Unknown { .. }));
        assert!(problem.to_string().contains("add_target"));
    }

    #[test]
    fn a_clear_between_queueing_and_resolving_does_not_resurrect_steps() {
        let mut world = World::new();
        world.init_resource::<DriverStatus>();
        world.init_resource::<DriverQueue>();
        register_driver_target_in_world(&mut world, "cell".to_owned(), cell_position);
        let command =
            parse_command_text(r#"{"command":"click","at":{"target":"cell","column":3,"row":5}}"#)
                .expect("command should parse");

        let generation = world.resource::<DriverQueue>().generation();
        queue_target_resolution(&mut world.commands(), command.clone(), generation);
        world.resource_mut::<DriverQueue>().clear_and_release_all();
        world.flush();
        assert_eq!(world.resource::<DriverQueue>().step_count(), 2);

        let generation = world.resource::<DriverQueue>().generation();
        queue_target_resolution(&mut world.commands(), command, generation);
        world.flush();
        assert_eq!(world.resource::<DriverQueue>().step_count(), 2 + 6);
    }

    #[test]
    fn a_same_frame_group_with_an_unresolvable_target_names_the_step_and_queues_nothing() {
        let mut world = World::new();
        world.init_resource::<DriverStatus>();
        world.init_resource::<DriverQueue>();
        register_driver_target_in_world(&mut world, "cell".to_owned(), cell_position);
        let command = parse_command_text(
            r#"{"command":"same_frame","steps":[
                {"command":"mouse_move","at":{"target":"cell","column":3,"row":5}},
                {"command":"mouse_move","at":{"target":"ghost"}},
                {"command":"mouse_up"}]}"#,
        )
        .expect("command should parse");

        let generation = world.resource::<DriverQueue>().generation();
        queue_target_resolution(&mut world.commands(), command, generation);
        world.flush();

        assert_eq!(world.resource::<DriverQueue>().step_count(), 0);
        let status = world.resource::<DriverStatus>();
        assert_eq!(status.targets_failed, 1);
        assert!(
            status
                .errors
                .iter()
                .all(|error| error.starts_with("same_frame step 2:")),
            "{:?}",
            status.errors
        );
        assert_eq!(status.errors.len(), 1);
    }

    fn name_app() -> App {
        let mut app = driver_app();
        register_driver_target(&mut app, NAME_TARGET.to_owned(), name_target);
        app
    }

    fn name_failure(app: &mut App, arguments: Value) -> String {
        let target = target_named(NAME_TARGET, arguments);
        let TargetError::Failed { problem, .. } =
            resolve_target(app.world_mut(), &target).expect_err("the name target should fail")
        else {
            unreachable!("the name target ran and failed");
        };
        problem
    }

    #[test]
    fn a_bare_string_and_the_object_form_parse_to_the_same_target() {
        let click = |position: &str| {
            parse_command_text(&format!(r#"{{"command":"click","at":{position}}}"#))
                .expect("command should parse")
        };
        let from_string = click(r#""New Game""#);
        let from_object = click(r#"{"target":"name","name":"New Game"}"#);
        assert_eq!(from_string, from_object);
        let DriverCommand::Click {
            at: Some(target), ..
        } = from_string
        else {
            unreachable!("a click with a target");
        };
        assert_eq!(target.target, NAME_TARGET);
        assert_eq!(target.arguments["name"], "New Game");

        let drag = parse_command_text(
            r#"{"command":"drag","from":"square","to":{"target":"name","name":"button","fraction":[0.9,0.5]}}"#,
        )
        .expect("command should parse");
        let DriverCommand::Drag { from, to, .. } = drag else {
            unreachable!("a drag");
        };
        assert!(matches!(from, crate::commands::PointerPosition::Target(_)));
        assert!(matches!(
            to,
            Some(crate::commands::PointerPosition::Target(_))
        ));
    }

    #[test]
    fn fractions_must_be_finite_and_from_zero_to_one() {
        assert_eq!(validate_fraction([0.0, 1.0]), Ok(Vec2::new(0.0, 1.0)));
        for bad in [
            [-0.1, 0.5],
            [0.5, 1.1],
            [f32::NAN, 0.5],
            [0.5, f32::INFINITY],
        ] {
            assert!(validate_fraction(bad).is_err(), "{bad:?}");
        }
        let mut app = name_app();
        let problem = name_failure(
            &mut app,
            serde_json::json!({"name": "anything", "fraction": [1.5, 0.5]}),
        );
        assert!(
            problem.starts_with("fraction must be two numbers"),
            "{problem}"
        );
    }

    #[cfg(feature = "ui")]
    #[test]
    fn a_fraction_picks_a_point_inside_the_node() {
        use bevy::math::Affine2;
        let center = Vec2::new(100.0, 50.0);
        let size = Vec2::new(40.0, 20.0);
        let plain = Affine2::from_translation(center);
        assert_eq!(point_in_node(plain, size, 1.0, Vec2::splat(0.5)), center);
        assert_eq!(
            point_in_node(plain, size, 1.0, Vec2::ZERO),
            Vec2::new(80.0, 40.0)
        );
        assert_eq!(
            point_in_node(plain, size, 1.0, Vec2::new(0.9, 0.5)),
            Vec2::new(116.0, 50.0)
        );
        // A quarter turn sends the node's right edge point (+16, 0) to (0, +16).
        let turned = Affine2::from_angle_translation(std::f32::consts::FRAC_PI_2, center);
        let point = point_in_node(turned, size, 1.0, Vec2::new(0.9, 0.5));
        assert!(point.distance(Vec2::new(100.0, 66.0)) < 0.001, "{point}");
    }

    #[cfg(feature = "ui")]
    #[test]
    fn a_node_with_no_size_is_not_clicked_at_its_corner() {
        let mut app = name_app();
        app.world_mut().spawn((
            Name::new("Unlaid"),
            UiGlobalTransform::from_translation(Vec2::new(10.0, 10.0)),
            ComputedNode::default(),
        ));
        let problem = name_failure(&mut app, serde_json::json!({"name": "Unlaid"}));
        assert_eq!(
            problem,
            r#""Unlaid" is not laid out yet or has display none"#
        );
    }

    #[test]
    fn an_empty_name_and_a_target_name_get_plain_messages() {
        let mut app = name_app();
        let empty = name_failure(&mut app, serde_json::json!({"name": ""}));
        assert_eq!(empty, "a Name target needs a non-empty name");
        let hint = name_failure(&mut app, serde_json::json!({"name": "cell"}));
        assert!(
            hint.ends_with(r#"to use the target "cell", write {"target":"cell", ...}"#),
            "{hint}"
        );
    }

    #[test]
    fn a_disabled_entity_is_ignored_when_an_enabled_one_has_the_name() {
        let mut app = name_app();
        app.world_mut().spawn((Name::new("Twin"), Disabled));
        app.world_mut().spawn((
            Name::new("Twin"),
            GlobalTransform::default(),
            InheritedVisibility::HIDDEN,
        ));
        // The enabled twin is the match, so the failure is its visibility, not a duplicate.
        let problem = name_failure(&mut app, serde_json::json!({"name": "Twin"}));
        assert!(problem.contains("is hidden"), "{problem}");
    }

    #[cfg(feature = "ui")]
    #[test]
    fn a_ui_node_resolves_to_its_logical_center_and_fraction_point() {
        let mut app = name_app();
        // Scale factor 2: 400 by 200 physical pixels centered at (400, 300) physical.
        app.world_mut().spawn((
            Name::new("New Game"),
            UiGlobalTransform::from_translation(Vec2::new(400.0, 300.0)),
            ComputedNode {
                size: Vec2::new(400.0, 200.0),
                inverse_scale_factor: 0.5,
                ..default()
            },
        ));
        let center = target_named(NAME_TARGET, serde_json::json!({"name": "New Game"}));
        assert_eq!(
            resolve_target(app.world_mut(), &center),
            Ok(Vec2::new(200.0, 150.0))
        );
        let corner = target_named(
            NAME_TARGET,
            serde_json::json!({"name": "New Game", "fraction": [0.0, 0.0]}),
        );
        assert_eq!(
            resolve_target(app.world_mut(), &corner),
            Ok(Vec2::new(100.0, 100.0))
        );
    }

    #[test]
    fn a_missing_name_is_reported_in_plain_words() {
        let mut app = name_app();
        let problem = name_failure(&mut app, serde_json::json!({"name": "Nothing"}));
        assert_eq!(without_listing(&problem), not_found("Nothing", ""));
    }

    /// The not-found message, without the list of what exists: with the `ui` feature it also says
    /// that no UI text matched. Compare it with [`without_listing`] applied to the real message.
    fn not_found(name: &str, suggestion: &str) -> String {
        let both = if cfg!(feature = "ui") {
            format!("no entity named {name:?} and no UI text {name:?}")
        } else {
            format!("no entity named {name:?}")
        };
        if suggestion.is_empty() {
            both
        } else {
            format!("{both}; did you mean {suggestion:?}?")
        }
    }

    /// The message cut before the trailing "(UI texts now: ...)" or "(named entities now: ...)".
    fn without_listing(problem: &str) -> &str {
        problem
            .rfind(" (UI texts now: ")
            .or_else(|| problem.rfind(" (named entities now: "))
            .map_or(problem, |cut| &problem[..cut])
    }

    #[test]
    fn several_entities_with_one_name_are_listed() {
        let mut app = name_app();
        let first = app.world_mut().spawn(Name::new("Twin")).id();
        let second = app.world_mut().spawn(Name::new("Twin")).id();
        let problem = name_failure(&mut app, serde_json::json!({"name": "Twin"}));
        assert_eq!(
            problem,
            format!(
                r#"2 entities named "Twin": {first} (no parent), {second} (no parent); give each a unique Name"#
            )
        );
    }

    #[test]
    fn a_match_names_its_parent_by_name_or_by_id() {
        let mut app = name_app();
        let inventory = app.world_mut().spawn(Name::new("Inventory")).id();
        let unnamed = app.world_mut().spawn_empty().id();
        let first = app
            .world_mut()
            .spawn((Name::new("Slot 0"), ChildOf(inventory)))
            .id();
        let second = app
            .world_mut()
            .spawn((Name::new("Slot 0"), ChildOf(unnamed)))
            .id();
        let problem = name_failure(&mut app, serde_json::json!({"name": "Slot 0"}));
        assert_eq!(
            problem,
            format!(
                r#"2 entities named "Slot 0": {first} (under Inventory), {second} (under {unnamed}); write a path such as "Inventory/Slot 0", or give each a unique Name"#
            )
        );
    }

    #[test]
    fn at_most_five_matches_are_listed() {
        let mut app = name_app();
        for _ in 0..7 {
            app.world_mut().spawn(Name::new("Slot"));
        }
        let problem = name_failure(&mut app, serde_json::json!({"name": "Slot"}));
        assert!(
            problem.starts_with(r#"7 entities named "Slot": "#),
            "{problem}"
        );
        assert_eq!(problem.matches("(no parent)").count(), 5, "{problem}");
        assert!(
            problem.ends_with(", and 2 more; give each a unique Name"),
            "{problem}"
        );
    }

    #[test]
    fn a_close_name_is_suggested() {
        let mut app = name_app();
        app.world_mut().spawn(Name::new("Start"));
        app.world_mut().spawn(Name::new("Start"));
        app.world_mut().spawn(Name::new("Options"));
        let problem = name_failure(&mut app, serde_json::json!({"name": "Strat"}));
        assert_eq!(without_listing(&problem), not_found("Strat", "Start"));
    }

    #[test]
    fn a_disabled_whole_name_and_an_enabled_path_match_are_ambiguous() {
        let mut app = name_app();
        app.world_mut().spawn((Name::new("A/B"), Disabled));
        let parent = app.world_mut().spawn(Name::new("A")).id();
        app.world_mut().spawn((Name::new("B"), ChildOf(parent)));
        let problem = name_failure(&mut app, serde_json::json!({"name": "A/B"}));
        assert!(problem.contains("is ambiguous"), "{problem}");
    }

    #[test]
    fn an_enabled_whole_name_and_a_disabled_path_match_are_ambiguous() {
        let mut app = name_app();
        app.world_mut().spawn(Name::new("A/B"));
        let parent = app.world_mut().spawn(Name::new("A")).id();
        app.world_mut()
            .spawn((Name::new("B"), ChildOf(parent), Disabled));
        let problem = name_failure(&mut app, serde_json::json!({"name": "A/B"}));
        assert!(problem.contains("is ambiguous"), "{problem}");
    }

    #[test]
    fn a_path_picks_the_match_inside_the_named_ancestor() {
        let mut app = name_app();
        let inventory = app.world_mut().spawn(Name::new("Inventory")).id();
        let shop = app.world_mut().spawn(Name::new("Shop")).id();
        let grid = app.world_mut().spawn(ChildOf(inventory)).id();
        app.world_mut().spawn((
            Name::new("Slot 0"),
            ChildOf(shop),
            GlobalTransform::default(),
        ));
        app.world_mut().spawn((
            Name::new("Slot 0"),
            ChildOf(grid),
            GlobalTransform::default(),
            InheritedVisibility::HIDDEN,
        ));
        // The hidden failure proves the Inventory slot, not the Shop slot, was picked.
        let problem = name_failure(&mut app, serde_json::json!({"name": "Inventory/Slot 0"}));
        assert!(problem.contains("is hidden"), "{problem}");
    }

    #[test]
    fn several_path_matches_are_listed_with_their_paths() {
        let mut app = name_app();
        let inventory = app.world_mut().spawn(Name::new("Inventory")).id();
        let row = app
            .world_mut()
            .spawn((Name::new("Row"), ChildOf(inventory)))
            .id();
        let first = app
            .world_mut()
            .spawn((Name::new("Slot 0"), ChildOf(inventory)))
            .id();
        let second = app
            .world_mut()
            .spawn((Name::new("Slot 0"), ChildOf(row)))
            .id();
        let problem = name_failure(&mut app, serde_json::json!({"name": "Inventory/Slot 0"}));
        assert_eq!(
            problem,
            format!(
                r#"2 entities named "Inventory/Slot 0": {first} (Inventory/Slot 0), {second} (Inventory/Row/Slot 0); write a path such as "Inventory/Row/Slot 0", or give each a unique Name"#
            )
        );
    }

    #[test]
    fn a_missing_path_part_is_reported_with_a_suggestion() {
        let mut app = name_app();
        let inventory = app.world_mut().spawn(Name::new("Inventory")).id();
        app.world_mut()
            .spawn((Name::new("Slot 0"), ChildOf(inventory)));
        let problem = name_failure(&mut app, serde_json::json!({"name": "Inventory/Slot 9"}));
        assert_eq!(
            problem,
            r#"no entity named "Slot 9" inside "Inventory"; did you mean "Inventory/Slot 0"?"#
        );
    }

    #[test]
    fn no_suggestion_is_made_when_nothing_is_close() {
        let mut app = name_app();
        app.world_mut().spawn(Name::new("Options"));
        let problem = name_failure(&mut app, serde_json::json!({"name": "Zzzzzz"}));
        assert_eq!(without_listing(&problem), not_found("Zzzzzz", ""));
    }

    #[test]
    fn a_disabled_entity_can_be_suggested() {
        let mut app = name_app();
        app.world_mut().spawn((Name::new("Start"), Disabled));
        let problem = name_failure(&mut app, serde_json::json!({"name": "Strat"}));
        assert_eq!(without_listing(&problem), not_found("Strat", "Start"));
    }

    #[test]
    fn hidden_disabled_and_untransformed_entities_are_errors() {
        let mut app = name_app();
        app.world_mut().spawn((
            Name::new("Hidden"),
            GlobalTransform::default(),
            InheritedVisibility::HIDDEN,
        ));
        app.world_mut().spawn((Name::new("Off"), Disabled));
        app.world_mut().spawn(Name::new("Bare"));
        let hidden = name_failure(&mut app, serde_json::json!({"name": "Hidden"}));
        assert!(hidden.contains("is hidden"), "{hidden}");
        let disabled = name_failure(&mut app, serde_json::json!({"name": "Off"}));
        assert!(disabled.contains("is disabled"), "{disabled}");
        let bare = name_failure(&mut app, serde_json::json!({"name": "Bare"}));
        assert!(
            bare.contains("neither a UI node nor a GlobalTransform"),
            "{bare}"
        );
    }

    #[test]
    fn a_fraction_on_an_entity_without_a_ui_node_is_an_error() {
        let mut app = name_app();
        app.world_mut()
            .spawn((Name::new("Rock"), GlobalTransform::default()));
        let problem = name_failure(
            &mut app,
            serde_json::json!({"name": "Rock", "fraction": [0.5, 0.5]}),
        );
        assert!(problem.contains("fraction"), "{problem}");
    }

    fn region_failure(app: &mut App, region: &str) -> String {
        let command = parse_command_text(&format!(
            r#"{{"command":"screenshot","path":"shots/a.png","region":{region}}}"#
        ))
        .expect("command should parse");
        resolve_command(app.world_mut(), command)
            .expect_err("the region has no rectangle")
            .to_string()
    }

    #[cfg(feature = "ui")]
    #[test]
    fn a_name_region_becomes_the_logical_rectangle_of_the_ui_node() {
        let mut app = name_app();
        // Scale factor 2: 400 by 200 physical pixels centered at (400, 300) physical.
        app.world_mut().spawn((
            Name::new("Panel"),
            UiGlobalTransform::from_translation(Vec2::new(400.0, 300.0)),
            ComputedNode {
                size: Vec2::new(400.0, 200.0),
                inverse_scale_factor: 0.5,
                ..default()
            },
        ));
        let command = parse_command_text(
            r#"{"command":"screenshot","path":"a.png","region":"Panel","padding":4}"#,
        )
        .expect("command should parse");
        let resolved = resolve_command(app.world_mut(), command).expect("the node has a rectangle");
        assert_eq!(
            resolved,
            DriverCommand::Screenshot {
                path: "a.png".to_owned(),
                region: Some(RegionSource::Pixels([100.0, 100.0, 200.0, 100.0])),
                padding: 4.0,
            }
        );
    }

    #[cfg(feature = "ui")]
    #[test]
    fn ui_scale_does_not_change_logical_window_pixels() {
        let mut app = name_app();
        app.world_mut().insert_resource(bevy::ui::UiScale(2.0));
        // Window scale factor 2 and UiScale 2: Bevy stores 1 / 4 as the inverse scale factor.
        app.world_mut().spawn((
            Name::new("Panel"),
            UiGlobalTransform::from_translation(Vec2::new(400.0, 300.0)),
            ComputedNode {
                size: Vec2::new(400.0, 200.0),
                inverse_scale_factor: 0.25,
                ..default()
            },
        ));
        let point = target_named(NAME_TARGET, serde_json::json!({"name": "Panel"}));
        assert_eq!(
            resolve_target(app.world_mut(), &point),
            Ok(Vec2::new(200.0, 150.0))
        );
        assert_eq!(
            resolve_region_target(app.world_mut(), &point_target("Panel")),
            Ok([100.0, 100.0, 200.0, 100.0])
        );
    }

    /// A camera at window scale factor 2 whose viewport is the right half of an 800 by 600 logical
    /// window, and a UI node targeting it. The camera's viewport starts at logical (200, 0) in
    /// the window's 400 by 300 logical space.
    #[cfg(feature = "ui")]
    fn spawn_viewport_panel(app: &mut App, viewport: Option<bevy::camera::Viewport>) {
        use bevy::reflect::structs::Struct;
        let camera = app
            .world_mut()
            .spawn(Camera {
                viewport,
                computed: ComputedCameraValues {
                    target_info: Some(RenderTargetInfo {
                        physical_size: UVec2::new(800, 600),
                        scale_factor: 2.0,
                    }),
                    ..default()
                },
                ..default()
            })
            .id();
        // The camera field is private to bevy_ui; reflection is the only way to set it here.
        let mut target = ComputedUiTargetCamera::default();
        target
            .field_mut("camera")
            .expect("bevy_ui renamed ComputedUiTargetCamera's camera field")
            .apply(&Some(camera));
        app.world_mut().spawn((
            Name::new("Panel"),
            UiGlobalTransform::from_translation(Vec2::new(100.0, 50.0)),
            ComputedNode {
                size: Vec2::new(100.0, 40.0),
                inverse_scale_factor: 0.5,
                ..default()
            },
            target,
        ));
    }

    #[cfg(feature = "ui")]
    #[test]
    fn a_ui_node_under_a_viewport_camera_moves_by_the_viewport_origin() {
        let mut app = name_app();
        spawn_viewport_panel(
            &mut app,
            Some(bevy::camera::Viewport {
                physical_position: UVec2::new(400, 0),
                physical_size: UVec2::new(400, 600),
                ..default()
            }),
        );
        // Without the origin the center is (50, 25) and the rectangle starts at (25, 15).
        assert_eq!(
            resolve_target(app.world_mut(), &point_target("Panel")),
            Ok(Vec2::new(250.0, 25.0))
        );
        assert_eq!(
            resolve_region_target(app.world_mut(), &point_target("Panel")),
            Ok([225.0, 15.0, 50.0, 20.0])
        );
    }

    #[cfg(feature = "ui")]
    #[test]
    fn a_ui_node_under_a_camera_without_a_viewport_is_not_moved() {
        let mut app = name_app();
        spawn_viewport_panel(&mut app, None);
        assert_eq!(
            resolve_target(app.world_mut(), &point_target("Panel")),
            Ok(Vec2::new(50.0, 25.0))
        );
        assert_eq!(
            resolve_region_target(app.world_mut(), &point_target("Panel")),
            Ok([25.0, 15.0, 50.0, 20.0])
        );
    }

    #[cfg(feature = "ui")]
    #[test]
    fn the_viewport_origin_is_zero_without_a_camera() {
        assert_eq!(viewport_origin(None), Vec2::ZERO);
    }

    #[cfg(feature = "ui")]
    fn point_target(name: &str) -> DriverTarget {
        target_named(NAME_TARGET, serde_json::json!({ "name": name }))
    }

    #[cfg(feature = "ui")]
    #[test]
    fn a_turned_node_is_boxed_by_its_four_corners() {
        use bevy::math::Affine2;
        let turned =
            Affine2::from_angle_translation(std::f32::consts::FRAC_PI_2, Vec2::new(100.0, 50.0));
        let [x, y, width, height] = node_rectangle(turned, Vec2::new(40.0, 20.0), 1.0);
        for (actual, expected) in [(x, 90.0), (y, 30.0), (width, 20.0), (height, 40.0)] {
            assert!(
                (actual - expected).abs() < 0.001,
                "{actual} is not {expected}"
            );
        }
    }

    #[test]
    fn a_region_that_only_gives_a_point_names_what_it_found() {
        let mut app = name_app();
        app.world_mut()
            .spawn((Name::new("Rock"), GlobalTransform::default()));
        let rock = region_failure(&mut app, r#""Rock""#);
        assert!(
            rock.starts_with(r#"region of "shots/a.png": region needs a UI node or [x, y, width, height]; "Rock" ("#),
            "{rock}"
        );
        let cell = region_failure(&mut app, r#"{"target":"cell","column":3,"row":5}"#);
        assert!(
            cell.contains(r#"target "cell" only gives a point, so use a "#)
                && cell.ends_with("or write the region as [x, y, width, height]"),
            "{cell}"
        );
        let missing = region_failure(&mut app, r#""Nothing""#);
        assert_eq!(
            without_listing(&missing),
            format!(r#"region of "shots/a.png": {}"#, not_found("Nothing", ""))
        );
        let fraction = region_failure(
            &mut app,
            r#"{"target":"name","name":"Rock","fraction":[0,0]}"#,
        );
        assert!(fraction.contains("takes only a name"), "{fraction}");
    }

    #[derive(Resource, Default)]
    struct SideEffectRuns(u32);

    fn counting_target(mut runs: ResMut<SideEffectRuns>) -> Vec2 {
        runs.0 += 1;
        Vec2::ZERO
    }

    #[test]
    fn a_region_target_without_a_rectangle_is_refused_without_running_it() {
        let mut app = name_app();
        app.init_resource::<SideEffectRuns>();
        register_driver_target(&mut app, "counting".to_owned(), counting_target);
        let refusal = region_failure(&mut app, r#"{"target":"counting"}"#);
        assert!(
            refusal.contains(r#"target "counting" only gives a point"#)
                && refusal.contains("[x, y, width, height]"),
            "{refusal}"
        );
        assert_eq!(app.world().resource::<SideEffectRuns>().0, 0);
    }

    #[test]
    fn zero_or_several_cameras_make_a_world_entity_ambiguous() {
        let mut app = name_app();
        app.world_mut()
            .spawn((Name::new("Rock"), GlobalTransform::default()));
        let none = name_failure(&mut app, serde_json::json!({"name": "Rock"}));
        assert!(none.contains("no active camera"), "{none}");
        spawn_camera(&mut app, "First", 0.0);
        spawn_camera(&mut app, "Second", 10.0);
        let several = name_failure(&mut app, serde_json::json!({"name": "Rock"}));
        assert!(several.contains("2 active cameras"), "{several}");
    }

    /// A 100 by 100 pixel orthographic camera looking at the origin, moved `shift` along x. A point
    /// at the origin lands at `(50 - shift, 50)` in the window.
    fn spawn_camera(app: &mut App, name: &str, shift: f32) -> Entity {
        let camera = Camera {
            computed: ComputedCameraValues {
                clip_from_view: bevy::math::proj::orthographic(
                    -50.0, 50.0, -50.0, 50.0, 0.0, 100.0,
                ),
                target_info: Some(RenderTargetInfo {
                    physical_size: UVec2::new(100, 100),
                    scale_factor: 1.0,
                }),
                ..default()
            },
            ..default()
        };
        app.world_mut()
            .spawn((
                Name::new(name.to_owned()),
                camera,
                GlobalTransform::from_xyz(shift, 0.0, 10.0),
            ))
            .id()
    }

    fn spawn_rock(app: &mut App) -> Entity {
        app.world_mut()
            .spawn((Name::new("Rock"), GlobalTransform::default()))
            .id()
    }

    fn rock_position(app: &mut App, arguments: Value) -> Vec2 {
        let target = target_named(NAME_TARGET, arguments);
        resolve_target(app.world_mut(), &target).expect("the rock should be placed")
    }

    fn assert_near(actual: Vec2, expected: Vec2) {
        assert!(
            actual.distance(expected) < 0.01,
            "{actual} is not near {expected}"
        );
    }

    #[test]
    fn one_camera_places_a_world_entity() {
        let mut app = name_app();
        spawn_rock(&mut app);
        spawn_camera(&mut app, "WorldCamera", 0.0);
        let position = rock_position(&mut app, serde_json::json!({"name": "Rock"}));
        assert_eq!(position, Vec2::new(50.0, 50.0));
    }

    #[test]
    fn render_layers_pick_the_camera_that_draws_the_entity() {
        let mut app = name_app();
        let rock = spawn_rock(&mut app);
        let world = spawn_camera(&mut app, "WorldCamera", 0.0);
        let overlay = spawn_camera(&mut app, "OverlayCamera", 10.0);
        app.world_mut()
            .entity_mut(world)
            .insert(RenderLayers::layer(0));
        app.world_mut()
            .entity_mut(overlay)
            .insert(RenderLayers::layer(1));
        let arguments = serde_json::json!({"name": "Rock"});
        assert_eq!(
            rock_position(&mut app, arguments.clone()),
            Vec2::new(50.0, 50.0)
        );
        app.world_mut()
            .entity_mut(rock)
            .insert(RenderLayers::layer(1));
        assert_near(rock_position(&mut app, arguments), Vec2::new(40.0, 50.0));
    }

    #[cfg(feature = "ui")]
    #[test]
    fn a_camera_used_only_for_ui_is_left_out() {
        let mut app = name_app();
        spawn_rock(&mut app);
        spawn_camera(&mut app, "WorldCamera", 0.0);
        let overlay = spawn_camera(&mut app, "UiCamera", 10.0);
        set_camera_order(&mut app, overlay, 1);
        app.world_mut()
            .entity_mut(overlay)
            .insert(IsDefaultUiCamera);
        let position = rock_position(&mut app, serde_json::json!({"name": "Rock"}));
        assert_eq!(position, Vec2::new(50.0, 50.0));
    }

    #[cfg(feature = "ui")]
    #[test]
    fn a_marked_camera_that_is_not_on_top_stays() {
        let mut app = name_app();
        spawn_rock(&mut app);
        let world = spawn_camera(&mut app, "WorldCamera", 0.0);
        let minimap = spawn_camera(&mut app, "MinimapCamera", 10.0);
        app.world_mut().entity_mut(world).insert(IsDefaultUiCamera);
        set_camera_order(&mut app, minimap, 1);
        let problem = name_failure(&mut app, serde_json::json!({"name": "Rock"}));
        assert!(
            problem.ends_with(r#"("WorldCamera", "MinimapCamera"), so its screen position is ambiguous; pick one with camera="WorldCamera""#),
            "{problem}"
        );
    }

    fn set_camera_order(app: &mut App, camera: Entity, order: isize) {
        app.world_mut()
            .get_mut::<Camera>(camera)
            .expect("the camera was just spawned")
            .order = order;
    }

    #[test]
    fn no_camera_drawing_the_entity_layers_is_an_error() {
        let mut app = name_app();
        let rock = spawn_rock(&mut app);
        let world = spawn_camera(&mut app, "WorldCamera", 0.0);
        app.world_mut()
            .entity_mut(world)
            .insert(RenderLayers::layer(0));
        app.world_mut()
            .entity_mut(rock)
            .insert(RenderLayers::layer(3));
        let problem = name_failure(&mut app, serde_json::json!({"name": "Rock"}));
        assert!(
            problem.contains("render layers RenderLayers([3])")
                && problem.ends_with(r#"pick one with camera="WorldCamera""#),
            "{problem}"
        );
    }

    #[test]
    fn a_camera_that_cannot_project_is_ignored_while_another_can() {
        let mut app = name_app();
        spawn_rock(&mut app);
        app.world_mut()
            .spawn((Name::new("Broken"), Camera::default()));
        spawn_camera(&mut app, "WorldCamera", 0.0);
        let position = rock_position(&mut app, serde_json::json!({"name": "Rock"}));
        assert_eq!(position, Vec2::new(50.0, 50.0));
    }

    #[test]
    fn two_cameras_with_the_wanted_name_do_not_suggest_camera_again() {
        let mut app = name_app();
        spawn_rock(&mut app);
        spawn_camera(&mut app, "Twin", 0.0);
        spawn_camera(&mut app, "Twin", 10.0);
        let problem = name_failure(
            &mut app,
            serde_json::json!({"name": "Rock", "camera": "Twin"}),
        );
        assert_eq!(
            problem,
            r#"2 active cameras are named "Twin"; rename one so camera="Twin" picks one"#
        );
    }

    #[cfg(feature = "ui")]
    #[test]
    fn a_camera_named_by_a_ui_target_is_left_out() {
        let mut app = name_app();
        spawn_rock(&mut app);
        let overlay = spawn_camera(&mut app, "UiCamera", 10.0);
        spawn_camera(&mut app, "WorldCamera", 0.0);
        set_camera_order(&mut app, overlay, 1);
        app.world_mut().spawn(UiTargetCamera(overlay));
        let position = rock_position(&mut app, serde_json::json!({"name": "Rock"}));
        assert_eq!(position, Vec2::new(50.0, 50.0));
    }

    #[test]
    fn cameras_that_agree_on_the_point_give_the_first() {
        let mut app = name_app();
        spawn_rock(&mut app);
        spawn_camera(&mut app, "First", 0.0);
        spawn_camera(&mut app, "Second", 0.2);
        let position = rock_position(&mut app, serde_json::json!({"name": "Rock"}));
        assert_eq!(position, Vec2::new(50.0, 50.0));
    }

    #[test]
    fn cameras_that_disagree_make_the_error_list_them() {
        let mut app = name_app();
        spawn_rock(&mut app);
        spawn_camera(&mut app, "WorldCamera", 0.0);
        spawn_camera(&mut app, "UiCamera", 10.0);
        let problem = name_failure(&mut app, serde_json::json!({"name": "Rock"}));
        assert_eq!(
            problem,
            r#""Rock" has no UI node, and 2 active cameras render to the primary window ("WorldCamera", "UiCamera"), so its screen position is ambiguous; pick one with camera="WorldCamera""#
        );
    }

    #[test]
    fn the_camera_argument_picks_the_named_camera() {
        let mut app = name_app();
        spawn_rock(&mut app);
        spawn_camera(&mut app, "WorldCamera", 0.0);
        spawn_camera(&mut app, "UiCamera", 10.0);
        let position = rock_position(
            &mut app,
            serde_json::json!({"name": "Rock", "camera": "UiCamera"}),
        );
        assert_near(position, Vec2::new(40.0, 50.0));
    }

    #[test]
    fn a_mistyped_camera_name_gets_a_suggestion() {
        let mut app = name_app();
        spawn_rock(&mut app);
        spawn_camera(&mut app, "WorldCamera", 0.0);
        spawn_camera(&mut app, "UiCamera", 10.0);
        let problem = name_failure(
            &mut app,
            serde_json::json!({"name": "Rock", "camera": "WorldCmera"}),
        );
        assert_eq!(
            problem,
            r#"no camera named "WorldCmera"; did you mean "WorldCamera"? (cameras with a Name now: "UiCamera", "WorldCamera")"#
        );
    }

    #[test]
    fn the_camera_argument_refuses_an_inactive_camera() {
        let mut app = name_app();
        spawn_rock(&mut app);
        spawn_camera(&mut app, "WorldCamera", 0.0);
        let hidden = spawn_camera(&mut app, "Spare", 10.0);
        app.world_mut()
            .get_mut::<Camera>(hidden)
            .expect("the camera was just spawned")
            .is_active = false;
        let problem = name_failure(
            &mut app,
            serde_json::json!({"name": "Rock", "camera": "Spare"}),
        );
        assert!(
            problem.starts_with(r#"camera "Spare" is not active"#),
            "{problem}"
        );
    }

    #[cfg(feature = "ui")]
    #[test]
    fn the_camera_argument_is_refused_for_a_ui_node() {
        let mut app = name_app();
        app.world_mut()
            .spawn((Name::new("Panel"), laid_out(Vec2::new(10.0, 10.0))));
        spawn_camera(&mut app, "WorldCamera", 0.0);
        let problem = name_failure(
            &mut app,
            serde_json::json!({"name": "Panel", "camera": "WorldCamera"}),
        );
        assert!(
            problem.starts_with("camera only applies to entities without a UI node"),
            "{problem}"
        );
    }

    #[cfg(feature = "ui")]
    fn text_app() -> App {
        let mut app = name_app();
        register_driver_target(&mut app, UI_TEXT_TARGET.to_owned(), ui_text_target);
        app
    }

    /// A 100 by 40 node centered at `center`, laid out and visible.
    #[cfg(feature = "ui")]
    fn laid_out(center: Vec2) -> (Node, UiGlobalTransform, ComputedNode, InheritedVisibility) {
        (
            Node::default(),
            UiGlobalTransform::from_translation(center),
            ComputedNode {
                size: Vec2::new(100.0, 40.0),
                inverse_scale_factor: 1.0,
                ..default()
            },
            InheritedVisibility::VISIBLE,
        )
    }

    #[cfg(feature = "ui")]
    fn spawn_button(app: &mut App, center: Vec2) -> Entity {
        app.world_mut()
            .spawn((
                AccessibilityNode(accesskit::Node::new(Role::Button)),
                laid_out(center),
            ))
            .id()
    }

    #[cfg(feature = "ui")]
    #[test]
    fn hovered_and_the_older_interaction_also_mark_a_button() {
        #[expect(deprecated, reason = "older games still use Interaction")]
        let legacy = Interaction::None;
        let mut app = text_app();
        let hovered = app
            .world_mut()
            .spawn((Hovered(false), laid_out(Vec2::new(11.0, 12.0))))
            .id();
        spawn_text(&mut app, "Hover", hovered, Vec2::ZERO);
        let older = app
            .world_mut()
            .spawn((legacy, laid_out(Vec2::new(21.0, 22.0))))
            .id();
        spawn_text(&mut app, "Older", older, Vec2::ZERO);
        let label = app
            .world_mut()
            .spawn((
                AccessibilityNode(accesskit::Node::new(Role::Label)),
                laid_out(Vec2::new(31.0, 32.0)),
            ))
            .id();
        spawn_text(&mut app, "Label", label, Vec2::new(41.0, 42.0));
        for (words, point) in [
            ("Hover", Vec2::new(11.0, 12.0)),
            ("Older", Vec2::new(21.0, 22.0)),
            ("Label", Vec2::new(41.0, 42.0)),
        ] {
            assert_eq!(text_position(&mut app, UI_TEXT_TARGET, words), Ok(point));
        }
    }

    #[cfg(feature = "ui")]
    fn spawn_text(app: &mut App, words: &str, parent: Entity, center: Vec2) -> Entity {
        app.world_mut()
            .spawn((Text::new(words), laid_out(center), ChildOf(parent)))
            .id()
    }

    #[cfg(feature = "ui")]
    fn spawn_loose_text(app: &mut App, words: &str, center: Vec2) -> Entity {
        app.world_mut()
            .spawn((Text::new(words), laid_out(center)))
            .id()
    }

    #[cfg(feature = "ui")]
    fn text_position(app: &mut App, target: &str, words: &str) -> Result<Vec2, TargetError> {
        let key = if target == NAME_TARGET {
            "name"
        } else {
            "text"
        };
        let target = target_named(target, serde_json::json!({ key: words }));
        resolve_target(app.world_mut(), &target)
    }

    #[cfg(feature = "ui")]
    #[test]
    fn a_name_wins_over_text_with_the_same_string() {
        let mut app = text_app();
        app.world_mut()
            .spawn((Name::new("New Game"), laid_out(Vec2::new(100.0, 100.0))));
        spawn_loose_text(&mut app, "New Game", Vec2::new(300.0, 300.0));
        assert_eq!(
            text_position(&mut app, NAME_TARGET, "New Game"),
            Ok(Vec2::new(100.0, 100.0))
        );
    }

    #[cfg(feature = "ui")]
    #[test]
    fn text_is_used_when_no_name_matches() {
        let mut app = text_app();
        let button = spawn_button(&mut app, Vec2::new(120.0, 80.0));
        spawn_text(&mut app, "New Game", button, Vec2::new(10.0, 10.0));
        for target in [NAME_TARGET, UI_TEXT_TARGET] {
            assert_eq!(
                text_position(&mut app, target, "New Game"),
                Ok(Vec2::new(120.0, 80.0)),
                "{target}"
            );
        }
    }

    #[cfg(feature = "ui")]
    #[test]
    fn a_text_and_its_spans_are_joined_in_order() {
        let mut app = text_app();
        let button = spawn_button(&mut app, Vec2::new(50.0, 60.0));
        let text = spawn_text(&mut app, "New ", button, Vec2::ZERO);
        let span = app
            .world_mut()
            .spawn((TextSpan::new("Ga"), ChildOf(text)))
            .id();
        app.world_mut().spawn((TextSpan::new("me"), ChildOf(span)));
        assert_eq!(
            text_position(&mut app, UI_TEXT_TARGET, "New Game"),
            Ok(Vec2::new(50.0, 60.0))
        );
    }

    #[cfg(feature = "ui")]
    #[test]
    fn spaces_at_both_ends_are_trimmed_on_both_sides() {
        let mut app = text_app();
        spawn_loose_text(&mut app, "  New Game ", Vec2::new(7.0, 8.0));
        assert_eq!(
            text_position(&mut app, UI_TEXT_TARGET, " New Game  "),
            Ok(Vec2::new(7.0, 8.0))
        );
    }

    #[cfg(feature = "ui")]
    #[test]
    fn text_matching_is_case_sensitive() {
        let mut app = text_app();
        spawn_loose_text(&mut app, "New Game", Vec2::ZERO);
        let problem = name_failure(&mut app, serde_json::json!({"name": "new game"}));
        assert!(problem.starts_with(r#"no entity named "new game" and no UI text"#));
    }

    #[cfg(feature = "ui")]
    #[test]
    fn the_nearest_interaction_ancestor_is_the_click_point() {
        let mut app = text_app();
        let outer = spawn_button(&mut app, Vec2::new(500.0, 500.0));
        let inner = app
            .world_mut()
            .spawn((
                Hovered(false),
                laid_out(Vec2::new(100.0, 100.0)),
                ChildOf(outer),
            ))
            .id();
        let plain = app
            .world_mut()
            .spawn((laid_out(Vec2::new(300.0, 300.0)), ChildOf(inner)))
            .id();
        spawn_text(&mut app, "Play", plain, Vec2::new(1.0, 1.0));
        assert_eq!(
            text_position(&mut app, UI_TEXT_TARGET, "Play"),
            Ok(Vec2::new(100.0, 100.0))
        );
    }

    #[cfg(feature = "ui")]
    #[test]
    fn a_text_without_an_interaction_ancestor_is_clicked_itself() {
        let mut app = text_app();
        let panel = app
            .world_mut()
            .spawn(laid_out(Vec2::new(500.0, 500.0)))
            .id();
        spawn_text(&mut app, "Play", panel, Vec2::new(20.0, 30.0));
        assert_eq!(
            text_position(&mut app, UI_TEXT_TARGET, "Play"),
            Ok(Vec2::new(20.0, 30.0))
        );
    }

    #[cfg(feature = "ui")]
    #[test]
    fn hidden_texts_are_skipped_and_a_hidden_only_match_fails() {
        let mut app = text_app();
        let hidden = spawn_loose_text(&mut app, "Go", Vec2::new(1.0, 1.0));
        app.world_mut()
            .entity_mut(hidden)
            .insert(InheritedVisibility::HIDDEN);
        let none_shown = name_failure(&mut app, serde_json::json!({"name": "Go"}));
        assert!(none_shown.contains("is hidden"), "{none_shown}");
        let shown = spawn_loose_text(&mut app, "Go", Vec2::new(2.0, 2.0));
        assert_eq!(
            text_position(&mut app, UI_TEXT_TARGET, "Go"),
            Ok(Vec2::new(2.0, 2.0))
        );
        // A node whose display is none counts as hidden too.
        app.world_mut().entity_mut(shown).insert(Node {
            display: Display::None,
            ..default()
        });
        let display_none = name_failure(&mut app, serde_json::json!({"name": "Go"}));
        assert!(display_none.contains("is hidden"), "{display_none}");
    }

    #[cfg(feature = "ui")]
    #[test]
    fn several_nodes_with_the_same_text_are_listed() {
        let mut app = text_app();
        let first = spawn_button(&mut app, Vec2::new(1.0, 1.0));
        let second = spawn_button(&mut app, Vec2::new(2.0, 2.0));
        spawn_text(&mut app, "Go", first, Vec2::ZERO);
        spawn_text(&mut app, "Go", second, Vec2::ZERO);
        let problem = name_failure(&mut app, serde_json::json!({"name": "Go"}));
        assert_eq!(
            problem,
            format!(
                r#"2 nodes show the UI text "Go": {first} (no parent), {second} (no parent); give one of them a Name and click that Name"#
            )
        );
    }

    #[cfg(feature = "ui")]
    #[test]
    fn only_the_text_and_its_spans_make_up_its_text() {
        let mut app = text_app();
        let outer = spawn_loose_text(&mut app, "A", Vec2::new(1.0, 1.0));
        let wrapper = app
            .world_mut()
            .spawn((Node::default(), ChildOf(outer)))
            .id();
        app.world_mut()
            .spawn((TextSpan::new("B"), ChildOf(wrapper)));
        spawn_text(&mut app, "C", outer, Vec2::new(2.0, 2.0));
        assert_eq!(
            text_position(&mut app, UI_TEXT_TARGET, "A"),
            Ok(Vec2::new(1.0, 1.0))
        );
        for leaked in ["AB", "ABC", "AC"] {
            assert!(
                text_position(&mut app, UI_TEXT_TARGET, leaked).is_err(),
                "{leaked}"
            );
        }
        assert_eq!(
            text_position(&mut app, UI_TEXT_TARGET, "C"),
            Ok(Vec2::new(2.0, 2.0))
        );
    }

    #[cfg(feature = "ui")]
    #[test]
    fn enabled_nodes_win_over_disabled_ones_with_the_same_text() {
        let mut app = text_app();
        let off = spawn_button(&mut app, Vec2::new(1.0, 1.0));
        app.world_mut().entity_mut(off).insert(Disabled);
        spawn_text(&mut app, "Go", off, Vec2::ZERO);
        let problem = name_failure(&mut app, serde_json::json!({"name": "Go"}));
        assert!(problem.contains("is disabled"), "{problem}");
        let on = spawn_button(&mut app, Vec2::new(2.0, 2.0));
        spawn_text(&mut app, "Go", on, Vec2::ZERO);
        assert_eq!(
            text_position(&mut app, UI_TEXT_TARGET, "Go"),
            Ok(Vec2::new(2.0, 2.0))
        );
    }

    #[cfg(feature = "ui")]
    #[test]
    fn the_button_search_stops_at_an_ancestor_that_is_not_a_node() {
        let mut app = text_app();
        let button = spawn_button(&mut app, Vec2::new(500.0, 500.0));
        let plain = app.world_mut().spawn(ChildOf(button)).id();
        spawn_text(&mut app, "Go", plain, Vec2::new(3.0, 4.0));
        assert_eq!(
            text_position(&mut app, UI_TEXT_TARGET, "Go"),
            Ok(Vec2::new(3.0, 4.0))
        );
    }

    #[cfg(feature = "ui")]
    #[test]
    fn several_texts_under_one_button_are_not_ambiguous() {
        let mut app = text_app();
        let button = spawn_button(&mut app, Vec2::new(9.0, 9.0));
        spawn_text(&mut app, "Go", button, Vec2::ZERO);
        spawn_text(&mut app, "Go", button, Vec2::ZERO);
        assert_eq!(
            text_position(&mut app, UI_TEXT_TARGET, "Go"),
            Ok(Vec2::new(9.0, 9.0))
        );
    }

    #[cfg(feature = "ui")]
    #[test]
    fn the_ui_text_target_rejects_bad_arguments() {
        let mut app = text_app();
        for (arguments, expected) in [
            (serde_json::json!({}), "text"),
            (serde_json::json!({"text": "Go", "extra": 1}), "text"),
            (serde_json::json!({"text": 5}), "string"),
        ] {
            let target = target_named(UI_TEXT_TARGET, arguments);
            let TargetError::Failed { problem, .. } =
                resolve_target(app.world_mut(), &target).expect_err("the arguments are bad")
            else {
                unreachable!("the target ran and failed");
            };
            assert!(problem.contains(expected), "{problem}");
        }
        let target = target_named(UI_TEXT_TARGET, serde_json::json!({"text": "  "}));
        let TargetError::Failed { problem, .. } =
            resolve_target(app.world_mut(), &target).expect_err("the text is empty")
        else {
            unreachable!("the target ran and failed");
        };
        assert_eq!(problem, "a ui_text target needs non-empty text");
    }

    #[cfg(feature = "ui")]
    #[test]
    fn a_missing_text_suggests_a_close_text() {
        let mut app = text_app();
        spawn_loose_text(&mut app, "New Game", Vec2::ZERO);
        let problem = name_failure(&mut app, serde_json::json!({"name": "Nwe Game"}));
        assert_eq!(
            problem,
            r#"no entity named "Nwe Game" and no UI text "Nwe Game"; did you mean "New Game"? (UI texts now: "New Game")"#
        );
        let target = target_named(UI_TEXT_TARGET, serde_json::json!({"text": "Nwe Game"}));
        let TargetError::Failed { problem, .. } =
            resolve_target(app.world_mut(), &target).expect_err("no such text")
        else {
            unreachable!("the target ran and failed");
        };
        assert_eq!(
            problem,
            r#"no UI text "Nwe Game"; did you mean "New Game"? (UI texts now: "New Game")"#
        );
    }

    #[cfg(feature = "ui")]
    #[test]
    fn a_long_visible_text_is_cut_in_the_list() {
        let mut app = text_app();
        spawn_loose_text(&mut app, &"w".repeat(150), Vec2::ZERO);
        let problem = name_failure(&mut app, serde_json::json!({"name": "Sell"}));
        assert!(
            problem.ends_with(&format!(r#"(UI texts now: "{}...")"#, "w".repeat(40))),
            "{problem}"
        );
    }

    #[cfg(feature = "ui")]
    #[test]
    fn text_with_an_empty_path_part_is_found_through_the_text_fallback() {
        let mut app = text_app();
        spawn_loose_text(&mut app, "/help", Vec2::new(70.0, 80.0));
        assert_eq!(
            text_position(&mut app, NAME_TARGET, "/help"),
            Ok(Vec2::new(70.0, 80.0))
        );
        let problem = name_failure(&mut app, serde_json::json!({"name": "Back/"}));
        assert!(
            problem.contains("no part may be empty") && problem.contains("no UI text"),
            "{problem}"
        );
    }

    #[cfg(feature = "ui")]
    #[test]
    fn a_name_that_matches_as_whole_and_as_path_stays_an_error_despite_text() {
        let mut app = text_app();
        app.world_mut().spawn((
            Name::new("A/B"),
            GlobalTransform::default(),
            InheritedVisibility::VISIBLE,
        ));
        let parent = app.world_mut().spawn(Name::new("A")).id();
        app.world_mut().spawn((Name::new("B"), ChildOf(parent)));
        spawn_loose_text(&mut app, "A/B", Vec2::ZERO);
        let problem = name_failure(&mut app, serde_json::json!({"name": "A/B"}));
        assert!(problem.contains("ambiguous"), "{problem}");
    }

    #[cfg(feature = "ui")]
    #[test]
    fn a_missing_text_lists_the_visible_texts_sorted() {
        let mut app = text_app();
        spawn_loose_text(&mut app, "Buy Item", Vec2::ZERO);
        spawn_loose_text(&mut app, "Back", Vec2::ZERO);
        spawn_loose_text(&mut app, "Iron Sword", Vec2::ZERO);
        let problem = name_failure(&mut app, serde_json::json!({"name": "Sell"}));
        assert_eq!(
            problem,
            r#"no entity named "Sell" and no UI text "Sell" (UI texts now: "Back", "Buy Item", "Iron Sword")"#
        );
    }

    #[cfg(feature = "ui")]
    #[test]
    fn a_region_can_name_a_node_by_its_text() {
        let mut app = text_app();
        let button = spawn_button(&mut app, Vec2::new(100.0, 50.0));
        spawn_text(&mut app, "Options", button, Vec2::ZERO);
        for region in [r#"{"target":"ui_text","text":"Options"}"#, r#""Options""#] {
            let command = parse_command_text(&format!(
                r#"{{"command":"screenshot","path":"a.png","region":{region}}}"#
            ))
            .expect("command should parse");
            let resolved = resolve_command(app.world_mut(), command).expect("a rectangle");
            assert_eq!(
                resolved,
                DriverCommand::Screenshot {
                    path: "a.png".to_owned(),
                    region: Some(RegionSource::Pixels([50.0, 30.0, 100.0, 40.0])),
                    padding: 0.0,
                },
                "{region}"
            );
        }
        let extra = region_failure(&mut app, r#"{"target":"ui_text","text":"Options","x":1}"#);
        assert!(
            extra.contains("a ui_text region takes only text"),
            "{extra}"
        );
    }
}
