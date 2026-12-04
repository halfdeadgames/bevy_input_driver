//! Built-in checks that read a game's `States`, reflected resources, and reflected components, so
//! a script needs no check system written by the game.

use std::any::type_name;

use bevy::{
    ecs::reflect::{AppTypeRegistry, ReflectComponent, ReflectResource},
    prelude::*,
    reflect::{
        GetPath, PartialReflect, Reflect, TypeRegistration, TypeRegistry,
        serde::TypedReflectSerializer,
    },
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{
    checks::register_built_in_value_check,
    entity_names::{
        EXISTS_CHECK, VISIBLE_CHECK, check_exists, check_visible, resolve_entity_names,
    },
};

/// Name of the built-in check that reads a reflected resource.
const RESOURCE_CHECK: &str = "resource";
/// Name of the built-in check that reads a reflected component.
const COMPONENT_CHECK: &str = "component";
/// The most serialized bytes one `resource` or `component` read returns; a larger value needs a
/// `path` to one field.
pub(crate) const MAXIMUM_READ_VALUE_BYTES: usize = 64 * 1024;

/// The last segment of the type's path with its generic arguments cut off: `my_game::Phase` and
/// `my_game::Wrapper<other::Thing>` become `Phase` and `Wrapper`.
pub(crate) fn short_type_name<T: ?Sized>() -> &'static str {
    let full = type_name::<T>();
    let without_generics = full.split_once('<').map_or(full, |(head, _)| head);
    without_generics
        .rsplit_once("::")
        .map_or(without_generics, |(_, last)| last)
}

/// The check behind `add_driver_state`: the current state as its `Debug` text.
pub(crate) fn current_state<S: States>(state: Option<Res<State<S>>>) -> Result<String> {
    let state =
        state.ok_or_else(|| format!("{} does not exist right now", short_type_name::<S>()))?;
    Ok(format!("{:?}", state.get()))
}

/// The `Debug` text of the current state, or none while `State<S>` does not exist. `drive/list`
/// shows it.
pub(crate) fn current_state_text<S: States>(world: &World) -> Option<String> {
    world
        .get_resource::<State<S>>()
        .map(|state| format!("{:?}", state.get()))
}

