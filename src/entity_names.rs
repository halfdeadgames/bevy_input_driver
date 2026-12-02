//! Name-based entity lookup: a script cannot know entity IDs in advance, so a JSON object
//! `{"entity_named": "name"}` is swapped for the ID of the entity with that `Name` right before
//! a call runs.

use std::{
    collections::{BTreeSet, HashMap},
    fmt,
};

use bevy::{ecs::entity_disabling::Disabled, ecs::query::Allow, prelude::*};
use serde::Deserialize;
use serde_json::Value;

use crate::{
    targets::UiTexts,
    text_script::{closest, did_you_mean},
};

/// The only key of a marker object.
const MARKER_KEY: &str = "entity_named";

/// Why a marker could not be swapped for an entity ID.
///
/// The enum is `#[non_exhaustive]`: a `match` outside this crate needs a `_` arm, so new kinds of
/// failure can be added without breaking callers.
#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EntityNameError {
    /// No entity has this name.
    NotFound(String),
    /// No entity has this name, but another name is close to it.
    NotFoundSimilar {
        /// The requested name.
        name: String,
        /// The closest name (or path) that exists.
        suggestion: String,
    },
    /// A path (a name with `/`) matched nothing. The text says which part failed and what exists.
    PathNotFound(String),
    /// A path is malformed, or both its whole-name and its path reading match. The text says
    /// which and what to change.
    BadPath(String),
    /// Several entities have this name.
    SeveralMatches {
        /// The requested name.
        name: String,
        /// How many entities have it.
        count: usize,
    },
    /// The marker's value is not a string.
    NotAString(Value),
}

impl EntityNameError {
    /// Whether the lookup found nothing, as opposed to finding something it cannot use.
    pub(crate) fn is_not_found(&self) -> bool {
        matches!(
            self,
            Self::NotFound(_) | Self::NotFoundSimilar { .. } | Self::PathNotFound(_)
        )
    }
}

impl fmt::Display for EntityNameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(name) => write!(formatter, "no entity named {name:?}"),
            Self::NotFoundSimilar { name, suggestion } => write!(
                formatter,
                "no entity named {name:?}; did you mean {suggestion:?}?"
            ),
            Self::PathNotFound(message) | Self::BadPath(message) => formatter.write_str(message),
            Self::SeveralMatches { name, count } => write!(
                formatter,
                "{count} entities are named {name:?}; give each a unique Name"
            ),
            Self::NotAString(value) => {
                write!(formatter, "entity_named must be a string, got {value}")
            }
        }
    }
}

impl std::error::Error for EntityNameError {}

/// Replaces every `{"entity_named": "name"}` object in `value`, at any depth, with the matching
/// entity's ID as the number `Entity::to_bits`, which is how Bevy serializes an `Entity`.
///
/// An object with other keys next to `entity_named` is left alone. The world is only queried when
/// the value holds a marker, once for all markers. Matching is exact and case-sensitive against
/// `Name`, and includes entities hidden by the `Disabled` component, so a disabled and an enabled
/// entity with one name count as several matches.
///
/// A name with `/` is first tried as a whole name. Otherwise it is a path: the last part is the
/// entity's own `Name`, and each earlier part is the `Name` of an ancestor, nearest first, at any
/// depth. `"Inventory/Slot 0"` is the `Slot 0` somewhere below `Inventory`.
///
/// # Errors
///
/// Returns [`EntityNameError`] when a marker's value is not a string, no entity has the name or
/// path, several do, or a path is malformed or reads two ways.
pub fn resolve_entity_names(world: &mut World, value: &mut Value) -> Result<(), EntityNameError> {
    if contains_marker(value) {
        replace_markers(&NameSnapshot::of(world), value)
    } else {
        Ok(())
    }
}

/// Looks up an entity ID by `Name` or path from a copy of the world's names and parents, taken
/// once so several markers cost one query.
struct NameSnapshot {
    named: Vec<(Entity, String)>,
    parents: HashMap<Entity, Entity>,
    names: HashMap<Entity, String>,
}

