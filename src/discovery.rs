//! Lets a caller ask the running game what it offers: descriptions for checks and targets, and the
//! `drive/list` BRP method that lists checks, targets, states, and named entities.

use std::{
    any::TypeId,
    collections::{BTreeMap, BTreeSet},
};

use bevy::{
    ecs::{
        entity_disabling::Disabled, query::Allow, reflect::AppTypeRegistry,
        system::SystemParamFunction,
    },
    prelude::*,
    reflect::TypeInfo,
    remote::{BrpError, BrpResult, error_codes},
};
use serde_json::{Map, Value, json};

use crate::{
    checks::DriverChecks,
    state_handlers::{RegisteredState, RegisteredStateChecks},
    targets::DriverTargets,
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

const ALLOWED_SECTIONS: &str = "\"checks\", \"targets\", \"states\", or \"named_entities\"";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Checks,
    Targets,
    States,
    NamedEntities,
}

impl Section {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "checks" => Some(Self::Checks),
            "targets" => Some(Self::Targets),
            "states" => Some(Self::States),
            "named_entities" => Some(Self::NamedEntities),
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

/// The first `maximum` rows sorted by name then entity, and how many were left out.
pub(crate) fn named_entities_json(mut rows: Vec<NamedRow>, maximum: usize) -> (Value, usize) {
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
            json!({
                "name": row.name,
                "entity": row.entity.to_bits(),
                "parent": row.parent,
                "disabled": row.disabled,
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

/// The `drive/list` method: what checks, targets, states, and named entities the game offers.
/// An absent registry resource counts as an empty list.
pub(crate) fn list_method(
    In(parameters): In<Option<Value>>,
    checks: Option<Res<DriverChecks>>,
    targets: Option<Res<DriverTargets>>,
    states: Option<Res<RegisteredStateChecks>>,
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
        let (entries, omitted) = named_entities_json(named_rows(&named), MAXIMUM_NAMED_ENTITIES);
        reply.insert("named_entities".to_owned(), entries);
        reply.insert("named_entities_omitted".to_owned(), json!(omitted));
    }
    Ok(Value::Object(reply))
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;
    use crate::{
        checks::{register_built_in_check_in_world, register_driver_check_in_world},
        reflect_read::register_reflect_checks,
        state_handlers::register_driver_state_in_world,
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
        assert_eq!(keys, vec!["targets"]);
        let reply = list(&mut world, Some(json!({"only": "named_entities"}))).expect("list works");
        assert!(reply.get("named_entities").is_some());
        assert!(reply.get("checks").is_none());
        let empty = list(&mut world, Some(json!({}))).expect("an empty object lists everything");
        assert!(empty.get("checks").is_some());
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
            &json!({"name":"Start","entity":child.to_bits(),"parent":"Menu Root","disabled":false})
        );
        assert_eq!(
            entry(&reply["named_entities"], "Hidden"),
            &json!({"name":"Hidden","entity":hidden.to_bits(),"parent":null,"disabled":true})
        );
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
        let (entries, omitted) = named_entities_json(rows, 3);
        assert_eq!(omitted, 1);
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
