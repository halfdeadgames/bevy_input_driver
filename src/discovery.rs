//! Lets a caller ask the running game what it offers: descriptions for checks and targets, and the
//! `drive/list` BRP method that lists checks, targets, states, and named entities.

use std::{
    any::TypeId,
    collections::{BTreeMap, BTreeSet},
};

use bevy::{
    ecs::{
        component::ComponentInfo, entity_disabling::Disabled, query::Allow,
        reflect::AppTypeRegistry, system::SystemParamFunction,
    },
    prelude::*,
    reflect::TypeInfo,
    remote::{BrpError, BrpResult, error_codes},
};
use serde_json::{Map, Value, json};

use crate::{
    checks::DriverChecks,
    remote::DriverRemoteMethods,
    state_handlers::{DriverStateHandlers, RegisteredState, RegisteredStateChecks},
    targets::DriverTargets,
    text_script::command_listings,
};

/// Marker that keeps the [`Described`] impls of `IntoDriverCheck` and `IntoDriverTarget` apart
/// from the impls for plain functions.
#[doc(hidden)]
pub struct DescribedMarker;

/// A check or target system together with the text `drive/list` shows for it.
///
/// Make one with [`DriverDescribe::described`]; [`DriverAppExt::add_check`] and
/// [`DriverAppExt::add_target`] accept it wherever they accept the bare system.
///
/// [`DriverAppExt::add_check`]: crate::DriverAppExt::add_check
/// [`DriverAppExt::add_target`]: crate::DriverAppExt::add_target
#[derive(Debug, Clone)]
pub struct Described<S> {
    system: S,
    description: String,
}

impl<S> Described<S> {
    pub(crate) fn inner(&self) -> &S {
        &self.system
    }

    pub(crate) fn into_inner(self) -> S {
        self.system
    }

    pub(crate) fn description_text(&self) -> &str {
        &self.description
    }
}

/// Adds [`described`](DriverDescribe::described) to plain functions and closures that are Bevy
/// systems, so a check or target system can carry a description:
///
/// ```ignore
/// app.add_check("score", score.described("Player score"))
///     .add_target("cell", cell.described("Center of a board cell (column, row)"));
/// ```
///
/// The text appears in the `description` field of `drive/list`. The `Marker` type parameter only
/// lets Rust infer the system's shape; callers never name it.
pub trait DriverDescribe<Marker>: Sized {
    /// Wraps `self` with a description for `drive/list`.
    fn described(self, description: impl Into<String>) -> Described<Self>;
}

impl<F, Marker> DriverDescribe<Marker> for F
where
    F: SystemParamFunction<Marker>,
{
    fn described(self, description: impl Into<String>) -> Described<Self> {
        Described {
            system: self,
            description: description.into(),
        }
    }
}

/// What `drive/list` shows for one registered check or target besides its name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct EntryDetails {
    pub(crate) description: Option<String>,
    pub(crate) takes: Option<String>,
    pub(crate) takes_arguments: bool,
    /// True for the check a registered `States` type provides.
    pub(crate) from_state: bool,
}

impl EntryDetails {
    pub(crate) fn new(
        description: Option<String>,
        takes: Option<String>,
        takes_arguments: bool,
    ) -> Self {
        Self {
            description,
            takes,
            takes_arguments,
            from_state: false,
        }
    }

    /// Drops the type-name hint, for built-ins whose description lists their arguments instead.
    pub(crate) fn without_takes_hint(mut self) -> Self {
        self.takes = None;
        self
    }
}

/// One row of the checks or targets list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListedName {
    pub(crate) name: String,
    pub(crate) source: &'static str,
    pub(crate) takes: Option<String>,
    pub(crate) takes_arguments: bool,
    pub(crate) description: Option<String>,
}

/// The rows for `names`, in the order given (the maps are sorted already).
pub(crate) fn listed_names<'name>(
    names: impl Iterator<Item = &'name String>,
    built_in: &BTreeSet<String>,
    details: &BTreeMap<String, EntryDetails>,
) -> Vec<ListedName> {
    names
        .map(|name| {
            let detail = details.get(name).cloned().unwrap_or_default();
            let source = if detail.from_state {
                "state"
            } else if built_in.contains(name) {
                "built_in"
            } else {
                "game"
            };
            ListedName {
                name: name.clone(),
                source,
                takes: detail.takes,
                takes_arguments: detail.takes_arguments,
                description: detail.description,
            }
        })
        .collect()
}