impl NameSnapshot {
    fn of(world: &mut World) -> Self {
        let mut named = Vec::new();
        let mut parents = HashMap::new();
        let mut names = HashMap::new();
        for (entity, name, child_of) in world
            .query_filtered::<(Entity, Option<&Name>, Option<&ChildOf>), Allow<Disabled>>()
            .iter(world)
        {
            if let Some(name) = name {
                named.push((entity, name.as_str().to_owned()));
                names.insert(entity, name.as_str().to_owned());
            }
            if let Some(child_of) = child_of {
                parents.insert(entity, child_of.parent());
            }
        }
        Self {
            named,
            parents,
            names,
        }
    }

    fn find(&self, query: &str) -> Result<Vec<Entity>, EntityNameError> {
        let entries: Vec<(Entity, &str)> = self
            .named
            .iter()
            .map(|(entity, name)| (*entity, name.as_str()))
            .collect();
        find_matches(
            &entries,
            &|entity| self.parents.get(&entity).copied(),
            &|entity| self.names.get(&entity).cloned(),
            query,
        )
    }
}

fn marker_value(value: &Value) -> Option<&Value> {
    let map = value.as_object()?;
    if map.len() == 1 {
        map.get(MARKER_KEY)
    } else {
        None
    }
}

fn contains_marker(value: &Value) -> bool {
    if marker_value(value).is_some() {
        return true;
    }
    match value {
        Value::Object(map) => map.values().any(contains_marker),
        Value::Array(items) => items.iter().any(contains_marker),
        _ => false,
    }
}

// serde_json limits parse depth to 128, so plain recursion cannot overflow the stack.
fn replace_markers(index: &NameSnapshot, value: &mut Value) -> Result<(), EntityNameError> {
    if let Some(marker) = marker_value(value) {
        let name = marker
            .as_str()
            .ok_or_else(|| EntityNameError::NotAString(marker.clone()))?
            .to_owned();
        *value = Value::from(find_entity_named(index, &name)?.to_bits());
        return Ok(());
    }
    match value {
        Value::Object(map) => map
            .values_mut()
            .try_for_each(|child| replace_markers(index, child)),
        Value::Array(items) => items
            .iter_mut()
            .try_for_each(|child| replace_markers(index, child)),
        _ => Ok(()),
    }
}

/// Name of the built-in check that tells whether an entity with a given `Name` exists.
pub(crate) const EXISTS_CHECK: &str = "exists";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExistsArguments {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    text: Option<String>,
}

/// The built-in `exists` check: true when at least one entity has exactly this `Name`, or, for a
/// name with `/`, matches this path. The default query filter leaves out `Disabled` entities,
/// unlike the marker lookup, which allows them. Ancestors are walked whether or not they are
/// disabled or named.
///
/// With `text` instead of `name`, it is true when a visible UI text matches (the `ui` feature).
/// Exactly one of `name` and `text` must be given.
///
/// A malformed path, or one that reads two ways, is an error rather than false.
pub(crate) fn check_exists(
    In(arguments): In<Value>,
    names: Query<(Entity, &Name)>,
    graph: Query<(Option<&Name>, Option<&ChildOf>), Allow<Disabled>>,
    texts: UiTexts,
) -> Result<Value, String> {
    let ExistsArguments { name, text } = serde_json::from_value(arguments)
        .map_err(|problem| format!("check {EXISTS_CHECK} has bad arguments: {problem}"))?;
    let name = match (name, text) {
        (Some(name), None) => name,
        (None, Some(text)) => return exists_text(&texts, &text),
        (Some(_), Some(_)) => {
            return Err(format!(
                "check {EXISTS_CHECK} has bad arguments: give exactly one of name or text, not both"
            ));
        }
        (None, None) => {
            return Err(format!(
                "check {EXISTS_CHECK} has bad arguments: give exactly one of name or text"
            ));
        }
    };
    let entries: Vec<(Entity, &str)> = names
        .iter()
        .map(|(entity, entity_name)| (entity, entity_name.as_str()))
        .collect();
    let found = find_matches(
        &entries,
        &|entity| {
            graph
                .get(entity)
                .ok()
                .and_then(|(_, child_of)| child_of.map(ChildOf::parent))
        },
        &|entity| {
            graph
                .get(entity)
                .ok()
                .and_then(|(entity_name, _)| entity_name.map(|found| found.as_str().to_owned()))
        },
        &name,
    );
    match found {
        Ok(_) => Ok(Value::Bool(true)),
        Err(problem) if problem.is_not_found() => Ok(Value::Bool(false)),
        Err(problem) => Err(problem.to_string()),
    }
}

