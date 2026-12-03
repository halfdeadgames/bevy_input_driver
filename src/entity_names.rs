//! Name-based entity lookup: a script cannot know entity IDs in advance, so a JSON object
//! `{"entity_named": "name"}` is swapped for the ID of the entity with that `Name` right before
//! a call runs.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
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
    NotFound {
        /// The requested name.
        name: String,
        /// The names that exist: sorted, without repeats, at most ten. The message cuts each to
        /// 40 characters.
        existing: Vec<String>,
        /// How many different names exist, so the message can say how many it left out.
        existing_total: usize,
    },
    /// No entity has this name, but another name is close to it.
    NotFoundSimilar {
        /// The requested name.
        name: String,
        /// The closest name (or path) that exists.
        suggestion: String,
        /// The names that exist: sorted, without repeats, at most ten. The message cuts each to
        /// 40 characters.
        existing: Vec<String>,
        /// How many different names exist, so the message can say how many it left out.
        existing_total: usize,
    },
    /// A path (a name with `/`) matched nothing. The text says which part failed and what exists.
    PathNotFound(String),
    /// A name with `/` has an empty part and no entity has the whole name. Counts as not found,
    /// so a visible-text lookup may still match the text. The text explains the path rule.
    EmptyPathPart(String),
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
            Self::NotFound { .. }
                | Self::NotFoundSimilar { .. }
                | Self::PathNotFound(_)
                | Self::EmptyPathPart(_)
        )
    }
}

impl fmt::Display for EntityNameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound {
                name,
                existing,
                existing_total,
            } => write!(
                formatter,
                "no entity named {name:?} (named entities now: {})",
                existing_names_text(existing, *existing_total)
            ),
            Self::NotFoundSimilar {
                name,
                suggestion,
                existing,
                existing_total,
            } => write!(
                formatter,
                "no entity named {name:?}; did you mean {suggestion:?}? (named entities now: {})",
                existing_names_text(existing, *existing_total)
            ),
            Self::PathNotFound(message) | Self::EmptyPathPart(message) | Self::BadPath(message) => {
                formatter.write_str(message)
            }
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
        // A typo such as "Inventory/" must fail the check, not quietly pass an "is gone" test.
        Err(problem @ EntityNameError::EmptyPathPart(_)) => Err(problem.to_string()),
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

/// Name of the built-in check that tells whether the entity with a given `Name` is visible.
pub(crate) const VISIBLE_CHECK: &str = "visible";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VisibleArguments {
    name: String,
}

/// Every entity, named or not, with what the `visible` check reads. `Disabled` entities are
/// included so a disabled match answers false instead of looking absent.
type VisibleEntities<'world, 'state> = Query<
    'world,
    'state,
    (
        Entity,
        Option<&'static Name>,
        Option<&'static ChildOf>,
        Option<&'static InheritedVisibility>,
        Has<Disabled>,
    ),
    Allow<Disabled>,
>;

/// The UI nodes, which `visible` reads for `Display::None`. Without the `ui` feature this is `()`
/// and only `InheritedVisibility` counts.
#[cfg(feature = "ui")]
type DisplayNodes<'world, 'state> = Query<'world, 'state, &'static bevy::ui::Node, Allow<Disabled>>;
#[cfg(not(feature = "ui"))]
type DisplayNodes<'world, 'state> = ();

/// True when the entity or an ancestor is a node with `Display::None`, the rule a click uses.
#[cfg(feature = "ui")]
fn inside_display_none(nodes: &DisplayNodes, entities: &VisibleEntities, entity: Entity) -> bool {
    let mut current = Some(entity);
    while let Some(next) = current {
        if nodes
            .get(next)
            .is_ok_and(|node| node.display == bevy::ui::Display::None)
        {
            return true;
        }
        current = entities
            .get(next)
            .ok()
            .and_then(|(_, _, child_of, _, _)| child_of.map(ChildOf::parent));
    }
    false
}

#[cfg(not(feature = "ui"))]
fn inside_display_none(
    _nodes: &DisplayNodes,
    _entities: &VisibleEntities,
    _entity: Entity,
) -> bool {
    false
}