/// The most named entities one `drive/list` reply holds.
const MAXIMUM_NAMED_ENTITIES: usize = 500;

const ALLOWED_SECTIONS: &str = "\"checks\", \"targets\", \"states\", \"named_entities\", \
                                \"commands\", or \"methods\"";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Checks,
    Targets,
    States,
    NamedEntities,
    Commands,
    Methods,
}

impl Section {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "checks" => Some(Self::Checks),
            "targets" => Some(Self::Targets),
            "states" => Some(Self::States),
            "named_entities" => Some(Self::NamedEntities),
            "commands" => Some(Self::Commands),
            "methods" => Some(Self::Methods),
            _ => None,
        }
    }
}

fn parse_section(parameters: Option<Value>) -> Result<Option<Section>, String> {
    let object = match parameters {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Object(object)) => object,
        Some(other) => {
            return Err(format!(
                "drive/list takes no params or {{\"only\": ...}}, got {other}; \"only\" is one of \
                 {ALLOWED_SECTIONS}"
            ));
        }
    };
    if let Some(key) = object.keys().find(|key| key.as_str() != "only") {
        return Err(format!(
            "drive/list does not take \"{key}\"; the only param is \"only\", one of \
             {ALLOWED_SECTIONS}"
        ));
    }
    match object.get("only") {
        None => Ok(None),
        Some(Value::String(text)) => Section::from_name(text).map(Some).ok_or_else(|| {
            format!("drive/list \"only\" is \"{text}\"; use one of {ALLOWED_SECTIONS}")
        }),
        Some(other) => Err(format!(
            "drive/list \"only\" must be a string, got {other}; use one of {ALLOWED_SECTIONS}"
        )),
    }
}

fn listed_json(rows: Vec<ListedName>) -> Value {
    Value::Array(
        rows.into_iter()
            .map(|row| {
                json!({
                    "name": row.name,
                    "source": row.source,
                    "takes": row.takes,
                    "takes_arguments": row.takes_arguments,
                    "description": row.description,
                })
            })
            .collect(),
    )
}

fn commands_json() -> Value {
    Value::Array(
        command_listings()
            .into_iter()
            .map(|command| {
                let fields: Vec<Value> = command
                    .fields
                    .iter()
                    .enumerate()
                    .map(|(index, (name, required))| {
                        json!({
                            "name": name,
                            "required": required,
                            "positional": index < command.positional,
                        })
                    })
                    .collect();
                json!({
                    "name": command.name,
                    "fields": fields,
                    "example": command.example,
                })
            })
            .collect(),
    )
}

fn methods_json(methods: Option<&DriverRemoteMethods>) -> Value {
    let rows = methods.map(DriverRemoteMethods::listed).unwrap_or_default();
    Value::Array(
        rows.into_iter()
            .map(|(name, description)| json!({"name": name, "description": description}))
            .collect(),
    )
}

/// The variant names of the enum registered under `type_id`, or none when the type is not in the
/// type registry or is not an enum.
fn variant_names(registry: Option<&AppTypeRegistry>, type_id: TypeId) -> Option<Vec<String>> {
    let guard = registry?.read();
    match guard.get(type_id)?.type_info() {
        TypeInfo::Enum(info) => Some(
            info.variant_names()
                .iter()
                .map(|variant| (*variant).to_owned())
                .collect(),
        ),
        _ => None,
    }
}

fn states_json(
    states: &RegisteredStateChecks,
    registry: Option<&AppTypeRegistry>,
    world: &World,
) -> Value {
    let mut registered: Vec<&RegisteredState> = states.0.iter().collect();
    registered.sort_by(|left, right| left.name.cmp(&right.name));
    Value::Array(
        registered
            .into_iter()
            .map(|state| {
                json!({
                    "name": state.name,
                    "current": (state.current)(world),
                    "values": variant_names(registry, state.type_id),
                })
            })
            .collect(),
    )
}

/// One entity with a `Name`, as `drive/list` reports it.
pub(crate) struct NamedRow {
    pub(crate) entity: Entity,
    pub(crate) name: String,
    pub(crate) parent: Option<String>,
    pub(crate) disabled: bool,
}

/// How many component names one named entity row lists.
const MAXIMUM_COMPONENT_NAMES: usize = 8;