#[cfg(feature = "ui")]
fn exists_text(texts: &UiTexts, text: &str) -> Result<Value, String> {
    Ok(Value::Bool(texts.is_shown(text)))
}

#[cfg(not(feature = "ui"))]
fn exists_text(_texts: &UiTexts, _text: &str) -> Result<Value, String> {
    Err(format!(
        "check {EXISTS_CHECK} cannot look at text: the `ui` feature of bevy_input_driver is off"
    ))
}

fn find_entity_named(index: &NameSnapshot, name: &str) -> Result<Entity, EntityNameError> {
    match index.find(name)?.as_slice() {
        [entity] => Ok(*entity),
        several => Err(EntityNameError::SeveralMatches {
            name: name.to_owned(),
            count: several.len(),
        }),
    }
}

/// Finds a parent entity by id.
pub(crate) type ParentOf<'lookup> = &'lookup dyn Fn(Entity) -> Option<Entity>;
/// Finds an entity's own `Name` by id, for named and unnamed entities alike (unnamed give none).
pub(crate) type NameOf<'lookup> = &'lookup dyn Fn(Entity) -> Option<String>;

/// The one place that turns a name or path into entities, so every lookup follows the same rule.
///
/// 1. An entity whose `Name` equals `query` exactly is the match, even if `query` contains `/`.
/// 2. Otherwise a `query` with `/` is a path. The last part is the entity's own `Name`, each
///    earlier part is an ancestor's `Name`, nearest first, at any depth. Unnamed ancestors and
///    ancestors with other names in between are skipped. Matching is case-sensitive.
/// 3. If both readings match, that is an error, so nothing is picked silently.
///
/// `entries` are the entities that may match (the caller decides about `Disabled`); `parent_of`
/// and `name_of` must also answer for entities outside `entries`. A non-empty list is returned on
/// success, sorted by entity so messages list matches in a stable order.
pub(crate) fn find_matches(
    entries: &[(Entity, &str)],
    parent_of: ParentOf,
    name_of: NameOf,
    query: &str,
) -> Result<Vec<Entity>, EntityNameError> {
    let mut whole: Vec<Entity> = entries
        .iter()
        .filter(|(_, name)| *name == query)
        .map(|(entity, _)| *entity)
        .collect();
    whole.sort_by_key(|entity| (entity.index_u32(), entity.generation().to_bits()));
    if !query.contains('/') {
        return if whole.is_empty() {
            Err(not_found_by_name(entries, query))
        } else {
            Ok(whole)
        };
    }
    let segments: Vec<&str> = query.split('/').collect();
    if segments.iter().any(|segment| segment.is_empty()) {
        return if whole.is_empty() {
            Err(EntityNameError::BadPath(format!(
                "{query:?} is not a valid path: a path is names joined by \"/\", such as \
                 \"Inventory/Slot 0\", and no part may be empty"
            )))
        } else {
            Ok(whole)
        };
    }
    let Some((leaf, ancestors)) = segments.split_last() else {
        return Err(EntityNameError::PathNotFound(format!(
            "{query:?} has no parts to look up"
        )));
    };
    let mut through_path: Vec<Entity> = entries
        .iter()
        .filter(|(_, name)| name == leaf)
        .map(|(entity, _)| *entity)
        .filter(|entity| is_inside(*entity, ancestors, parent_of, name_of))
        .collect();
    through_path.sort_by_key(|entity| (entity.index_u32(), entity.generation().to_bits()));
    match (whole.is_empty(), through_path.is_empty()) {
        (false, true) => Ok(whole),
        (true, false) => Ok(through_path),
        (false, false) => Err(EntityNameError::BadPath(format!(
            "{query:?} is ambiguous: {} named exactly {query:?}, and the path reading matches {}; \
             rename one so only one reading matches",
            list_entities(&whole, parent_of, name_of),
            list_entities(&through_path, parent_of, name_of),
        ))),
        (true, true) => Err(path_not_found(
            entries, parent_of, name_of, query, leaf, ancestors,
        )),
    }
}