/// Registers the `resource` and `component` checks as built-ins unless the game already
/// registered checks with those names. A game check registered later replaces the built-in, so
/// the game's own check wins whichever order the two are added in.
pub(crate) fn register_reflect_checks(world: &mut World) {
    register_built_in_value_check(
        world,
        RESOURCE_CHECK,
        "Reads a reflected resource. Arguments: type (name of the resource type) and an optional \
         path into it, such as \".0\"",
        read_resource,
    );
    register_built_in_value_check(
        world,
        COMPONENT_CHECK,
        "Reads a reflected component. Arguments: entity (an ID or an entity_named marker), type \
         (name of the component type), and an optional path into it",
        read_component,
    );
    register_built_in_value_check(
        world,
        EXISTS_CHECK,
        "With name: true when an enabled entity has this Name (or path). With text: true when \
         visible UI text matches. Give exactly one. Arguments: name or text",
        check_exists,
    );
    register_built_in_value_check(
        world,
        VISIBLE_CHECK,
        "True when the entity with this Name (or path) is visible in the hierarchy (its \
         InheritedVisibility); false when it is hidden, disabled, or a UI node with Display::None \
         or inside one. Worked out after the first drawn frame, so wait_until_drawn first. Fails \
         when no entity has the name or the entity has no InheritedVisibility. Arguments: name",
        check_visible,
    );
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResourceArguments {
    #[serde(rename = "type")]
    type_name: String,
    #[serde(default)]
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ComponentArguments {
    entity: Value,
    #[serde(rename = "type")]
    type_name: String,
    #[serde(default)]
    path: String,
}

fn parse_arguments<T: DeserializeOwned>(check: &str, arguments: Value) -> Result<T, String> {
    serde_json::from_value(arguments)
        .map_err(|problem| format!("check {check} has bad arguments: {problem}"))
}

fn type_registry_of(world: &World) -> Result<AppTypeRegistry, String> {
    world
        .get_resource::<AppTypeRegistry>()
        .cloned()
        .ok_or_else(|| "the app has no AppTypeRegistry, so no type can be read".to_owned())
}

/// True for a type with `#[reflect(Resource)]`.
fn is_resource_type(registration: &TypeRegistration) -> bool {
    registration.data::<ReflectResource>().is_some()
}

// `#[reflect(Resource)]` also adds `ReflectComponent`, so resource types are left out here.
fn is_component_type(registration: &TypeRegistration) -> bool {
    registration.data::<ReflectComponent>().is_some()
        && registration.data::<ReflectResource>().is_none()
}

/// Finds a registered type by full type path, then by short type path, among the types that
/// `accepts` selects. When none is accepted, a type found by name anyway is returned so the
/// caller can say which attribute it lacks.
fn find_registration<'registry>(
    registry: &'registry TypeRegistry,
    name: &str,
    accepts: fn(&TypeRegistration) -> bool,
) -> Result<&'registry TypeRegistration, String> {
    if let Some(registration) = registry
        .get_with_type_path(name)
        .filter(|registration| accepts(registration))
    {
        return Ok(registration);
    }
    let matches: Vec<&TypeRegistration> = registry
        .iter()
        .filter(|registration| {
            accepts(registration) && registration.type_info().type_path_table().short_path() == name
        })
        .collect();
    match matches.as_slice() {
        [registration] => Ok(registration),
        [] => registry
            .get_with_type_path(name)
            .or_else(|| registry.get_with_short_type_path(name))
            .ok_or_else(|| {
                format!(
                    "no registered type named \"{name}\"; check the spelling. The type must \
                     derive Reflect and have #[reflect(Resource)] (or Component); generic types, \
                     or builds without reflect_auto_register, also need \
                     app.register_type::<T>()"
                )
            }),
        several => {
            let mut paths: Vec<&str> = several
                .iter()
                .map(|registration| registration.type_info().type_path_table().path())
                .collect();
            paths.sort_unstable();
            Err(format!(
                "type name \"{name}\" is ambiguous; use one of the full paths: {}",
                paths.join(", ")
            ))
        }
    }
}

/// Applies `path` to `value` and serializes what it points at as plain JSON.
fn serialize_at_path(
    value: &dyn Reflect,
    path: &str,
    registry: &TypeRegistry,
    label: &str,
) -> Result<Value, String> {
    let target: &dyn PartialReflect = value
        .reflect_path(path)
        .map_err(|problem| format!("bad path \"{path}\" on {label}: {problem}"))?;
    // Serialization turns a non-finite float into null, which would read as a missing value.
    let not_finite = target
        .try_downcast_ref::<f32>()
        .is_some_and(|number| !number.is_finite())
        || target
            .try_downcast_ref::<f64>()
            .is_some_and(|number| !number.is_finite());
    if not_finite {
        return Err(format!("{label}{path} is NaN or infinite"));
    }
    // Through text so an f32 keeps its shortest digits (0.83) instead of widening to a double.
    let cannot =
        |problem: &dyn std::fmt::Display| format!("{label}{path} cannot be serialized: {problem}");
    let text = serde_json::to_string(&TypedReflectSerializer::new(target, registry))
        .map_err(|problem| cannot(&problem))?;
    if text.len() > MAXIMUM_READ_VALUE_BYTES {
        let advice = if path.is_empty() {
            "add a \"path\" to read one field, such as \"path\": \".field\"".to_owned()
        } else {
            format!("point \"path\" at a smaller part, such as \"path\": \"{path}.field\"")
        };
        return Err(format!(
            "{label}{path} is {} bytes serialized, over the {MAXIMUM_READ_VALUE_BYTES} byte \
             limit; {advice}",
            text.len()
        ));
    }
    serde_json::from_str(&text).map_err(|problem| cannot(&problem))
}