/// The built-in `visible` check: true when the one entity with this `Name` (or path, as in
/// `exists`) is visible in the hierarchy, which is what `InheritedVisibility` says, and neither it
/// nor an ancestor is a UI node with `Display::None` (the `ui` feature). A disabled entity is not
/// visible. Visibility is worked out each frame, so it is right only after the first drawn frame.
///
/// A name nothing has, or several entities have, is an error that lists the names that exist. An
/// entity without `InheritedVisibility` is an error too, since it has no visibility to report.
pub(crate) fn check_visible(
    In(arguments): In<Value>,
    entities: VisibleEntities,
    nodes: DisplayNodes,
) -> Result<Value, String> {
    let VisibleArguments { name } = serde_json::from_value(arguments)
        .map_err(|problem| format!("check {VISIBLE_CHECK} has bad arguments: {problem}"))?;
    let entries: Vec<(Entity, &str)> = entities
        .iter()
        .filter_map(|(entity, entity_name, _, _, _)| {
            entity_name.map(|found| (entity, found.as_str()))
        })
        .collect();
    let matches = find_matches(
        &entries,
        &|entity| {
            entities
                .get(entity)
                .ok()
                .and_then(|(_, _, child_of, _, _)| child_of.map(ChildOf::parent))
        },
        &|entity| {
            entities
                .get(entity)
                .ok()
                .and_then(|(_, entity_name, _, _, _)| {
                    entity_name.map(|found| found.as_str().to_owned())
                })
        },
        &name,
    )
    .map_err(|problem| problem.to_string())?;
    let [entity] = matches.as_slice() else {
        return Err(EntityNameError::SeveralMatches {
            name,
            count: matches.len(),
        }
        .to_string());
    };
    let (_, _, _, visibility, disabled) = entities
        .get(*entity)
        .map_err(|problem| format!("entity {name:?} disappeared while it was read: {problem}"))?;
    if disabled || inside_display_none(&nodes, &entities, *entity) {
        return Ok(Value::Bool(false));
    }
    let visibility = visibility.ok_or_else(|| {
        format!("entity {name:?} has no visibility (no InheritedVisibility component)")
    })?;
    Ok(Value::Bool(visibility.get()))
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
            Err(EntityNameError::EmptyPathPart(format!(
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

/// How many names a not-found message lists before it says "and N more".
pub(crate) const MAXIMUM_LISTED_NAMES: usize = 10;

/// The longest name a not-found list shows whole.
const MAXIMUM_LISTED_NAME_CHARACTERS: usize = 40;

/// The text on one line, cut to its first 40 characters plus `...` when longer, so one long text
/// cannot fill a not-found message.
pub(crate) fn shortened_for_list(text: &str) -> String {
    let one_line = text.replace(['\r', '\n'], " ");
    match one_line.char_indices().nth(MAXIMUM_LISTED_NAME_CHARACTERS) {
        None => one_line,
        Some((cut, _)) => format!("{}...", &one_line[..cut]),
    }
}

/// The names sorted, without repeats, cut to [`MAXIMUM_LISTED_NAMES`], and joined for a one-line
/// message: `A, B, and 3 more`, or `none` when there are no names.
#[cfg(feature = "ui")]
pub(crate) fn listed_names_text(mut names: Vec<String>) -> String {
    names.sort_unstable();
    names.dedup();
    if names.is_empty() {
        return "none".to_owned();
    }
    let hidden = names.len().saturating_sub(MAXIMUM_LISTED_NAMES);
    names.truncate(MAXIMUM_LISTED_NAMES);
    let listed = names.join(", ");
    if hidden > 0 {
        format!("{listed}, and {hidden} more")
    } else {
        listed
    }
}

/// The names formatted for a not-found message: each cut to 40 characters, then `and N more` for
/// the `total` names that are not in the list, or `none` when no name exists.
fn existing_names_text(existing: &[String], total: usize) -> String {
    if existing.is_empty() {
        return "none".to_owned();
    }
    let listed: Vec<String> = existing
        .iter()
        .map(|name| shortened_for_list(name))
        .collect();
    let hidden = total.saturating_sub(existing.len());
    if hidden > 0 {
        format!("{}, and {hidden} more", listed.join(", "))
    } else {
        listed.join(", ")
    }
}

// A wait_until can fail on every frame, so this keeps only the ten smallest names while it counts
// the different ones, instead of sorting them all.
fn not_found_by_name(entries: &[(Entity, &str)], query: &str) -> EntityNameError {
    let mut different: HashSet<&str> = HashSet::new();
    let mut smallest: BTreeSet<&str> = BTreeSet::new();
    for (_, name) in entries {
        if different.insert(*name) {
            smallest.insert(*name);
            if smallest.len() > MAXIMUM_LISTED_NAMES {
                smallest.pop_last();
            }
        }
    }
    let existing: Vec<String> = smallest.iter().map(|name| (*name).to_owned()).collect();
    let existing_total = different.len();
    match closest(query, entries.iter().map(|(_, name)| *name)) {
        Some(suggestion) => EntityNameError::NotFoundSimilar {
            name: query.to_owned(),
            suggestion: suggestion.to_owned(),
            existing,
            existing_total,
        },
        None => EntityNameError::NotFound {
            name: query.to_owned(),
            existing,
            existing_total,
        },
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
        assert_eq!(
            error.to_string(),
            r#"no entity named "missing" (named entities now: Square)"#
        );
    }

    #[test]
    fn a_missing_name_lists_up_to_ten_sorted_names_then_how_many_more() {
        let names = ["k", "j", "i", "h", "g", "f", "e", "d", "c", "b", "a", "a"];
        let (mut world, _) = world_with_names(&names);
        let mut value = json!({"entity_named": "zzzzzz"});
        let error = resolve_entity_names(&mut world, &mut value).expect_err("no such name");
        assert_eq!(
            error.to_string(),
            r#"no entity named "zzzzzz" (named entities now: a, b, c, d, e, f, g, h, i, j, and 1 more)"#
        );
    }

    #[test]
    fn a_missing_name_keeps_the_ten_smallest_names_and_the_total() {
        let names = ["k", "j", "i", "h", "g", "f", "e", "d", "c", "b", "a", "a"];
        let (mut world, _) = world_with_names(&names);
        let mut value = json!({"entity_named": "zzzzzz"});
        let error = resolve_entity_names(&mut world, &mut value).expect_err("no such name");
        assert_eq!(
            error,
            EntityNameError::NotFound {
                name: "zzzzzz".to_owned(),
                existing: ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"]
                    .map(str::to_owned)
                    .to_vec(),
                existing_total: 11,
            }
        );
    }

    #[test]
    fn a_long_text_in_a_list_is_cut_to_forty_characters() {
        let long = "x".repeat(150);
        assert_eq!(shortened_for_list(&long), format!("{}...", "x".repeat(40)));
        let exact = "y".repeat(40);
        assert_eq!(shortened_for_list(&exact), exact);
        assert_eq!(shortened_for_list("a\nb"), "a b");
        let (mut world, _) = world_with_names(&[]);
        world.spawn(Name::new(long));
        let mut value = json!({"entity_named": "zzzzzz"});
        let error = resolve_entity_names(&mut world, &mut value).expect_err("no such name");
        assert!(
            error
                .to_string()
                .ends_with(&format!("(named entities now: {}...)", "x".repeat(40))),
            "{error}"
        );
    }

    #[test]
    fn a_missing_name_with_no_entities_says_none() {
        let (mut world, _) = world_with_names(&[]);
        let mut value = json!({"entity_named": "x"});
        let error = resolve_entity_names(&mut world, &mut value).expect_err("no such name");
        assert_eq!(
            error.to_string(),
            r#"no entity named "x" (named entities now: none)"#
        );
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
                suggestion: "Square".to_owned(),
                existing: vec!["Square".to_owned()],
                existing_total: 1
            }
        );
        assert_eq!(
            error.to_string(),
            r#"no entity named "square"; did you mean "Square"? (named entities now: Square)"#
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
            assert!(
                matches!(error, EntityNameError::EmptyPathPart(_)),
                "{error}"
            );
            assert!(error.is_not_found());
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
            r#"no entity named "Strat"; did you mean "Start"? (named entities now: Start)"#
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
        let error = EntityNameError::NotFound {
            name: "a\nb".to_owned(),
            existing: Vec::new(),
            existing_total: 0,
        };
        assert_eq!(
            error.to_string(),
            r#"no entity named "a\nb" (named entities now: none)"#
        );
    }

    fn visible(world: &mut World, name: &str) -> Result<Value, CheckError> {
        run_check(world, VISIBLE_CHECK, json!({"name": name}))
    }

    #[test]
    fn visible_reads_the_inherited_visibility_of_the_named_entity() {
        let mut world = exists_world(&[]);
        world.spawn((Name::new("Shown"), InheritedVisibility::VISIBLE));
        world.spawn((Name::new("Covered"), InheritedVisibility::HIDDEN));
        assert_eq!(visible(&mut world, "Shown"), Ok(json!(true)));
        assert_eq!(visible(&mut world, "Covered"), Ok(json!(false)));
    }

    #[cfg(feature = "ui")]
    #[test]
    fn visible_is_false_for_a_node_with_display_none_or_inside_one() {
        use bevy::ui::{Display, Node};
        let mut world = exists_world(&[]);
        let hidden_node = Node {
            display: Display::None,
            ..default()
        };
        world.spawn((
            Name::new("Collapsed"),
            hidden_node.clone(),
            InheritedVisibility::VISIBLE,
        ));
        let parent = world
            .spawn((
                Name::new("Panel"),
                hidden_node,
                InheritedVisibility::VISIBLE,
            ))
            .id();
        world.spawn((
            Name::new("Inside"),
            Node::default(),
            InheritedVisibility::VISIBLE,
            ChildOf(parent),
        ));
        world.spawn((
            Name::new("Shown"),
            Node::default(),
            InheritedVisibility::VISIBLE,
        ));
        assert_eq!(visible(&mut world, "Collapsed"), Ok(json!(false)));
        assert_eq!(visible(&mut world, "Inside"), Ok(json!(false)));
        assert_eq!(visible(&mut world, "Shown"), Ok(json!(true)));
    }

    #[test]
    fn visible_is_false_for_a_disabled_entity() {
        let mut world = exists_world(&[]);
        world.spawn((Name::new("Off"), InheritedVisibility::VISIBLE, Disabled));
        assert_eq!(visible(&mut world, "Off"), Ok(json!(false)));
    }

    #[test]
    fn visible_follows_paths() {
        let mut world = exists_world(&[]);
        let menu = spawn_named(&mut world, "Menu", None);
        let button = spawn_named(&mut world, "Play", Some(menu));
        world
            .entity_mut(button)
            .insert(InheritedVisibility::VISIBLE);
        assert_eq!(visible(&mut world, "Menu/Play"), Ok(json!(true)));
    }

    #[test]
    fn visible_fails_plainly_for_an_entity_without_visibility() {
        let mut world = exists_world(&["Bare"]);
        assert_eq!(
            visible(&mut world, "Bare"),
            Err(CheckError::Failed(
                r#"entity "Bare" has no visibility (no InheritedVisibility component)"#.to_owned()
            ))
        );
    }

    #[test]
    fn visible_names_a_missing_entity_and_lists_what_exists() {
        let mut world = exists_world(&["PlayButton", "Title"]);
        assert_eq!(
            visible(&mut world, "PlayButon"),
            Err(CheckError::Failed(
                r#"no entity named "PlayButon"; did you mean "PlayButton"? (named entities now: PlayButton, Title)"#
                    .to_owned()
            ))
        );
    }

    #[test]
    fn visible_rejects_several_matches_and_bad_arguments() {
        let mut world = exists_world(&["Twin", "Twin"]);
        assert_eq!(
            visible(&mut world, "Twin"),
            Err(CheckError::Failed(
                r#"2 entities are named "Twin"; give each a unique Name"#.to_owned()
            ))
        );
        let result = run_check(&mut world, VISIBLE_CHECK, json!({}));
        assert!(
            matches!(&result, Err(CheckError::Failed(message))
                if message.contains("check visible has bad arguments")),
            "unexpected result {result:?}"
        );
    }
}