/// Whether the ancestors named in `wanted` (root first) appear above `entity`, in that order.
fn is_inside(entity: Entity, wanted: &[&str], parent_of: ParentOf, name_of: NameOf) -> bool {
    let mut current = entity;
    for segment in wanted.iter().rev() {
        loop {
            let Some(parent) = parent_of(current) else {
                return false;
            };
            current = parent;
            if name_of(parent).is_some_and(|name| name == *segment) {
                break;
            }
        }
    }
    true
}

/// The `Name`s of an entity and its named ancestors joined with `/`, root first: what a script
/// writes to pick exactly this entity.
pub(crate) fn named_path(entity: Entity, parent_of: ParentOf, name_of: NameOf) -> String {
    let mut parts: Vec<String> = name_of(entity).into_iter().collect();
    let mut current = entity;
    while let Some(parent) = parent_of(current) {
        parts.extend(name_of(parent));
        current = parent;
    }
    parts.reverse();
    parts.join("/")
}

/// How many entities `list_entities` and the not-found message name before stopping.
const MAXIMUM_LISTED: usize = 5;

fn list_entities(entities: &[Entity], parent_of: ParentOf, name_of: NameOf) -> String {
    let listed: Vec<String> = entities
        .iter()
        .take(MAXIMUM_LISTED)
        .map(|entity| format!("{entity} ({})", named_path(*entity, parent_of, name_of)))
        .collect();
    let hidden = entities.len().saturating_sub(MAXIMUM_LISTED);
    if hidden > 0 {
        format!("{}, and {hidden} more", listed.join(", "))
    } else {
        listed.join(", ")
    }
}

fn not_found_by_name(entries: &[(Entity, &str)], query: &str) -> EntityNameError {
    let names: BTreeSet<&str> = entries.iter().map(|(_, name)| *name).collect();
    match closest(query, names.into_iter()) {
        Some(suggestion) => EntityNameError::NotFoundSimilar {
            name: query.to_owned(),
            suggestion: suggestion.to_owned(),
        },
        None => EntityNameError::NotFound(query.to_owned()),
    }
}