/// Check `resource` with `{"type": "Volume", "path": ".0"}`.
fn read_resource(In(arguments): In<Value>, world: &World) -> Result<Value, String> {
    let ResourceArguments { type_name, path } = parse_arguments(RESOURCE_CHECK, arguments)?;
    let registry_handle = type_registry_of(world)?;
    let registry = registry_handle.read();
    let registration = find_registration(&registry, &type_name, is_resource_type)?;
    let label = format!(
        "resource {}",
        registration.type_info().type_path_table().short_path()
    );
    if registration.data::<ReflectResource>().is_none() {
        return Err(format!("{label} has no #[reflect(Resource)]"));
    }
    let reflect_component = registration
        .data::<ReflectComponent>()
        .ok_or_else(|| format!("{label} has no #[reflect(Resource)]"))?;
    let missing = || format!("{label} does not exist right now");
    let component_id = world
        .components()
        .get_id(registration.type_id())
        .ok_or_else(missing)?;
    let entity = world
        .resource_entities()
        .get(component_id)
        .ok_or_else(missing)?;
    let entity_ref = world
        .get_entity(entity)
        .map_err(|problem| format!("{label}: {problem}"))?;
    let value = reflect_component.reflect(entity_ref).ok_or_else(missing)?;
    serialize_at_path(value, &path, &registry, &label)
}

/// Check `component` with `{"entity": "Player", "type": "Health", "path": ".current"}`.
fn read_component(In(arguments): In<Value>, world: &mut World) -> Result<Value, String> {
    let ComponentArguments {
        entity,
        type_name,
        path,
    } = parse_arguments(COMPONENT_CHECK, arguments)?;
    let entity = entity_from_argument(world, entity)?;
    let world: &World = world;
    let registry_handle = type_registry_of(world)?;
    let registry = registry_handle.read();
    let registration = find_registration(&registry, &type_name, is_component_type)?;
    let short_name = registration.type_info().type_path_table().short_path();
    let reflect_component = registration
        .data::<ReflectComponent>()
        .ok_or_else(|| format!("{short_name} has no #[reflect(Component)]"))?;
    if is_resource_type(registration) {
        return Err(format!(
            "{short_name} is a resource, not a component; use the resource check: \
             {{\"check\":\"resource\",\"type\":\"{short_name}\"}}"
        ));
    }
    let entity_ref = world
        .get_entity(entity)
        .map_err(|_| format!("entity {entity} does not exist"))?;
    let value = reflect_component
        .reflect(entity_ref)
        .ok_or_else(|| format!("entity {entity} has no component {short_name}"))?;
    serialize_at_path(
        value,
        &path,
        &registry,
        &format!("component {short_name} of entity {entity}"),
    )
}

