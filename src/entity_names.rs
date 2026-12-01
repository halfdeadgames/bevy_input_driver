//! Name-based entity lookup: a script cannot know entity IDs in advance, so a JSON object
//! `{"entity_named": "name"}` is swapped for the ID of the entity with that `Name` right before
//! a call runs.

use std::{collections::HashMap, fmt};

use bevy::{ecs::entity_disabling::Disabled, ecs::query::Allow, prelude::*};
use serde::Deserialize;
use serde_json::Value;

/// The only key of a marker object.
const MARKER_KEY: &str = "entity_named";

/// Why a marker could not be swapped for an entity ID.
#[derive(Debug, PartialEq, Eq)]
pub enum EntityNameError {
    /// No entity has this name.
    NotFound(String),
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

impl fmt::Display for EntityNameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(name) => write!(formatter, "no entity named {name:?}"),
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
/// # Errors
///
/// Returns [`EntityNameError`] when a marker's value is not a string, no entity has the name, or
/// several do.
pub fn resolve_entity_names(world: &mut World, value: &mut Value) -> Result<(), EntityNameError> {
    if contains_marker(value) {
        replace_markers(&entities_by_name(world), value)
    } else {
        Ok(())
    }
}

pub(crate) type EntitiesByName = HashMap<String, Vec<Entity>>;

fn entities_by_name(world: &mut World) -> EntitiesByName {
    index_names(
        world
            .query_filtered::<(Entity, &Name), Allow<Disabled>>()
            .iter(world),
    )
}

/// Groups entities by `Name`. The caller's query decides whether `Disabled` entities count.
pub(crate) fn index_names<'name>(
    named_entities: impl IntoIterator<Item = (Entity, &'name Name)>,
) -> EntitiesByName {
    let mut index = EntitiesByName::new();
    for (entity, name) in named_entities {
        index
            .entry(name.as_str().to_owned())
            .or_default()
            .push(entity);
    }
    index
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
fn replace_markers(index: &EntitiesByName, value: &mut Value) -> Result<(), EntityNameError> {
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
    name: String,
}

/// The built-in `exists` check: true when at least one entity has exactly this `Name`. The default
/// query filter leaves out `Disabled` entities, unlike `entities_by_name`, which allows them.
pub(crate) fn check_exists(
    In(arguments): In<Value>,
    names: Query<&Name>,
) -> Result<Value, String> {
    let ExistsArguments { name } = serde_json::from_value(arguments)
        .map_err(|problem| format!("check {EXISTS_CHECK} has bad arguments: {problem}"))?;
    Ok(Value::Bool(
        names.iter().any(|entity_name| entity_name.as_str() == name),
    ))
}

pub(crate) fn find_entity_named(
    index: &EntitiesByName,
    name: &str,
) -> Result<Entity, EntityNameError> {
    let matches = index.get(name).map_or(&[][..], Vec::as_slice);
    match matches {
        [] => Err(EntityNameError::NotFound(name.to_owned())),
        [entity] => Ok(*entity),
        several => Err(EntityNameError::SeveralMatches {
            name: name.to_owned(),
            count: several.len(),
        }),
    }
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
        assert_eq!(error, EntityNameError::NotFound("square".to_owned()));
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

    #[test]
    fn a_name_with_a_newline_cannot_break_the_message() {
        let error = EntityNameError::NotFound("a\nb".to_owned());
        assert_eq!(error.to_string(), r#"no entity named "a\nb""#);
    }
}