fn path_not_found(
    entries: &[(Entity, &str)],
    parent_of: ParentOf,
    name_of: NameOf,
    query: &str,
    leaf: &str,
    ancestors: &[&str],
) -> EntityNameError {
    let prefix = ancestors.join("/");
    let leaves: Vec<Entity> = entries
        .iter()
        .filter(|(_, name)| *name == leaf)
        .map(|(entity, _)| *entity)
        .collect();
    if leaves.is_empty() {
        let names: BTreeSet<&str> = entries.iter().map(|(_, name)| *name).collect();
        let suggestion = closest(leaf, names.into_iter()).map(|close| format!("{prefix}/{close}"));
        return EntityNameError::PathNotFound(format!(
            "no entity named {leaf:?} inside {prefix:?}{}",
            did_you_mean(suggestion.as_deref())
        ));
    }
    let paths: Vec<String> = leaves
        .iter()
        .map(|entity| named_path(*entity, parent_of, name_of))
        .collect();
    let suggestion = closest(query, paths.iter().map(String::as_str));
    let existing: Vec<String> = paths
        .iter()
        .take(MAXIMUM_LISTED)
        .map(|path| format!("{path:?}"))
        .collect();
    EntityNameError::PathNotFound(format!(
        "no entity named {query:?}: {leaf:?} is not inside {prefix:?}; {leaf:?} exists at {}{}",
        existing.join(", "),
        did_you_mean(suggestion)
    ))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::checks::{CheckError, run_check};

    fn world_with_names(names: &[&'static str]) -> (World, Vec<Entity>) {
        let mut world = World::new();
        let entities = names
            .iter()
            .map(|name| world.spawn(Name::new(*name)).id())
            .collect();
        (world, entities)
    }

    #[test]
    fn a_top_level_marker_becomes_the_entity_bits() {
        let (mut world, entities) = world_with_names(&["Square"]);
        let mut value = json!({"entity_named": "Square"});
        assert_eq!(resolve_entity_names(&mut world, &mut value), Ok(()));
        assert_eq!(value, json!(entities[0].to_bits()));
    }

    #[test]
    fn a_nested_marker_is_replaced() {
        let (mut world, entities) = world_with_names(&["Square"]);
        let mut value = json!({"outer": {"entity": {"entity_named": "Square"}}, "keep": 1});
        assert_eq!(resolve_entity_names(&mut world, &mut value), Ok(()));
        assert_eq!(
            value,
            json!({"outer": {"entity": entities[0].to_bits()}, "keep": 1})
        );
    }

    #[test]
    fn a_marker_inside_an_array_is_replaced() {
        let (mut world, entities) = world_with_names(&["Square"]);
        let mut value = json!([1, {"entity_named": "Square"}]);
        assert_eq!(resolve_entity_names(&mut world, &mut value), Ok(()));
        assert_eq!(value, json!([1, entities[0].to_bits()]));
    }

    #[test]
    fn several_markers_in_one_value_are_all_replaced() {
        let (mut world, entities) = world_with_names(&["A", "B"]);
        let mut value = json!({"first": {"entity_named": "A"}, "list": [{"entity_named": "B"}]});
        assert_eq!(resolve_entity_names(&mut world, &mut value), Ok(()));
        assert_eq!(
            value,
            json!({"first": entities[0].to_bits(), "list": [entities[1].to_bits()]})
        );
    }

    #[test]
    fn no_match_is_an_error() {
        let (mut world, _) = world_with_names(&["Square"]);
        let mut value = json!({"entity_named": "missing"});
        let error =
            resolve_entity_names(&mut world, &mut value).expect_err("no entity has that name");
        assert_eq!(error.to_string(), r#"no entity named "missing""#);
    }

    #[test]
    fn several_matches_report_the_count() {
        let (mut world, _) = world_with_names(&["Square", "Square", "Square"]);
        let mut value = json!({"entity_named": "Square"});
        let error = resolve_entity_names(&mut world, &mut value)
            .expect_err("three entities have that name");
        assert_eq!(
            error.to_string(),
            r#"3 entities are named "Square"; give each a unique Name"#
        );
    }

    #[test]
    fn an_object_with_an_extra_key_is_left_alone() {
        let (mut world, _) = world_with_names(&["Square"]);
        let mut value = json!({"entity_named": "Square", "other": 1});
        let original = value.clone();
        assert_eq!(resolve_entity_names(&mut world, &mut value), Ok(()));
        assert_eq!(value, original);
    }

    #[test]
    fn a_marker_value_that_is_not_a_string_is_an_error() {
        let (mut world, _) = world_with_names(&[]);
        let mut value = json!({"entity_named": 5});
        let error =
            resolve_entity_names(&mut world, &mut value).expect_err("the marker value is a number");
        assert_eq!(error, EntityNameError::NotAString(json!(5)));
        assert_eq!(error.to_string(), "entity_named must be a string, got 5");
    }

    #[test]
    fn a_value_without_markers_is_unchanged() {
        let (mut world, _) = world_with_names(&[]);
        let mut value = json!({"a": [1, "x", null], "b": {"c": true}});
        let original = value.clone();
        assert_eq!(resolve_entity_names(&mut world, &mut value), Ok(()));
        assert_eq!(value, original);
    }

    #[test]
    fn matching_is_case_sensitive() {
        let (mut world, _) = world_with_names(&["Square"]);
        let mut value = json!({"entity_named": "square"});
        let error = resolve_entity_names(&mut world, &mut value).expect_err("the case differs");
        assert_eq!(
            error,
            EntityNameError::NotFoundSimilar {
                name: "square".to_owned(),
                suggestion: "Square".to_owned()
            }
        );
        assert_eq!(
            error.to_string(),
            r#"no entity named "square"; did you mean "Square"?"#
        );
    }

    #[test]
    fn a_disabled_entity_is_found() {
        let (mut world, entities) = world_with_names(&["Hidden"]);
        world.entity_mut(entities[0]).insert(Disabled);
        let mut value = json!({"entity_named": "Hidden"});
        assert_eq!(resolve_entity_names(&mut world, &mut value), Ok(()));
        assert_eq!(value, json!(entities[0].to_bits()));
    }

    #[test]
    fn a_disabled_and_an_enabled_entity_with_one_name_are_several_matches() {
        let (mut world, entities) = world_with_names(&["Twin", "Twin"]);
        world.entity_mut(entities[0]).insert(Disabled);
        let mut value = json!({"entity_named": "Twin"});
        let error =
            resolve_entity_names(&mut world, &mut value).expect_err("two entities have that name");
        assert_eq!(
            error,
            EntityNameError::SeveralMatches {
                name: "Twin".to_owned(),
                count: 2
            }
        );
    }

    fn exists_world(names: &[&'static str]) -> World {
        let (mut world, _) = world_with_names(names);
        crate::reflect_read::register_reflect_checks(&mut world);
        world
    }

    fn exists(world: &mut World, arguments: Value) -> Result<Value, CheckError> {
        run_check(world, EXISTS_CHECK, arguments)
    }

    #[test]
    fn exists_is_true_for_a_present_name() {
        let mut world = exists_world(&["Menu Root"]);
        assert_eq!(
            exists(&mut world, json!({"name": "Menu Root"})),
            Ok(json!(true))
        );
    }

    #[test]
    fn exists_is_false_for_an_absent_name() {
        let mut world = exists_world(&["Menu Root"]);
        assert_eq!(
            exists(&mut world, json!({"name": "menu root"})),
            Ok(json!(false))
        );
    }

    #[test]
    fn exists_is_true_for_several_matches() {
        let mut world = exists_world(&["Twin", "Twin"]);
        assert_eq!(exists(&mut world, json!({"name": "Twin"})), Ok(json!(true)));
    }

    #[test]
    fn exists_is_false_for_a_disabled_entity() {
        let mut world = exists_world(&[]);
        world.spawn((Name::new("Hidden"), Disabled));
        assert_eq!(
            exists(&mut world, json!({"name": "Hidden"})),
            Ok(json!(false))
        );
    }

    #[cfg(feature = "ui")]
    #[test]
    fn exists_text_is_true_for_visible_text_and_false_otherwise() {
        use bevy::{text::TextSpan, ui::widget::Text};
        let mut world = exists_world(&[]);
        let text = world
            .spawn((Text::new("New "), InheritedVisibility::VISIBLE))
            .id();
        world.spawn((TextSpan::new("Game "), ChildOf(text)));
        world.spawn((Text::new("Secret"), InheritedVisibility::HIDDEN));
        assert_eq!(
            exists(&mut world, json!({"text": "New Game"})),
            Ok(json!(true))
        );
        assert_eq!(
            exists(&mut world, json!({"text": "new game"})),
            Ok(json!(false))
        );
        assert_eq!(
            exists(&mut world, json!({"text": "Secret"})),
            Ok(json!(false))
        );
    }

    #[test]
    fn exists_needs_exactly_one_of_name_and_text() {
        let mut world = exists_world(&["Menu Root"]);
        for arguments in [json!({}), json!({"name": "Menu Root", "text": "Menu Root"})] {
            let result = exists(&mut world, arguments);
            assert!(
                matches!(&result, Err(CheckError::Failed(message))
                    if message.contains("give exactly one of name or text")),
                "unexpected result {result:?}"
            );
        }
    }

    #[test]
    fn exists_rejects_bad_arguments() {
        let mut world = exists_world(&["Menu Root"]);
        for arguments in [
            json!({}),
            json!({"name": 5}),
            json!({"name": "Menu Root", "extra": 1}),
        ] {
            let result = exists(&mut world, arguments);
            assert!(
                matches!(&result, Err(CheckError::Failed(message))
                    if message.contains("check exists has bad arguments")),
                "unexpected result {result:?}"
            );
        }
    }

    /// Spawns `name` under `parent` (or at the root) and returns its ID.
    fn spawn_named(world: &mut World, name: &'static str, parent: Option<Entity>) -> Entity {
        let entity = world.spawn(Name::new(name)).id();
        if let Some(parent) = parent {
            world.entity_mut(entity).insert(ChildOf(parent));
        }
        entity
    }

    fn resolve(world: &mut World, name: &str) -> Result<Value, EntityNameError> {
        let mut value = json!({"entity_named": name});
        resolve_entity_names(world, &mut value).map(|()| value)
    }

    #[test]
    fn a_whole_name_with_a_slash_is_the_lookup() {
        let mut world = World::new();
        let entity = spawn_named(&mut world, "A/B", None);
        assert_eq!(resolve(&mut world, "A/B"), Ok(json!(entity.to_bits())));
    }

    #[test]
    fn a_path_picks_the_child_of_the_named_parent() {
        let mut world = World::new();
        let inventory = spawn_named(&mut world, "Inventory", None);
        let shop = spawn_named(&mut world, "Shop", None);
        let wanted = spawn_named(&mut world, "Slot 0", Some(inventory));
        spawn_named(&mut world, "Slot 0", Some(shop));
        assert_eq!(
            resolve(&mut world, "Inventory/Slot 0"),
            Ok(json!(wanted.to_bits()))
        );
    }

    #[test]
    fn a_path_skips_unnamed_and_other_named_ancestors() {
        let mut world = World::new();
        let inventory = spawn_named(&mut world, "Inventory", None);
        let unnamed = world.spawn(ChildOf(inventory)).id();
        let grid = spawn_named(&mut world, "Grid", Some(unnamed));
        let wanted = spawn_named(&mut world, "Slot 0", Some(grid));
        assert_eq!(
            resolve(&mut world, "Inventory/Slot 0"),
            Ok(json!(wanted.to_bits()))
        );
        assert_eq!(
            resolve(&mut world, "Inventory/Grid/Slot 0"),
            Ok(json!(wanted.to_bits()))
        );
    }

    #[test]
    fn path_parts_must_appear_in_order_from_the_nearest_ancestor() {
        let mut world = World::new();
        let menu = spawn_named(&mut world, "Menu", None);
        let inventory = spawn_named(&mut world, "Inventory", Some(menu));
        let wanted = spawn_named(&mut world, "Slot 0", Some(inventory));
        assert_eq!(
            resolve(&mut world, "Menu/Inventory/Slot 0"),
            Ok(json!(wanted.to_bits()))
        );
        let error = resolve(&mut world, "Inventory/Menu/Slot 0").expect_err("wrong order");
        assert!(error.is_not_found(), "{error}");
    }

    #[test]
    fn several_path_matches_are_counted() {
        let mut world = World::new();
        let inventory = spawn_named(&mut world, "Inventory", None);
        let row = spawn_named(&mut world, "Row", Some(inventory));
        spawn_named(&mut world, "Slot 0", Some(inventory));
        spawn_named(&mut world, "Slot 0", Some(row));
        assert_eq!(
            resolve(&mut world, "Inventory/Slot 0"),
            Err(EntityNameError::SeveralMatches {
                name: "Inventory/Slot 0".to_owned(),
                count: 2
            })
        );
    }

    #[test]
    fn a_whole_name_and_a_path_that_both_match_are_an_error() {
        let mut world = World::new();
        spawn_named(&mut world, "A/B", None);
        let parent = spawn_named(&mut world, "A", None);
        spawn_named(&mut world, "B", Some(parent));
        let error = resolve(&mut world, "A/B").expect_err("two readings");
        assert!(matches!(error, EntityNameError::BadPath(_)), "{error}");
        assert!(
            error.to_string().contains("ambiguous") && error.to_string().contains("(A/B)"),
            "{error}"
        );
    }

    #[test]
    fn a_path_without_a_match_names_the_failed_part_and_suggests() {
        let mut world = World::new();
        let inventory = spawn_named(&mut world, "Inventory", None);
        spawn_named(&mut world, "Slot 0", Some(inventory));
        let missing_leaf = resolve(&mut world, "Inventory/Slot 9").expect_err("no such leaf");
        assert_eq!(
            missing_leaf.to_string(),
            r#"no entity named "Slot 9" inside "Inventory"; did you mean "Inventory/Slot 0"?"#
        );
        let wrong_parent = resolve(&mut world, "Inventry/Slot 0").expect_err("no such parent");
        assert!(
            wrong_parent
                .to_string()
                .ends_with(r#"; did you mean "Inventory/Slot 0"?"#),
            "{wrong_parent}"
        );
        assert!(wrong_parent.is_not_found());
    }

    #[test]
    fn an_empty_path_part_is_an_error() {
        let mut world = World::new();
        spawn_named(&mut world, "Slot 0", None);
        for query in ["/Slot 0", "Inventory/", "A//B"] {
            let error = resolve(&mut world, query).expect_err("empty part");
            assert!(matches!(error, EntityNameError::BadPath(_)), "{error}");
            assert!(error.to_string().contains("no part may be empty"));
        }
    }

    #[test]
    fn a_disabled_entity_is_found_through_a_path() {
        let mut world = World::new();
        let inventory = spawn_named(&mut world, "Inventory", None);
        let hidden = spawn_named(&mut world, "Slot 0", Some(inventory));
        world.entity_mut(hidden).insert(Disabled);
        assert_eq!(
            resolve(&mut world, "Inventory/Slot 0"),
            Ok(json!(hidden.to_bits()))
        );
    }

    #[test]
    fn a_marker_without_a_match_suggests_a_close_name() {
        let mut world = World::new();
        spawn_named(&mut world, "Start", None);
        let error = resolve(&mut world, "Strat").expect_err("typo");
        assert_eq!(
            error.to_string(),
            r#"no entity named "Strat"; did you mean "Start"?"#
        );
    }

    #[test]
    fn exists_follows_paths() {
        let mut world = exists_world(&[]);
        let inventory = spawn_named(&mut world, "Inventory", None);
        let unnamed = world.spawn(ChildOf(inventory)).id();
        spawn_named(&mut world, "Slot 0", Some(unnamed));
        assert_eq!(
            exists(&mut world, json!({"name": "Inventory/Slot 0"})),
            Ok(json!(true))
        );
        assert_eq!(
            exists(&mut world, json!({"name": "Shop/Slot 0"})),
            Ok(json!(false))
        );
        let error = exists(&mut world, json!({"name": "Inventory/"}));
        assert!(
            matches!(&error, Err(CheckError::Failed(message)) if message.contains("not a valid path")),
            "unexpected result {error:?}"
        );
    }

    #[test]
    fn exists_is_false_for_a_disabled_entity_found_by_path() {
        let mut world = exists_world(&[]);
        let inventory = spawn_named(&mut world, "Inventory", None);
        let slot = spawn_named(&mut world, "Slot 0", Some(inventory));
        world.entity_mut(slot).insert(Disabled);
        assert_eq!(
            exists(&mut world, json!({"name": "Inventory/Slot 0"})),
            Ok(json!(false))
        );
    }

    #[test]
    fn a_name_with_a_newline_cannot_break_the_message() {
        let error = EntityNameError::NotFound("a\nb".to_owned());
        assert_eq!(error.to_string(), r#"no entity named "a\nb""#);
    }
}