/// What Bevy's `ComponentInfo::name` starts with when the `debug` feature is off.
const MISSING_DEBUG_NAME_START: &str = "<Enable the debug feature";

/// A component's full type path and its short name.
pub(crate) type ComponentLabel = (String, String);

/// Whether a type path belongs to a Bevy crate (`bevy_ecs::...` or `bevy::...`).
fn is_bevy_path(full_path: &str) -> bool {
    full_path.starts_with("bevy_") || full_path.starts_with("bevy::")
}

/// The short names of an entity's components, and how many more were left out.
pub(crate) type ComponentSummary = (Vec<String>, usize);

/// The short names with the game's own components first and Bevy's after them, alphabetical within
/// each group, cut to the first eight, and how many were left out.
pub(crate) fn limited_component_names(mut labels: Vec<ComponentLabel>) -> ComponentSummary {
    labels.sort_unstable_by(|(left_path, left_short), (right_path, right_short)| {
        is_bevy_path(left_path)
            .cmp(&is_bevy_path(right_path))
            .then_with(|| left_short.cmp(right_short))
    });
    let hidden = labels.len().saturating_sub(MAXIMUM_COMPONENT_NAMES);
    labels.truncate(MAXIMUM_COMPONENT_NAMES);
    let names = labels.into_iter().map(|(_, short)| short).collect();
    (names, hidden)
}

/// The component's path and short name from Bevy's debug name, or, when Bevy was built without
/// its `debug` feature, from the type registry. None when neither knows it.
fn component_label(
    info: &ComponentInfo,
    registry: Option<&AppTypeRegistry>,
) -> Option<ComponentLabel> {
    let name = info.name();
    let full_path: &str = &name;
    if !full_path.starts_with(MISSING_DEBUG_NAME_START) {
        return Some((full_path.to_owned(), name.shortname().to_string()));
    }
    let guard = registry?.read();
    let table = guard.get(info.type_id()?)?.type_info().type_path_table();
    Some((table.path().to_owned(), table.short_path().to_owned()))
}

/// The short type names of the entity's components, `Name` left out, ordered and cut by
/// [`limited_component_names`]. A component with no known name is left out and not counted. An
/// entity that no longer exists has none.
fn component_names(
    world: &World,
    entity: Entity,
    registry: Option<&AppTypeRegistry>,
) -> ComponentSummary {
    let Ok(components) = world.inspect_entity(entity) else {
        return (Vec::new(), 0);
    };
    limited_component_names(
        components
            .filter(|(_, info)| info.type_id() != Some(TypeId::of::<Name>()))
            .filter_map(|(_, info)| component_label(info, registry))
            .collect(),
    )
}

/// The first `maximum` rows sorted by name then entity, and how many were left out. `summarize`
/// gives each kept row's components, so it runs for the kept rows only.
pub(crate) fn named_entities_json(
    mut rows: Vec<NamedRow>,
    maximum: usize,
    summarize: impl Fn(Entity) -> ComponentSummary,
) -> (Value, usize) {
    rows.sort_by(|left, right| {
        left.name
            .cmp(&right.name)
            .then(left.entity.to_bits().cmp(&right.entity.to_bits()))
    });
    let omitted = rows.len().saturating_sub(maximum);
    rows.truncate(maximum);
    let entries = rows
        .into_iter()
        .map(|row| {
            let (components, components_omitted) = summarize(row.entity);
            json!({
                "name": row.name,
                "entity": row.entity.to_bits(),
                "parent": row.parent,
                "disabled": row.disabled,
                "components": components,
                "components_omitted": components_omitted,
            })
        })
        .collect();
    (Value::Array(entries), omitted)
}

type NamedQuery<'world, 'state> = Query<
    'world,
    'state,
    (
        Entity,
        &'static Name,
        Has<Disabled>,
        Option<&'static ChildOf>,
    ),
    Allow<Disabled>,
>;

fn named_rows(named: &NamedQuery) -> Vec<NamedRow> {
    named
        .iter()
        .map(|(entity, name, disabled, child_of)| NamedRow {
            entity,
            name: name.as_str().to_owned(),
            parent: child_of
                .and_then(|child_of| named.get(child_of.parent()).ok())
                .map(|(_, parent_name, _, _)| parent_name.as_str().to_owned()),
            disabled,
        })
        .collect()
}