/// A `Name` string, an `{"entity_named": ...}` marker, or an entity ID number.
fn entity_from_argument(world: &mut World, argument: Value) -> Result<Entity, String> {
    let resolved = match argument {
        Value::String(name) => {
            let mut marker = json!({ "entity_named": name });
            resolve_entity_names(world, &mut marker).map_err(|problem| problem.to_string())?;
            marker
        }
        other => other,
    };
    let bits = resolved.as_u64().ok_or_else(|| {
        format!("entity must be a Name string or an entity_named marker, got {resolved}")
    })?;
    Entity::try_from_bits(bits).ok_or_else(|| format!("{bits} is not a valid entity ID"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checks::{CheckError, run_check};

    mod first {
        use super::*;

        #[derive(Resource, Reflect)]
        #[reflect(Resource)]
        pub struct Twin(pub u32);
    }

    mod second {
        use super::*;

        #[derive(Resource, Reflect)]
        #[reflect(Resource)]
        pub struct Twin(pub u32);
    }

    #[derive(Resource, Reflect)]
    #[reflect(Resource)]
    struct Volume(f32);

    #[derive(Resource, Reflect)]
    #[reflect(Resource)]
    struct Score {
        points: u32,
        mode: Mode,
    }

    #[derive(Reflect)]
    enum Mode {
        Easy,
    }

    #[derive(Component, Reflect)]
    #[reflect(Component)]
    struct Health {
        current: u32,
        maximum: u32,
    }

    #[derive(Component, Reflect)]
    #[reflect(Component)]
    struct Shield;

    struct Wrapper<T>(T);

    fn world_with_types() -> World {
        let mut world = World::new();
        world.init_resource::<AppTypeRegistry>();
        {
            let mut registry = world.resource::<AppTypeRegistry>().write();
            registry.register::<Volume>();
            registry.register::<Score>();
            registry.register::<Mode>();
            registry.register::<Health>();
            registry.register::<Shield>();
            registry.register::<first::Twin>();
            registry.register::<second::Twin>();
        }
        register_reflect_checks(&mut world);
        world.insert_resource(Volume(0.5));
        world.insert_resource(Score {
            points: 7,
            mode: Mode::Easy,
        });
        world.insert_resource(first::Twin(1));
        world.spawn((
            Name::new("Player"),
            Health {
                current: 3,
                maximum: 9,
            },
        ));
        world.spawn((Name::new("Rock"), Shield));
        world
    }

    fn failure(world: &mut World, name: &str, arguments: Value) -> String {
        match run_check(world, name, arguments) {
            Err(CheckError::Failed(message)) => message,
            other => unreachable!("expected a failed check, got {other:?}"),
        }
    }

    #[test]
    fn short_names_drop_the_module_path_and_generic_arguments() {
        assert_eq!(short_type_name::<Volume>(), "Volume");
        assert_eq!(short_type_name::<Wrapper<Volume>>(), "Wrapper");
        assert_eq!(short_type_name::<u32>(), "u32");
    }

    #[test]
    fn a_resource_reads_whole_and_by_path() {
        let mut world = world_with_types();
        assert_eq!(
            run_check(&mut world, "resource", json!({"type": "Volume"})),
            Ok(json!(0.5))
        );
        assert_eq!(
            run_check(
                &mut world,
                "resource",
                json!({"type": "Volume", "path": ".0"})
            ),
            Ok(json!(0.5))
        );
        assert_eq!(
            run_check(&mut world, "resource", json!({"type": "Score"})),
            Ok(json!({"points": 7, "mode": "Easy"}))
        );
        assert_eq!(
            run_check(
                &mut world,
                "resource",
                json!({"type": "Score", "path": ".mode"})
            ),
            Ok(json!("Easy"))
        );
    }

    #[test]
    fn an_f32_reads_with_its_written_digits() {
        let mut world = world_with_types();
        world.insert_resource(Volume(0.83));
        assert_eq!(
            run_check(
                &mut world,
                "resource",
                json!({"type": "Volume", "path": ".0"})
            ),
            Ok(json!(0.83))
        );
    }

    #[derive(Resource, Reflect)]
    #[reflect(Resource)]
    struct Journal {
        entries: String,
    }

    #[test]
    fn a_value_over_the_size_cap_asks_for_a_path() {
        let mut world = world_with_types();
        world
            .resource::<AppTypeRegistry>()
            .write()
            .register::<Journal>();
        world.insert_resource(Journal {
            entries: "x".repeat(MAXIMUM_READ_VALUE_BYTES + 1),
        });
        let whole = failure(&mut world, "resource", json!({"type": "Journal"}));
        assert!(
            whole.contains("byte limit") && whole.contains("\"path\": \".field\""),
            "{whole}"
        );
    }

    #[test]
    fn a_resource_named_in_a_component_check_points_to_the_resource_check() {
        let mut world = world_with_types();
        let message = failure(
            &mut world,
            "component",
            json!({"entity": "Player", "type": "Volume"}),
        );
        assert_eq!(
            message,
            r#"Volume is a resource, not a component; use the resource check: {"check":"resource","type":"Volume"}"#
        );
    }

    #[test]
    fn a_resource_is_found_by_full_type_path() {
        let mut world = world_with_types();
        let full = std::any::type_name::<first::Twin>();
        assert_eq!(
            run_check(&mut world, "resource", json!({"type": full})),
            Ok(json!(1))
        );
    }

    #[test]
    fn a_component_reads_by_name_string_or_marker() {
        let mut world = world_with_types();
        let by_string = json!({"entity": "Player", "type": "Health", "path": ".current"});
        assert_eq!(run_check(&mut world, "component", by_string), Ok(json!(3)));
        let by_marker = json!({"entity": {"entity_named": "Player"}, "type": "Health"});
        assert_eq!(
            run_check(&mut world, "component", by_marker),
            Ok(json!({"current": 3, "maximum": 9}))
        );
    }

    #[test]
    fn unknown_types_say_what_the_type_needs() {
        let mut world = world_with_types();
        let message = failure(&mut world, "resource", json!({"type": "Nothing"}));
        assert_eq!(
            message,
            "no registered type named \"Nothing\"; check the spelling. The type must derive \
             Reflect and have #[reflect(Resource)] (or Component); generic types, or builds \
             without reflect_auto_register, also need app.register_type::<T>()"
        );
    }

    mod as_resource {
        use super::*;

        #[derive(Resource, Reflect)]
        #[reflect(Resource)]
        pub struct Shared(pub u32);
    }

    mod as_component {
        use super::*;

        #[derive(Component, Reflect)]
        #[reflect(Component)]
        pub struct Shared(pub u32);
    }

    #[test]
    fn a_short_name_shared_by_a_resource_and_a_component_is_not_ambiguous() {
        let mut world = world_with_types();
        {
            let mut registry = world.resource::<AppTypeRegistry>().write();
            registry.register::<as_resource::Shared>();
            registry.register::<as_component::Shared>();
        }
        world.insert_resource(as_resource::Shared(5));
        world.spawn((Name::new("Holder"), as_component::Shared(6)));
        assert_eq!(
            run_check(&mut world, "resource", json!({"type": "Shared"})),
            Ok(json!(5))
        );
        assert_eq!(
            run_check(
                &mut world,
                "component",
                json!({"entity": "Holder", "type": "Shared"})
            ),
            Ok(json!(6))
        );
    }

    #[test]
    fn a_non_finite_float_is_an_error_not_null() {
        let mut world = world_with_types();
        world.insert_resource(Volume(f32::NAN));
        let message = failure(
            &mut world,
            "resource",
            json!({"type": "Volume", "path": ".0"}),
        );
        assert_eq!(message, "resource Volume.0 is NaN or infinite");
    }

    #[test]
    fn ambiguous_short_names_list_the_full_paths() {
        let mut world = world_with_types();
        let message = failure(&mut world, "resource", json!({"type": "Twin"}));
        assert!(message.contains("ambiguous"), "{message}");
        assert!(message.contains("first::Twin"), "{message}");
        assert!(message.contains("second::Twin"), "{message}");
    }

    #[test]
    fn a_missing_resource_is_reported() {
        let mut world = world_with_types();
        let full = std::any::type_name::<second::Twin>();
        let message = failure(&mut world, "resource", json!({"type": full}));
        assert_eq!(message, "resource Twin does not exist right now");
    }

    #[test]
    fn a_component_type_is_not_a_resource() {
        let mut world = world_with_types();
        let message = failure(&mut world, "resource", json!({"type": "Health"}));
        assert_eq!(message, "resource Health has no #[reflect(Resource)]");
    }

    #[test]
    fn an_entity_without_the_component_is_reported() {
        let mut world = world_with_types();
        let message = failure(
            &mut world,
            "component",
            json!({"entity": "Rock", "type": "Health"}),
        );
        assert!(message.ends_with("has no component Health"), "{message}");
        let message = failure(
            &mut world,
            "component",
            json!({"entity": "Nobody", "type": "Health"}),
        );
        assert!(
            message.starts_with("no entity named \"Nobody\" (named entities now: "),
            "{message}"
        );
    }

    #[test]
    fn a_bad_path_shows_the_path_and_bevys_message() {
        let mut world = world_with_types();
        let message = failure(
            &mut world,
            "resource",
            json!({"type": "Score", "path": ".missing"}),
        );
        assert!(
            message.starts_with("bad path \".missing\" on resource Score: "),
            "{message}"
        );
        assert!(message.contains("missing"), "{message}");
    }

    #[test]
    fn bad_arguments_name_the_check() {
        let mut world = world_with_types();
        let message = failure(&mut world, "resource", json!({"path": ".0"}));
        assert!(
            message.starts_with("check resource has bad arguments: "),
            "{message}"
        );
    }

    #[test]
    fn a_game_check_registered_before_the_plugin_is_kept() {
        fn custom() -> u32 {
            42
        }
        let mut world = World::new();
        crate::checks::register_driver_check_in_world(&mut world, "resource".to_owned(), custom);
        register_reflect_checks(&mut world);
        assert_eq!(
            run_check(&mut world, "resource", Value::Null),
            Ok(json!(42))
        );
    }
}