/// The `drive/list` method: what checks, targets, states, named entities, script commands, and
/// game methods the game offers, and whether it added save hooks. An absent registry resource
/// counts as an empty list.
#[expect(
    clippy::too_many_arguments,
    reason = "a Bevy system takes one parameter per resource it reads"
)]
pub(crate) fn list_method(
    In(parameters): In<Option<Value>>,
    checks: Option<Res<DriverChecks>>,
    targets: Option<Res<DriverTargets>>,
    states: Option<Res<RegisteredStateChecks>>,
    methods: Option<Res<DriverRemoteMethods>>,
    handlers: Option<Res<DriverStateHandlers>>,
    registry: Option<Res<AppTypeRegistry>>,
    named: NamedQuery,
    world: &World,
) -> BrpResult {
    let only = parse_section(parameters).map_err(|message| BrpError {
        code: error_codes::INVALID_PARAMS,
        message,
        data: None,
    })?;
    let wants = |section: Section| only.is_none_or(|chosen| chosen == section);
    let mut reply = Map::new();
    if wants(Section::Checks) {
        let rows = checks.as_deref().map(DriverChecks::listed);
        reply.insert("checks".to_owned(), listed_json(rows.unwrap_or_default()));
    }
    if wants(Section::Targets) {
        let rows = targets.as_deref().map(DriverTargets::listed);
        reply.insert("targets".to_owned(), listed_json(rows.unwrap_or_default()));
    }
    if wants(Section::States) {
        let entries = states.as_deref().map_or_else(
            || json!([]),
            |states| states_json(states, registry.as_deref(), world),
        );
        reply.insert("states".to_owned(), entries);
    }
    if wants(Section::NamedEntities) {
        let rows = named_rows(&named);
        let (entries, omitted) = named_entities_json(rows, MAXIMUM_NAMED_ENTITIES, |entity| {
            component_names(world, entity, registry.as_deref())
        });
        reply.insert("named_entities".to_owned(), entries);
        reply.insert("named_entities_omitted".to_owned(), json!(omitted));
    }
    if wants(Section::Commands) {
        reply.insert("commands".to_owned(), commands_json());
    }
    if wants(Section::Methods) {
        reply.insert("methods".to_owned(), methods_json(methods.as_deref()));
    }
    let save_hooks = handlers
        .as_deref()
        .is_some_and(|handlers| handlers.save.is_some() || handlers.load.is_some());
    reply.insert("save_hooks".to_owned(), json!(save_hooks));
    Ok(Value::Object(reply))
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;
    use crate::{
        checks::{register_built_in_check_in_world, register_driver_check_in_world},
        reflect_read::register_reflect_checks,
        remote::register_remote_method,
        state_handlers::{DriverAppExt, register_driver_state_in_world},
        targets::register_driver_target_in_world,
    };

    #[derive(Deserialize)]
    struct Cell {
        column: f32,
        row: f32,
    }

    #[derive(States, Debug, Clone, PartialEq, Eq, Hash, bevy::reflect::Reflect)]
    enum Mode {
        Menu,
        Playing,
    }

    #[derive(States, Debug, Clone, PartialEq, Eq, Hash)]
    enum Unregistered {
        Only,
    }

    fn score() -> u32 {
        5
    }

    fn cell_color(In(cell): In<Cell>) -> String {
        format!("{}-{}", cell.column, cell.row)
    }

    fn echo(In(value): In<Value>) -> Value {
        value
    }

    fn cell(In(cell): In<Cell>) -> Vec2 {
        Vec2::new(cell.column, cell.row)
    }

    fn origin() -> Vec2 {
        Vec2::ZERO
    }

    fn list(world: &mut World, parameters: Option<Value>) -> BrpResult {
        world
            .run_system_cached_with::<In<Option<Value>>, BrpResult, _, _>(list_method, parameters)
            .expect("the list method should run")
    }

    fn entry<'reply>(entries: &'reply Value, name: &str) -> &'reply Value {
        entries
            .as_array()
            .and_then(|entries| entries.iter().find(|entry| entry["name"] == name))
            .unwrap_or_else(|| panic!("no entry named {name} in {entries}"))
    }

    fn world_with_everything() -> World {
        let mut world = World::new();
        world.init_resource::<AppTypeRegistry>();
        world
            .resource::<AppTypeRegistry>()
            .write()
            .register::<Mode>();
        register_reflect_checks(&mut world);
        register_driver_check_in_world(
            &mut world,
            "score".to_owned(),
            score.described("Player score"),
        );
        register_driver_check_in_world(&mut world, "cell_color".to_owned(), cell_color);
        register_driver_check_in_world(&mut world, "echo".to_owned(), echo);
        register_driver_target_in_world(
            &mut world,
            "cell".to_owned(),
            cell.described("Center of a board cell (column, row)"),
        );
        register_driver_target_in_world(&mut world, "origin".to_owned(), origin);
        register_driver_state_in_world::<Mode>(&mut world);
        world
    }

    #[test]
    fn the_reply_has_every_section_and_sorted_checks() {
        let mut world = world_with_everything();
        let reply = list(&mut world, None).expect("the list should work");
        for key in [
            "checks",
            "targets",
            "states",
            "named_entities",
            "named_entities_omitted",
        ] {
            assert!(reply.get(key).is_some(), "missing {key}");
        }
        let names: Vec<&str> = reply["checks"]
            .as_array()
            .expect("checks is an array")
            .iter()
            .filter_map(|entry| entry["name"].as_str())
            .collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted);
        assert_eq!(
            entry(&reply["checks"], "score"),
            &json!({"name":"score","source":"game","takes":null,"takes_arguments":false,
                    "description":"Player score"})
        );
        assert_eq!(
            entry(&reply["checks"], "cell_color"),
            &json!({"name":"cell_color","source":"game","takes":"Cell","takes_arguments":true,
                    "description":null})
        );
        assert_eq!(
            entry(&reply["checks"], "echo")["takes"],
            json!("Value"),
            "In<Value> takes Value"
        );
        assert_eq!(
            entry(&reply["checks"], "Mode"),
            &json!({"name":"Mode","source":"state","takes":null,"takes_arguments":false,
                    "description":"current Mode"})
        );
        let resource = entry(&reply["checks"], "resource");
        assert_eq!(resource["source"], "built_in");
        assert_eq!(resource["takes"], Value::Null);
        assert_eq!(resource["takes_arguments"], true);
        assert!(resource["description"].is_string());
        assert_eq!(
            entry(&reply["targets"], "cell")["description"],
            "Center of a board cell (column, row)"
        );
        assert_eq!(entry(&reply["targets"], "cell")["takes"], "Cell");
        assert_eq!(entry(&reply["targets"], "origin")["takes"], Value::Null);
    }

    #[test]
    fn a_described_built_in_check_keeps_its_description() {
        let mut world = World::new();
        register_built_in_check_in_world(&mut world, "five", score.described("Five"));
        let reply = list(&mut world, Some(json!({"only": "checks"}))).expect("list works");
        assert_eq!(
            entry(&reply["checks"], "five"),
            &json!({"name":"five","source":"built_in","takes":null,"takes_arguments":false,
                    "description":"Five"})
        );
    }

    #[test]
    fn only_returns_just_that_section() {
        let mut world = world_with_everything();
        let reply = list(&mut world, Some(json!({"only": "targets"}))).expect("list works");
        let keys: Vec<&String> = reply.as_object().expect("an object").keys().collect();
        assert_eq!(keys, vec!["save_hooks", "targets"]);
        let reply = list(&mut world, Some(json!({"only": "named_entities"}))).expect("list works");
        assert!(reply.get("named_entities").is_some());
        assert!(reply.get("checks").is_none());
        let empty = list(&mut world, Some(json!({}))).expect("an empty object lists everything");
        assert!(empty.get("checks").is_some());
    }

    fn echo_method(In(parameters): In<Option<Value>>) -> BrpResult {
        Ok(parameters.unwrap_or(Value::Null))
    }

    fn accept_path(In(_path): In<std::path::PathBuf>) -> Result<(), String> {
        Ok(())
    }

    #[test]
    fn the_commands_section_lists_every_script_command_with_an_example() {
        let mut world = world_with_everything();
        let reply = list(&mut world, Some(json!({"only": "commands"}))).expect("list works");
        let commands = reply["commands"].as_array().expect("commands is an array");
        assert_eq!(commands.len(), command_listings().len());
        assert_eq!(commands[0]["name"], "key_down");
        assert_eq!(
            entry(&reply["commands"], "drag"),
            &json!({
                "name": "drag",
                "fields": [
                    {"name": "from", "required": true, "positional": true},
                    {"name": "to", "required": false, "positional": true},
                    {"name": "by", "required": false, "positional": false},
                    {"name": "button", "required": false, "positional": false},
                    {"name": "frames", "required": false, "positional": false},
                ],
                "example": "drag [10, 20] [200, 20] frames=30 button=Right",
            })
        );
        assert_eq!(entry(&reply["commands"], "quit")["fields"], json!([]));
    }

    #[test]
    fn the_methods_section_lists_game_methods_sorted_with_descriptions() {
        let mut app = App::new();
        register_remote_method(
            &mut app,
            "game/score".to_owned(),
            echo_method.described("Score"),
        );
        register_remote_method(&mut app, "game/reset".to_owned(), echo_method);
        register_remote_method(
            &mut app,
            "drive/mine".to_owned(),
            echo_method.described("No"),
        );
        let piped = echo_method.pipe(|In(result): In<BrpResult>| result);
        register_remote_method(&mut app, "game/piped".to_owned(), piped);
        let reply = list(app.world_mut(), Some(json!({"only": "methods"}))).expect("list works");
        assert_eq!(
            reply["methods"],
            json!([
                {"name": "game/piped", "description": null},
                {"name": "game/reset", "description": null},
                {"name": "game/score", "description": "Score"},
            ])
        );
        let mut empty = World::new();
        let reply = list(&mut empty, Some(json!({"only": "methods"}))).expect("list works");
        assert_eq!(reply["methods"], json!([]));
    }

    #[test]
    fn save_hooks_is_always_present_and_true_after_add_save_hooks() {
        let mut app = App::new();
        let reply = list(app.world_mut(), Some(json!({"only": "checks"}))).expect("list works");
        assert_eq!(reply["save_hooks"], json!(false));
        app.add_save_hooks(accept_path, accept_path);
        let reply = list(app.world_mut(), None).expect("list works");
        assert_eq!(reply["save_hooks"], json!(true));
        let reply = list(app.world_mut(), Some(json!({"only": "states"}))).expect("list works");
        assert_eq!(reply["save_hooks"], json!(true));
    }

    #[test]
    fn the_full_reply_has_the_new_sections() {
        let mut world = world_with_everything();
        let reply = list(&mut world, None).expect("list works");
        for key in ["commands", "methods", "save_hooks"] {
            assert!(reply.get(key).is_some(), "missing {key}");
        }
    }

    #[test]
    fn bad_params_name_the_allowed_values() {
        let mut world = world_with_everything();
        for parameters in [
            json!({"only": "nope"}),
            json!({"only": 3}),
            json!({"other": 1}),
            json!("checks"),
        ] {
            let error = list(&mut world, Some(parameters)).expect_err("these params are bad");
            assert_eq!(error.code, error_codes::INVALID_PARAMS);
            assert!(
                error.message.contains("\"named_entities\""),
                "{}",
                error.message
            );
        }
    }

    #[test]
    fn states_show_current_and_values_when_reflected() {
        let mut world = world_with_everything();
        register_driver_state_in_world::<Unregistered>(&mut world);
        let reply = list(&mut world, Some(json!({"only": "states"}))).expect("list works");
        assert_eq!(
            entry(&reply["states"], "Mode"),
            &json!({"name":"Mode","current":null,"values":["Menu","Playing"]})
        );
        assert_eq!(
            entry(&reply["states"], "Unregistered"),
            &json!({"name":"Unregistered","current":null,"values":null})
        );
        world.insert_resource(State::new(Mode::Playing));
        let reply = list(&mut world, Some(json!({"only": "states"}))).expect("list works");
        assert_eq!(entry(&reply["states"], "Mode")["current"], "Playing");
        let _ = Unregistered::Only;
    }

    #[test]
    fn named_entities_include_disabled_ones_and_the_parent_name() {
        let mut world = World::new();
        let parent = world.spawn(Name::new("Menu Root")).id();
        let child = world.spawn((Name::new("Start"), ChildOf(parent))).id();
        let hidden = world.spawn((Name::new("Hidden"), Disabled)).id();
        let reply = list(&mut world, Some(json!({"only": "named_entities"}))).expect("list works");
        assert_eq!(reply["named_entities_omitted"], 0);
        assert_eq!(
            entry(&reply["named_entities"], "Start"),
            &json!({"name":"Start","entity":child.to_bits(),"parent":"Menu Root","disabled":false,
                    "components":["ChildOf"],"components_omitted":0})
        );
        assert_eq!(
            entry(&reply["named_entities"], "Hidden"),
            &json!({"name":"Hidden","entity":hidden.to_bits(),"parent":null,"disabled":true,
                    "components":["Disabled"],"components_omitted":0})
        );
    }

    #[derive(Component)]
    struct Zebra;

    #[derive(Component)]
    struct Apple;

    #[test]
    fn a_named_entity_row_lists_its_components_sorted_without_name() {
        let mut world = World::new();
        world.spawn((Name::new("Fruit"), Zebra, Apple));
        let reply = list(&mut world, Some(json!({"only": "named_entities"}))).expect("list works");
        assert_eq!(
            entry(&reply["named_entities"], "Fruit")["components"],
            json!(["Apple", "Zebra"])
        );
        assert_eq!(
            entry(&reply["named_entities"], "Fruit")["components_omitted"],
            json!(0)
        );
    }

    #[test]
    fn component_names_are_cut_at_eight_with_a_count_of_the_rest() {
        let labels: Vec<ComponentLabel> = ["k", "b", "a", "j", "c", "i", "d", "h", "e", "g", "f"]
            .into_iter()
            .map(|short| (format!("game::{short}"), short.to_owned()))
            .collect();
        let (names, omitted) = limited_component_names(labels);
        assert_eq!(names, ["a", "b", "c", "d", "e", "f", "g", "h"]);
        assert_eq!(omitted, 3);
        let few = vec![
            ("game::b".to_owned(), "b".to_owned()),
            ("game::a".to_owned(), "a".to_owned()),
        ];
        assert_eq!(
            limited_component_names(few),
            (vec!["a".to_owned(), "b".to_owned()], 0)
        );
        assert_eq!(limited_component_names(Vec::new()), (Vec::new(), 0));
    }

    #[test]
    fn the_games_own_components_come_before_bevys() {
        let label = |path: &str, short: &str| (path.to_owned(), short.to_owned());
        let mut labels = vec![
            label("bevy_ui::BackgroundColor", "BackgroundColor"),
            label("bevy::ui::Node", "Node"),
            label("my_game::ToggleButton", "ToggleButton"),
            label("bevy_ecs::ChildOf", "ChildOf"),
            label("my_game::DraggableSquare", "DraggableSquare"),
        ];
        assert_eq!(
            limited_component_names(labels.clone()).0,
            [
                "DraggableSquare",
                "ToggleButton",
                "BackgroundColor",
                "ChildOf",
                "Node"
            ]
        );
        for number in 0..8 {
            labels.push(label("bevy_ui::Filler", &format!("Filler{number}")));
        }
        let (shown, omitted) = limited_component_names(labels);
        assert_eq!(shown.len(), 8);
        assert_eq!(shown[..2], ["DraggableSquare", "ToggleButton"]);
        assert_eq!(omitted, 5);
    }

    #[test]
    fn a_missing_debug_name_is_recognized() {
        assert!("<Enable the debug feature to see the name>".starts_with(MISSING_DEBUG_NAME_START));
    }

    #[test]
    fn the_named_entity_cap_counts_what_it_leaves_out() {
        let mut world = World::new();
        let rows: Vec<NamedRow> = ["c", "a", "b", "a"]
            .into_iter()
            .map(|name| NamedRow {
                entity: world.spawn_empty().id(),
                name: name.to_owned(),
                parent: None,
                disabled: false,
            })
            .collect();
        let summarized = std::cell::Cell::new(0);
        let (entries, omitted) = named_entities_json(rows, 3, |_| {
            summarized.set(summarized.get() + 1);
            (Vec::new(), 0)
        });
        assert_eq!(omitted, 1);
        assert_eq!(
            summarized.get(),
            3,
            "components are read for the kept rows only"
        );
        let names: Vec<&str> = entries
            .as_array()
            .expect("an array")
            .iter()
            .filter_map(|entry| entry["name"].as_str())
            .collect();
        assert_eq!(names, vec!["a", "a", "b"]);
        assert_eq!(MAXIMUM_NAMED_ENTITIES, 500);
    }
}
