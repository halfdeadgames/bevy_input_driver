//! Game-provided checks, run by the `expect` command, and the exit code they decide.

use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    fmt,
    marker::PhantomData,
};

use bevy::{
    app::AppExit,
    ecs::{
        error::BevyError,
        system::{
            Adapt, AdapterSystem, FunctionSystem, IsFunctionSystem, RunSystemError, System,
            SystemId, SystemIn, SystemParamFunction,
        },
    },
    log::info,
    prelude::*,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Number, Value};

use crate::{
    comparison::Comparison,
    console,
    discovery::{Described, DescribedMarker, EntryDetails, ListedName, listed_names},
    entity_names::{EntityNameError, resolve_entity_names},
    reflect_read::{MAXIMUM_READ_VALUE_BYTES, register_reflect_checks, short_type_name},
    report::{RunEnd, write_run_report},
    status::DriverStatus,
    steps::{CheckEvaluation, DriverQueue},
    text_script::{closest, did_you_mean},
};

/// One-shot system id of a check that receives the script's `arguments` and returns what it read.
pub type CheckSystemId = SystemId<In<Value>, Result<Value, String>>;

/// The registered checks by name. Fill it with [`DriverAppExt::add_check`].
///
/// [`DriverAppExt::add_check`]: crate::DriverAppExt::add_check
#[derive(Resource, Debug, Default)]
pub struct DriverChecks {
    systems: BTreeMap<String, CheckSystemId>,
    /// Names whose current check is one of the driver's own, which a game may replace.
    built_in: BTreeSet<String>,
    /// What `drive/list` shows next to each name.
    details: BTreeMap<String, EntryDetails>,
}

impl DriverChecks {
    /// Registers `system` under `name`, replacing any check with that name, and returns the
    /// replaced system so the caller can unregister it.
    ///
    /// This is the raw map operation: it does not apply the duplicate-name rule that
    /// [`DriverAppExt::add_check`] enforces.
    ///
    /// [`DriverAppExt::add_check`]: crate::DriverAppExt::add_check
    pub fn insert(&mut self, name: String, system: CheckSystemId) -> Option<CheckSystemId> {
        self.built_in.remove(&name);
        self.details.remove(&name);
        self.systems.insert(name, system)
    }

    /// Stores what `drive/list` shows for the check under `name`.
    pub(crate) fn set_details(&mut self, name: String, details: EntryDetails) {
        self.details.insert(name, details);
    }

    /// Marks the check under `name` as the one a registered `States` type provides.
    pub(crate) fn mark_state(&mut self, name: &str) {
        if let Some(details) = self.details.get_mut(name) {
            details.from_state = true;
        }
    }

    /// Every check with its source, input type, and description, sorted by name.
    pub(crate) fn listed(&self) -> Vec<ListedName> {
        listed_names(self.systems.keys(), &self.built_in, &self.details)
    }

    /// Registers a check of the driver's own, so a game check may replace it later.
    pub(crate) fn insert_built_in(&mut self, name: String, system: CheckSystemId) {
        self.built_in.insert(name.clone());
        self.systems.insert(name, system);
    }

    /// Whether the check under `name` is one of the driver's own.
    pub(crate) fn is_built_in(&self, name: &str) -> bool {
        self.built_in.contains(name)
    }

    /// The system registered under `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<CheckSystemId> {
        self.systems.get(name).copied()
    }

    /// Every registered name, sorted.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        self.systems.keys().cloned().collect()
    }
}

/// The outcome of one `expect` command.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CheckResult {
    /// Name of the check.
    pub check: String,
    /// True when the check ran, returned a value, and satisfied the comparison if one was given.
    pub passed: bool,
    /// The value the check returned, when it returned one. A value whose serialized JSON is over
    /// 65536 bytes is replaced by a JSON string holding the start of that JSON and how many bytes
    /// were cut; the comparison still judged the whole value.
    pub value: Option<Value>,
    /// Why it failed; none when it passed.
    pub message: Option<String>,
}

impl CheckResult {
    fn passed(check: &str, value: Value) -> Self {
        Self {
            check: check.to_owned(),
            passed: true,
            value: Some(capped_value(value)),
            message: None,
        }
    }

    pub(crate) fn failed(check: &str, value: Option<Value>, message: &str) -> Self {
        Self {
            check: check.to_owned(),
            passed: false,
            value: value.map(capped_value),
            message: Some(truncate_message(message)),
        }
    }
}

fn capped_value(value: Value) -> Value {
    let limit = MAXIMUM_READ_VALUE_BYTES;
    let text = value.to_string();
    if text.len() <= limit {
        return value;
    }
    let mut cut = limit;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    Value::String(format!(
        "{}... (cut: the value is {} bytes serialized, over the {limit} byte limit)",
        &text[..cut],
        text.len()
    ))
}

/// The most characters a failure message keeps.
const MAXIMUM_MESSAGE_CHARACTERS: usize = 1000;

// Counts chars, not bytes, so the cut never lands inside a multi-byte character.
pub(crate) fn truncate_message(message: &str) -> String {
    match message.char_indices().nth(MAXIMUM_MESSAGE_CHARACTERS) {
        None => message.to_owned(),
        Some((cut, _)) => format!("{}...", &message[..cut]),
    }
}

/// Why a check did not return a value.
#[derive(Debug, PartialEq, Eq)]
pub enum CheckError {
    /// No check has this name.
    Unknown {
        /// The requested name.
        name: String,
        /// Every registered name, sorted.
        registered: Vec<String>,
    },
    /// An `entity_named` marker in the arguments did not resolve to one entity.
    EntityName(EntityNameError),
    /// Bevy could not run the registered system.
    CannotRun(String),
    /// The check ran and returned an error.
    Failed(String),
}

impl fmt::Display for CheckError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown { name, registered } if registered.is_empty() => write!(
                formatter,
                "no check named \"{name}\"; registered checks: none (register one with \
                 add_check)"
            ),
            Self::Unknown { name, registered } => {
                let suggestion = closest(name, registered.iter().map(String::as_str));
                match suggestion {
                    Some(_) => write!(
                        formatter,
                        "no check named \"{name}\"{} Registered checks: {}",
                        did_you_mean(suggestion),
                        registered.join(", ")
                    ),
                    None => write!(
                        formatter,
                        "no check named \"{name}\"; registered checks: {}",
                        registered.join(", ")
                    ),
                }
            }
            Self::EntityName(problem) => write!(formatter, "{problem}"),
            Self::CannotRun(problem) => write!(formatter, "cannot run check: {problem}"),
            Self::Failed(problem) => write!(formatter, "{problem}"),
        }
    }
}

impl std::error::Error for CheckError {}

/// Runs the check registered as `name` with `arguments`.
///
/// # Errors
///
/// Returns [`CheckError`] when no check has that name, an `entity_named` marker in the arguments
/// cannot be resolved, Bevy cannot run it, or it returns an error.
pub fn run_check(world: &mut World, name: &str, mut arguments: Value) -> Result<Value, CheckError> {
    let system = world
        .get_resource::<DriverChecks>()
        .and_then(|checks| checks.get(name))
        .ok_or_else(|| CheckError::Unknown {
            name: name.to_owned(),
            registered: world
                .get_resource::<DriverChecks>()
                .map(DriverChecks::names)
                .unwrap_or_default(),
        })?;
    resolve_entity_names(world, &mut arguments).map_err(CheckError::EntityName)?;
    world
        .run_system_with::<In<Value>, Result<Value, String>>(system, arguments)
        .map_err(|problem| CheckError::CannotRun(format!("\"{name}\": {problem}")))?
        .map_err(CheckError::Failed)
}

/// True when two JSON values are equal, comparing numbers by numeric value (so 5 equals 5.0)
/// at any depth and everything else exactly.
#[must_use]
pub fn json_values_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => numbers_equal(left, right),
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(left, right)| json_values_equal(left, right))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left.iter().all(|(key, left)| {
                    right
                        .get(key)
                        .is_some_and(|right| json_values_equal(left, right))
                })
        }
        (left, right) => left == right,
    }
}

// Integers compare exactly so large ones are not blurred by the float conversion.
fn numbers_equal(left: &Number, right: &Number) -> bool {
    match (integer_value(left), integer_value(right)) {
        (Some(left), Some(right)) => left == right,
        (Some(integer), None) => integer_equals_float(integer, right.as_f64()),
        (None, Some(integer)) => integer_equals_float(integer, left.as_f64()),
        (None, None) => floats_equal(left.as_f64(), right.as_f64()),
    }
}

fn integer_value(number: &Number) -> Option<i128> {
    number
        .as_i64()
        .map(i128::from)
        .or_else(|| number.as_u64().map(i128::from))
}

// Above 2^53 several integers share one f64, so the float must also convert back to this exact
// integer.
fn integer_equals_float(integer: i128, float: Option<f64>) -> bool {
    let integer_as_float = integer as f64;
    floats_equal(Some(integer_as_float), float) && integer_as_float as i128 == integer
}

fn floats_equal(left: Option<f64>, right: Option<f64>) -> bool {
    matches!(
        (left, right),
        (Some(left), Some(right)) if left.partial_cmp(&right) == Some(Ordering::Equal)
    )
}

/// Runs the check and judges the value it returns against `comparison`; without one, a returned
/// null or false fails and any other value passes.
pub fn evaluate_check(
    world: &mut World,
    name: &str,
    arguments: Value,
    comparison: Option<&Comparison>,
) -> CheckResult {
    let outcome = run_check(world, name, arguments);
    check_result_from("expect", name, outcome, comparison)
}

// `command` names the caller's command in the hint of a failed bare check.
fn check_result_from(
    command: &str,
    name: &str,
    outcome: Result<Value, CheckError>,
    comparison: Option<&Comparison>,
) -> CheckResult {
    match outcome {
        Err(problem) => CheckResult::failed(name, None, &problem.to_string()),
        Ok(value) => match comparison {
            Some(comparison) => match comparison.judge(&value) {
                Ok(()) => CheckResult::passed(name, value),
                Err(message) => CheckResult::failed(name, Some(value), &message),
            },
            None => match bare_check_problem(command, name, &value) {
                Some(message) => CheckResult::failed(name, Some(value), &message),
                None => CheckResult::passed(name, value),
            },
        },
    }
}

// With no comparison, null and false mean "not true", so they must not pass by accident.
fn bare_check_problem(command: &str, name: &str, value: &Value) -> Option<String> {
    let word = match value {
        Value::Null => "null",
        Value::Bool(false) => "false",
        _ => return None,
    };
    Some(format!(
        "{name} returned {word}; add a comparison such as \"{command} {name} == {word}\" (JSON: \"equals\": {word}) to accept {word}"
    ))
}

/// Queues a world command that runs the check and records the result in [`DriverStatus`].
///
/// An `Err` comparison (a command that skipped parsing) records a failure without running the
/// check.
pub fn queue_check(
    commands: &mut Commands,
    name: String,
    arguments: Value,
    comparison: Result<Option<Comparison>, String>,
) {
    commands.queue(move |world: &mut World| {
        run_check_step(world, &name, arguments, &comparison);
    });
}

/// Runs a `Check` step now and records the result in [`DriverStatus`].
pub(crate) fn run_check_step(
    world: &mut World,
    name: &str,
    arguments: Value,
    comparison: &Result<Option<Comparison>, String>,
) {
    let result = match comparison {
        Ok(comparison) => evaluate_check(world, name, arguments, comparison.as_ref()),
        Err(message) => CheckResult::failed(name, None, message),
    };
    world
        .resource_mut::<DriverStatus>()
        .note_check_result(result);
}

/// Queues a world command that runs one evaluation of a `wait_until` check and hands the outcome
/// to [`DriverQueue::record_check_evaluation`], which drops it when the queue was cleared since.
pub fn queue_check_wait_evaluation(commands: &mut Commands, evaluation: CheckEvaluation) {
    commands.queue(move |world: &mut World| {
        // A cleared wait must not run its check again, since a check may have side effects.
        if world.resource::<DriverQueue>().generation() != evaluation.generation {
            return;
        }
        let outcome = run_check(world, &evaluation.check, evaluation.arguments);
        let mut queue = world.resource_mut::<DriverQueue>();
        // Only a missing name ends the wait: every other error can still come true.
        if let Err(problem @ CheckError::Unknown { .. }) = &outcome {
            queue.record_unknown_check_evaluation(evaluation.generation, &problem.to_string());
            return;
        }
        let result = check_result_from(
            "wait_until",
            &evaluation.check,
            outcome,
            evaluation.comparison.as_ref(),
        );
        queue.record_check_evaluation(evaluation.generation, result);
    });
}

/// The exit a `quit` produces: an error exit when any check, target, remote call,
/// `wait_until_drawn`, `log`, `read`, `save_state`, `load_state`, screenshot, input, clipboard,
/// window, or time command has failed, or a `drive/clear` dropped launch script commands, else
/// success.
#[must_use]
pub fn exit_for_failures(status: &DriverStatus) -> AppExit {
    if status.checks_failed > 0
        || status.targets_failed > 0
        || status.remote_calls_failed > 0
        || status.drawn_waits_failed > 0
        || status.logs_failed > 0
        || status.reads_failed > 0
        || status.state_operations_failed > 0
        || status.screenshots_failed > 0
        || status.inputs_failed > 0
        || status.clipboard_operations_failed > 0
        || status.window_operations_failed > 0
        || status.time_operations_failed > 0
        || status.script_clears_failed > 0
    {
        AppExit::error()
    } else {
        AppExit::Success
    }
}

/// Queues a world command that exits the app. It reads the failure counts only when it runs, so
/// an `expect` queued earlier in the same frame is already counted. It also marks the exit as the
/// driver's own, so the driver does not report it as the game exiting early. It prints the
/// `PASS` or `FAIL` line of the run.
pub fn queue_quit(commands: &mut Commands) {
    commands.queue(|world: &mut World| {
        let mut status = world.resource_mut::<DriverStatus>();
        status.driver_exit_written = true;
        let exit = exit_for_failures(&status);
        let file_name = status.script_loaded.as_deref().map(console::file_name);
        console::print_line(&console::quit_verdict(
            exit.is_success(),
            file_name.as_deref(),
            status.first_failed_script_line,
        ));
        let passed = exit.is_success();
        world.resource_mut::<Messages<AppExit>>().write(exit);
        // After the quit wait, so every screenshot that finished is listed.
        write_run_report(world, &RunEnd::Quit { passed });
    });
}

/// The text of a [`BevyError`] without the trailing newline Bevy's `Display` adds.
pub(crate) fn bevy_error_message(error: &BevyError) -> String {
    error.to_string().trim().to_owned()
}

/// Marker for checks whose system takes no `In` input.
#[doc(hidden)]
pub struct WithoutArguments;

/// Marker for checks whose system takes `In<T>`.
#[doc(hidden)]
pub struct WithArguments;

/// Marker for check outputs that are any [`Serialize`] value.
#[doc(hidden)]
pub struct SerializedOutput;

/// Marker for check outputs that are bevy's `Result<T>`.
#[doc(hidden)]
pub struct FallibleOutput;

/// Marker that only exists so `Result<T, String>` outputs are ambiguous and fail to compile.
#[doc(hidden)]
pub struct UnsupportedStringErrorOutput;

/// What a check system may return: any [`Serialize`] value, or bevy's `Result<T>` where `T` is
/// [`Serialize`] and an `Err` makes the check fail with the error's message.
///
/// `Result<T, String>` is deliberately not accepted: it is itself [`Serialize`], so it would
/// silently turn into `{"Ok": ...}`. Returning it is a compile error ("type annotations needed");
/// return bevy's `Result<T>` instead, or map the error with `.map_err(BevyError::from)`.
///
/// [`BevyError`]: bevy::ecs::error::BevyError
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be the output of a driver check",
    label = "a check returns a `Serialize` value or bevy's `Result<T>`",
    note = "`Result<T, String>` is not accepted: return bevy's `Result<T>` instead"
)]
pub trait CheckOutput<Marker> {
    /// The JSON value of a passing check, or the failure message. `name` is the check's name.
    ///
    /// # Errors
    ///
    /// Returns the failure message when the check returned an error or the value cannot be
    /// serialized.
    fn into_check_value(self, name: &str) -> Result<Value, String>;
}

// The text form writes an f32 as its shortest decimal (0.1), where `to_value` would widen it to
// 0.10000000149011612. A non-finite float would become `null`, so it is refused first.
fn serialize_check_value<T: Serialize>(value: &T, name: &str) -> Result<Value, String> {
    let cannot_serialize = |problem: serde_json::Error| {
        format!("check {name}: cannot serialize the result: {problem}")
    };
    if let Some(kind) = non_finite::find(value).map_err(cannot_serialize)? {
        return Err(format!(
            "the check returned {kind}, which cannot be compared"
        ));
    }
    // Keeps serde_json's out-of-range error for integers wider than 64 bits, which the text round
    // trip below would silently turn into a rounded float.
    serde_json::to_value(value).map_err(cannot_serialize)?;
    let text = serde_json::to_string(value).map_err(cannot_serialize)?;
    serde_json::from_str(&text).map_err(cannot_serialize)
}

// Keep in step with client/src/non_finite.rs: a fix in one belongs in both.
// A serializer that writes nothing and only notes the first NaN or infinity it is given, at any
// depth, because `serde_json` turns each of them into `null`.
mod non_finite {
    use serde::{
        Serialize,
        ser::{
            self, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant,
            SerializeTuple, SerializeTupleStruct, SerializeTupleVariant,
        },
    };
    use serde_json::Error;

    pub(super) fn find<T: Serialize>(value: &T) -> Result<Option<&'static str>, Error> {
        let mut found = None;
        value.serialize(Finder { found: &mut found })?;
        Ok(found)
    }

    struct Finder<'found> {
        found: &'found mut Option<&'static str>,
    }

    impl Finder<'_> {
        fn note(&mut self, value: f64) {
            if self.found.is_none() {
                *self.found = if value.is_nan() {
                    Some("NaN")
                } else if value == f64::INFINITY {
                    Some("infinity")
                } else if value == f64::NEG_INFINITY {
                    Some("-infinity")
                } else {
                    None
                };
            }
        }

        fn nested(&mut self) -> Finder<'_> {
            Finder { found: self.found }
        }
    }

    macro_rules! ignore_scalars {
        ($($method:ident($type:ty)),* $(,)?) => {
            $(fn $method(self, _value: $type) -> Result<(), Error> { Ok(()) })*
        };
    }

    impl<'found> ser::Serializer for Finder<'found> {
        type Ok = ();
        type Error = Error;
        type SerializeSeq = Finder<'found>;
        type SerializeTuple = Finder<'found>;
        type SerializeTupleStruct = Finder<'found>;
        type SerializeTupleVariant = Finder<'found>;
        type SerializeMap = Finder<'found>;
        type SerializeStruct = Finder<'found>;
        type SerializeStructVariant = Finder<'found>;

        ignore_scalars!(
            serialize_bool(bool),
            serialize_i8(i8),
            serialize_i16(i16),
            serialize_i32(i32),
            serialize_i64(i64),
            serialize_i128(i128),
            serialize_u8(u8),
            serialize_u16(u16),
            serialize_u32(u32),
            serialize_u64(u64),
            serialize_u128(u128),
            serialize_char(char),
            serialize_str(&str),
            serialize_bytes(&[u8]),
        );

        fn serialize_f32(mut self, value: f32) -> Result<(), Error> {
            self.note(f64::from(value));
            Ok(())
        }

        fn serialize_f64(mut self, value: f64) -> Result<(), Error> {
            self.note(value);
            Ok(())
        }

        fn serialize_none(self) -> Result<(), Error> {
            Ok(())
        }

        fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<(), Error> {
            value.serialize(self)
        }

        fn serialize_unit(self) -> Result<(), Error> {
            Ok(())
        }

        fn serialize_unit_struct(self, _name: &'static str) -> Result<(), Error> {
            Ok(())
        }

        fn serialize_unit_variant(
            self,
            _name: &'static str,
            _index: u32,
            _variant: &'static str,
        ) -> Result<(), Error> {
            Ok(())
        }

        fn serialize_newtype_struct<T: ?Sized + Serialize>(
            self,
            _name: &'static str,
            value: &T,
        ) -> Result<(), Error> {
            value.serialize(self)
        }

        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _name: &'static str,
            _index: u32,
            _variant: &'static str,
            value: &T,
        ) -> Result<(), Error> {
            value.serialize(self)
        }

        fn serialize_seq(self, _length: Option<usize>) -> Result<Self, Error> {
            Ok(self)
        }

        fn serialize_tuple(self, _length: usize) -> Result<Self, Error> {
            Ok(self)
        }

        fn serialize_tuple_struct(
            self,
            _name: &'static str,
            _length: usize,
        ) -> Result<Self, Error> {
            Ok(self)
        }

        fn serialize_tuple_variant(
            self,
            _name: &'static str,
            _index: u32,
            _variant: &'static str,
            _length: usize,
        ) -> Result<Self, Error> {
            Ok(self)
        }

        fn serialize_map(self, _length: Option<usize>) -> Result<Self, Error> {
            Ok(self)
        }

        fn serialize_struct(self, _name: &'static str, _length: usize) -> Result<Self, Error> {
            Ok(self)
        }

        fn serialize_struct_variant(
            self,
            _name: &'static str,
            _index: u32,
            _variant: &'static str,
            _length: usize,
        ) -> Result<Self, Error> {
            Ok(self)
        }
    }

    impl SerializeSeq for Finder<'_> {
        type Ok = ();
        type Error = Error;

        fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
            value.serialize(self.nested())
        }

        fn end(self) -> Result<(), Error> {
            Ok(())
        }
    }

    impl SerializeTuple for Finder<'_> {
        type Ok = ();
        type Error = Error;

        fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
            value.serialize(self.nested())
        }

        fn end(self) -> Result<(), Error> {
            Ok(())
        }
    }

    impl SerializeTupleStruct for Finder<'_> {
        type Ok = ();
        type Error = Error;

        fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
            value.serialize(self.nested())
        }

        fn end(self) -> Result<(), Error> {
            Ok(())
        }
    }

    impl SerializeTupleVariant for Finder<'_> {
        type Ok = ();
        type Error = Error;

        fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
            value.serialize(self.nested())
        }

        fn end(self) -> Result<(), Error> {
            Ok(())
        }
    }

    impl SerializeMap for Finder<'_> {
        type Ok = ();
        type Error = Error;

        fn serialize_key<T: ?Sized + Serialize>(&mut self, _key: &T) -> Result<(), Error> {
            Ok(())
        }

        fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
            value.serialize(self.nested())
        }

        fn end(self) -> Result<(), Error> {
            Ok(())
        }
    }

    impl SerializeStruct for Finder<'_> {
        type Ok = ();
        type Error = Error;

        fn serialize_field<T: ?Sized + Serialize>(
            &mut self,
            _key: &'static str,
            value: &T,
        ) -> Result<(), Error> {
            value.serialize(self.nested())
        }

        fn end(self) -> Result<(), Error> {
            Ok(())
        }
    }

    impl SerializeStructVariant for Finder<'_> {
        type Ok = ();
        type Error = Error;

        fn serialize_field<T: ?Sized + Serialize>(
            &mut self,
            _key: &'static str,
            value: &T,
        ) -> Result<(), Error> {
            value.serialize(self.nested())
        }

        fn end(self) -> Result<(), Error> {
            Ok(())
        }
    }

    #[cfg(test)]
    mod tests {
        use super::find;

        #[test]
        fn finds_non_finite_floats_at_any_depth() {
            assert_eq!(find(&f32::NAN).unwrap(), Some("NaN"));
            assert_eq!(find(&[0.0, f64::INFINITY]).unwrap(), Some("infinity"));
            assert_eq!(
                find(&(1, Some(f32::NEG_INFINITY))).unwrap(),
                Some("-infinity")
            );
            assert_eq!(find(&[1.0_f32, 2.0]).unwrap(), None);
            assert_eq!(find(&Option::<f32>::None).unwrap(), None);
        }
    }
}

impl<T: Serialize> CheckOutput<SerializedOutput> for T {
    fn into_check_value(self, name: &str) -> Result<Value, String> {
        serialize_check_value(&self, name)
    }
}

impl<T: Serialize> CheckOutput<FallibleOutput> for Result<T, BevyError> {
    fn into_check_value(self, name: &str) -> Result<Value, String> {
        match self {
            Ok(value) => serialize_check_value(&value, name),
            Err(problem) => Err(bevy_error_message(&problem)),
        }
    }
}

impl<T> CheckOutput<UnsupportedStringErrorOutput> for Result<T, String> {
    fn into_check_value(self, _name: &str) -> Result<Value, String> {
        self.map(|_| Value::Null)
    }
}

/// Runs a check system that takes no `In`: `null` or an empty object are fine, others fail.
#[doc(hidden)]
pub struct WithoutArgumentsAdapter<OutputMarker> {
    name: String,
    output: PhantomData<fn() -> OutputMarker>,
}

impl<S, OutputMarker> Adapt<S> for WithoutArgumentsAdapter<OutputMarker>
where
    S: System<In = ()>,
    S::Out: CheckOutput<OutputMarker>,
    OutputMarker: 'static,
{
    type In = In<Value>;
    type Out = Result<Value, String>;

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
            return Ok(Err(format!(
                "check {} takes no arguments, got {input}",
                self.name
            )));
        }
        Ok(run_system(())?.into_check_value(&self.name))
    }
}

/// Runs a check system that takes `In<T>`, deserializing `T` from the script's arguments.
#[doc(hidden)]
pub struct WithArgumentsAdapter<Arguments, OutputMarker> {
    name: String,
    types: PhantomData<fn() -> (Arguments, OutputMarker)>,
}

impl<S, Arguments, OutputMarker> Adapt<S> for WithArgumentsAdapter<Arguments, OutputMarker>
where
    S: System<In = In<Arguments>>,
    S::Out: CheckOutput<OutputMarker>,
    Arguments: DeserializeOwned + 'static,
    OutputMarker: 'static,
{
    type In = In<Value>;
    type Out = Result<Value, String>;

    fn adapt(
        &mut self,
        input: Value,
        run_system: impl FnOnce(SystemIn<'_, S>) -> Result<S::Out, RunSystemError>,
    ) -> Result<Self::Out, RunSystemError> {
        let arguments = match serde_json::from_value::<Arguments>(input) {
            Ok(arguments) => arguments,
            Err(problem) => {
                return Ok(Err(format!(
                    "check {} has bad arguments: {problem}",
                    self.name
                )));
            }
        };
        Ok(run_system(arguments)?.into_check_value(&self.name))
    }
}

/// An ordinary Bevy system that [`DriverAppExt::add_check`] accepts.
///
/// Its input is either no `In` at all (the check takes no arguments) or `In<T>` where `T`
/// implements [`DeserializeOwned`]; its output is a [`Serialize`] value or bevy's `Result<T>`. The
/// `Marker` type parameter only tells the two shapes apart; callers never name it. Only plain
/// functions and closures qualify, not piped or chained systems.
///
/// [`DriverAppExt::add_check`]: crate::DriverAppExt::add_check
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be registered as a driver check",
    label = "not a plain function or closure the driver can use as a check",
    note = "a check is a plain fn or closure with no `In` or `In<T>` where `T: DeserializeOwned`",
    note = "it returns a `Serialize` value or bevy's `Result<T>`, not `Result<T, String>`"
)]
pub trait IntoDriverCheck<Marker>: Sized + 'static {
    /// The erased system the driver stores.
    type System: System<In = In<Value>, Out = Result<Value, String>>;

    /// Wraps the system so it reads the script's arguments as JSON and returns JSON, using
    /// `name` in failure messages.
    fn into_driver_check_system(self, name: &str) -> Self::System;

    /// The text `drive/list` shows for this check; set with [`DriverDescribe::described`].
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

impl<S, Marker> IntoDriverCheck<(DescribedMarker, Marker)> for Described<S>
where
    S: IntoDriverCheck<Marker>,
{
    type System = S::System;

    fn into_driver_check_system(self, name: &str) -> Self::System {
        self.into_inner().into_driver_check_system(name)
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

impl<F, SystemMarker, OutputMarker> IntoDriverCheck<(WithoutArguments, SystemMarker, OutputMarker)>
    for F
where
    F: SystemParamFunction<SystemMarker, In = ()>,
    F::Out: CheckOutput<OutputMarker> + 'static,
    SystemMarker: 'static,
    OutputMarker: 'static,
{
    type System = AdapterSystem<
        WithoutArgumentsAdapter<OutputMarker>,
        FunctionSystem<SystemMarker, (), F::Out, F>,
    >;

    fn into_driver_check_system(self, name: &str) -> Self::System {
        // The output type is pinned to the function's own: bevy_ecs would also accept
        // `Result<T, BevyError>` as an unwrapped `T`, which makes inference ambiguous.
        let system =
            <F as IntoSystem<(), F::Out, (IsFunctionSystem, SystemMarker)>>::into_system(self);
        let debug_name = system.name();
        let adapter = WithoutArgumentsAdapter {
            name: name.to_owned(),
            output: PhantomData,
        };
        AdapterSystem::new(adapter, system, debug_name)
    }
}

impl<F, Arguments, SystemMarker, OutputMarker>
    IntoDriverCheck<(WithArguments, Arguments, SystemMarker, OutputMarker)> for F
where
    F: SystemParamFunction<SystemMarker, In = In<Arguments>>,
    Arguments: DeserializeOwned + 'static,
    F::Out: CheckOutput<OutputMarker> + 'static,
    SystemMarker: 'static,
    OutputMarker: 'static,
{
    type System = AdapterSystem<
        WithArgumentsAdapter<Arguments, OutputMarker>,
        FunctionSystem<SystemMarker, In<Arguments>, F::Out, F>,
    >;

    fn into_driver_check_system(self, name: &str) -> Self::System {
        let system =
            <F as IntoSystem<In<Arguments>, F::Out, (IsFunctionSystem, SystemMarker)>>::into_system(
                self,
            );
        let debug_name = system.name();
        let adapter = WithArgumentsAdapter {
            name: name.to_owned(),
            types: PhantomData,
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

/// Stores a game's check under `name` in `world`, creating [`DriverChecks`] if it does not exist
/// yet.
///
/// # Panics
///
/// Panics when the game already registered a check under `name`. A driver built-in under that
/// name is replaced instead, and the replacement is logged.
pub(crate) fn register_driver_check_in_world<Marker>(
    world: &mut World,
    name: String,
    check: impl IntoDriverCheck<Marker>,
) {
    let existing = world
        .get_resource::<DriverChecks>()
        .and_then(|checks| Some((checks.get(&name)?, checks.is_built_in(&name))));
    assert!(
        existing.is_none_or(|(_, built_in)| built_in),
        "driver check \"{name}\" is registered twice"
    );
    let details = EntryDetails::new(check.description(), check.takes(), check.takes_arguments());
    let system = check.into_driver_check_system(&name);
    let system_id: CheckSystemId = world.register_system(system);
    let mut checks = world.get_resource_or_insert_with(DriverChecks::default);
    let replaced_system = checks.insert(name.clone(), system_id);
    checks.set_details(name.clone(), details);
    if let Some(replaced_system) = replaced_system {
        info!("driver check \"{name}\" from the game replaces the built-in check");
        // Already gone only if the game unregistered it itself, which leaves nothing to clean up.
        let _already_unregistered = world.unregister_system(replaced_system);
    }
}

/// Stores a driver built-in check under `name`, unless a check with that name exists already,
/// so the game's own check wins whichever order the two are registered in.
pub(crate) fn register_built_in_check_in_world<Marker>(
    world: &mut World,
    name: &str,
    check: impl IntoDriverCheck<Marker>,
) {
    let present = world
        .get_resource::<DriverChecks>()
        .is_some_and(|checks| checks.get(name).is_some());
    if present {
        return;
    }
    let details = EntryDetails::new(check.description(), check.takes(), check.takes_arguments())
        .without_takes_hint();
    let system_id: CheckSystemId = world.register_system(check.into_driver_check_system(name));
    let mut checks = world.get_resource_or_insert_with(DriverChecks::default);
    checks.insert_built_in(name.to_owned(), system_id);
    checks.set_details(name.to_owned(), details);
}

/// Stores a driver built-in check whose system takes `In<Value>` and returns a `Result<Value,
/// String>`, which [`IntoDriverCheck`] does not accept, unless a check with that name exists
/// already.
pub(crate) fn register_built_in_value_check<Marker>(
    world: &mut World,
    name: &str,
    description: &str,
    system: impl IntoSystem<In<Value>, Result<Value, String>, Marker> + 'static,
) {
    let present = world
        .get_resource::<DriverChecks>()
        .is_some_and(|checks| checks.get(name).is_some());
    if present {
        return;
    }
    let system_id: CheckSystemId = world.register_system(system);
    let mut checks = world.get_resource_or_insert_with(DriverChecks::default);
    checks.insert_built_in(name.to_owned(), system_id);
    checks.set_details(
        name.to_owned(),
        EntryDetails::new(Some(description.to_owned()), None, true),
    );
}

/// Stores the check under `name`, creating [`DriverChecks`] if it does not exist yet.
///
/// # Panics
///
/// Panics when a check is already registered under `name`, unless it is a driver built-in, which
/// the new check replaces.
pub(crate) fn register_driver_check<Marker>(
    app: &mut App,
    name: String,
    check: impl IntoDriverCheck<Marker>,
) {
    register_driver_check_in_world(app.world_mut(), name, check);
}

/// Creates [`DriverChecks`] when no check was registered before the plugin was added, and
/// registers the built-in `resource` and `component` checks.
///
/// A game check registered under a built-in's name replaces the built-in, and the replacement
/// is logged, whether the game registers it before or after this plugin is added.
pub struct DriverChecksPlugin;

impl Plugin for DriverChecksPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<DriverChecks>();
        register_reflect_checks(app.world_mut());
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use serde_json::json;

    use super::*;

    fn returns_five() -> u32 {
        5
    }

    fn echoes_arguments(In(arguments): In<Value>) -> Value {
        arguments
    }

    fn always_fails() -> Result<u32> {
        Err("health is wrong".into())
    }

    fn world_with_checks() -> World {
        let mut world = World::new();
        world.init_resource::<DriverStatus>();
        register_driver_check_in_world(&mut world, "five".to_owned(), returns_five);
        register_driver_check_in_world(&mut world, "echo".to_owned(), echoes_arguments);
        register_driver_check_in_world(&mut world, "fail".to_owned(), always_fails);
        world
    }

    #[derive(Resource)]
    struct Health(u32);

    #[derive(Component)]
    struct Player;

    #[derive(Deserialize)]
    struct Bonus {
        extra: u32,
    }

    fn health_with_bonus(In(bonus): In<Bonus>, health: Res<Health>) -> u32 {
        health.0 + bonus.extra
    }

    fn player_health(player: Single<&Name, With<Player>>) -> String {
        player.to_string()
    }

    fn checked_division(In(divisor): In<u32>) -> Result<u32> {
        100_u32
            .checked_div(divisor)
            .ok_or_else(|| BevyError::from("cannot divide by zero"))
    }

    fn run(world: &mut World, name: &str, arguments: Value) -> Result<Value, CheckError> {
        run_check(world, name, arguments)
    }

    #[test]
    fn a_typed_check_without_input_returns_its_value() {
        let mut world = world_with_checks();
        assert_eq!(run(&mut world, "five", Value::Null), Ok(json!(5)));
    }

    #[test]
    fn a_typed_check_receives_its_deserialized_arguments() {
        let mut world = world_with_checks();
        world.insert_resource(Health(7));
        register_driver_check_in_world(&mut world, "health".to_owned(), health_with_bonus);
        assert_eq!(
            run(&mut world, "health", json!({"extra": 3})),
            Ok(json!(10))
        );
    }

    #[test]
    fn a_check_returning_bevy_result_fails_with_the_error_message() {
        let mut world = world_with_checks();
        register_driver_check_in_world(&mut world, "divide".to_owned(), checked_division);
        assert_eq!(run(&mut world, "divide", json!(4)), Ok(json!(25)));
        assert_eq!(
            run(&mut world, "divide", json!(0)),
            Err(CheckError::Failed("cannot divide by zero".to_owned()))
        );
    }

    #[test]
    fn a_check_without_input_rejects_arguments() {
        let mut world = world_with_checks();
        assert_eq!(
            run(&mut world, "five", json!({"x": 1})),
            Err(CheckError::Failed(
                r#"check five takes no arguments, got {"x":1}"#.to_owned()
            ))
        );
    }

    #[test]
    fn a_check_without_input_accepts_null_and_an_empty_object() {
        let mut world = world_with_checks();
        assert_eq!(run(&mut world, "five", json!({})), Ok(json!(5)));
        assert_eq!(run(&mut world, "five", Value::Null), Ok(json!(5)));
    }

    #[test]
    #[should_panic(expected = "driver check \"five\" is registered twice")]
    fn registering_a_game_name_twice_panics() {
        let mut world = world_with_checks();
        register_driver_check_in_world(&mut world, "five".to_owned(), returns_null);
    }

    #[test]
    fn a_game_check_replaces_a_built_in_registered_first() {
        let mut world = World::new();
        register_built_in_check_in_world(&mut world, "five", returns_five);
        register_driver_check_in_world(&mut world, "five".to_owned(), returns_null);
        assert_eq!(run(&mut world, "five", Value::Null), Ok(Value::Null));
    }

    #[test]
    fn a_built_in_registered_after_a_game_check_is_skipped() {
        let mut world = World::new();
        register_driver_check_in_world(&mut world, "five".to_owned(), returns_null);
        register_built_in_check_in_world(&mut world, "five", returns_five);
        assert_eq!(run(&mut world, "five", Value::Null), Ok(Value::Null));
    }

    #[test]
    #[should_panic(expected = "driver check \"five\" is registered twice")]
    fn a_second_game_check_over_a_replaced_built_in_panics() {
        let mut world = World::new();
        register_built_in_check_in_world(&mut world, "five", returns_five);
        register_driver_check_in_world(&mut world, "five".to_owned(), returns_null);
        register_driver_check_in_world(&mut world, "five".to_owned(), returns_five);
    }

    #[test]
    fn unparsable_arguments_name_the_check_and_the_serde_message() {
        let mut world = world_with_checks();
        world.insert_resource(Health(1));
        register_driver_check_in_world(&mut world, "health".to_owned(), health_with_bonus);
        let Err(CheckError::Failed(message)) = run(&mut world, "health", json!({"extra": "many"}))
        else {
            unreachable!("the arguments are not a number");
        };
        assert!(
            message.starts_with("check health has bad arguments: "),
            "{message}"
        );
        assert!(message.contains("invalid type: string"), "{message}");
    }

    #[test]
    fn a_missing_single_names_the_check_instead_of_panicking() {
        let mut world = world_with_checks();
        register_driver_check_in_world(&mut world, "player".to_owned(), player_health);
        let Err(CheckError::CannotRun(message)) = run(&mut world, "player", Value::Null) else {
            unreachable!("no player exists");
        };
        assert!(message.starts_with("\"player\": "), "{message}");
        assert!(message.contains("parameter validation"), "{message}");
        world.spawn((Player, Name::new("hero")));
        assert_eq!(run(&mut world, "player", Value::Null), Ok(json!("hero")));
    }

    fn expect(world: &mut World, name: &str, arguments: Value, equals: Option<Value>) {
        expect_comparison(world, name, arguments, Ok(equals.map(Comparison::Equals)));
    }

    fn expect_comparison(
        world: &mut World,
        name: &str,
        arguments: Value,
        comparison: Result<Option<Comparison>, String>,
    ) {
        queue_check(
            &mut world.commands(),
            name.to_owned(),
            arguments,
            comparison,
        );
        world.flush();
    }

    fn last_result(world: &World) -> CheckResult {
        world
            .resource::<DriverStatus>()
            .checks
            .last()
            .cloned()
            .expect("a check result was recorded")
    }

    #[test]
    fn comparisons_pass_and_fail_through_a_check() {
        let mut world = world_with_checks();
        expect_comparison(
            &mut world,
            "five",
            Value::Null,
            Ok(Some(Comparison::AtLeast(5.0))),
        );
        assert!(last_result(&world).passed);
        expect_comparison(
            &mut world,
            "five",
            Value::Null,
            Ok(Some(Comparison::AtLeast(6.0))),
        );
        let failed = last_result(&world);
        assert!(!failed.passed);
        assert_eq!(failed.value, Some(json!(5)));
        assert_eq!(
            failed.message.as_deref(),
            Some("expected at least 6, got 5")
        );
        expect_comparison(
            &mut world,
            "five",
            Value::Null,
            Ok(Some(Comparison::NotEquals(json!(5)))),
        );
        assert_eq!(
            last_result(&world).message.as_deref(),
            Some("expected not 5, got 5")
        );
        expect_comparison(
            &mut world,
            "five",
            Value::Null,
            Ok(Some(Comparison::Within {
                expected: json!(5.4),
                tolerance: 0.5,
            })),
        );
        assert!(last_result(&world).passed);
    }

    #[test]
    fn an_invalid_comparison_fails_without_running_the_check() {
        let mut world = world_with_checks();
        expect_comparison(
            &mut world,
            "five",
            Value::Null,
            Err("expect takes one comparison".to_owned()),
        );
        let failed = last_result(&world);
        assert!(!failed.passed);
        assert_eq!(failed.value, None);
        assert_eq!(
            failed.message.as_deref(),
            Some("expect takes one comparison")
        );
    }

    #[test]
    fn numbers_compare_by_value_at_any_depth() {
        assert!(json_values_equal(&json!(5), &json!(5.0)));
        assert!(json_values_equal(
            &json!([1, {"a": 2}]),
            &json!([1.0, {"a": 2.0}])
        ));
        assert!(!json_values_equal(&json!(5), &json!(5.5)));
        assert!(json_values_equal(&json!(-3), &json!(-3.0)));
        assert!(json_values_equal(&json!(u64::MAX), &json!(u64::MAX)));
        assert!(json_values_equal(&json!(7_u64), &json!(7_i64)));
        assert!(!json_values_equal(
            &json!(9_007_199_254_740_993_u64),
            &json!(9_007_199_254_740_992.0)
        ));
        assert!(!json_values_equal(
            &json!(i64::MAX),
            &json!(9_223_372_036_854_775_808.0)
        ));
        assert!(!json_values_equal(&json!("5"), &json!(5)));
        assert!(!json_values_equal(&json!([1, 2]), &json!([1])));
        assert!(!json_values_equal(&json!({"a": 1}), &json!({"b": 1})));
        assert!(!json_values_equal(
            &json!({"a": 1}),
            &json!({"a": 1, "b": 1})
        ));
        assert!(!json_values_equal(&json!(true), &json!(1)));
        assert!(json_values_equal(&json!(u64::MAX), &json!(u64::MAX)));
        assert!(!json_values_equal(&json!(u64::MAX), &json!(u64::MAX - 1)));
    }

    #[test]
    fn a_passing_check_records_its_value() {
        let mut world = world_with_checks();
        expect(&mut world, "five", Value::Null, Some(json!(5.0)));
        let status = world.resource::<DriverStatus>();
        assert_eq!(status.checks_failed, 0);
        assert!(status.errors.is_empty());
        assert_eq!(
            status.checks,
            vec![CheckResult {
                check: "five".to_owned(),
                passed: true,
                value: Some(json!(5)),
                message: None,
            }]
        );
    }

    #[derive(Serialize)]
    struct Stats {
        hp: f32,
        position: [f32; 2],
    }

    fn returns_stats() -> Stats {
        Stats {
            hp: 0.1,
            position: [0.1, 0.2],
        }
    }

    fn returns_nan() -> f32 {
        f32::NAN
    }

    fn returns_nested_infinity() -> Vec<f32> {
        vec![1.0, f32::NEG_INFINITY]
    }

    fn world_with_float_checks() -> World {
        let mut world = World::new();
        world.init_resource::<DriverStatus>();
        register_driver_check_in_world(&mut world, "stats".to_owned(), returns_stats);
        register_driver_check_in_world(&mut world, "nan".to_owned(), returns_nan);
        register_driver_check_in_world(&mut world, "nested".to_owned(), returns_nested_infinity);
        world
    }

    #[test]
    fn an_f32_check_value_equals_the_decimal_the_script_writer_typed() {
        let mut world = world_with_float_checks();
        let expected = json!({"hp": 0.1, "position": [0.1, 0.2]});
        expect(&mut world, "stats", Value::Null, Some(expected));
        let status = world.resource::<DriverStatus>();
        assert_eq!(status.checks_failed, 0, "{:?}", status.checks);
    }

    #[test]
    fn a_nan_check_fails_instead_of_comparing_as_null() {
        let mut world = world_with_float_checks();
        for equals in [Some(json!(null)), None] {
            expect(&mut world, "nan", Value::Null, equals);
        }
        let status = world.resource::<DriverStatus>();
        assert_eq!(status.checks_failed, 2);
        assert_eq!(
            status.checks[0].message.as_deref(),
            Some("the check returned NaN, which cannot be compared")
        );
    }

    #[test]
    fn a_nested_infinity_fails_the_check() {
        let mut world = world_with_float_checks();
        expect_comparison(
            &mut world,
            "nested",
            Value::Null,
            Ok(Some(Comparison::NotEquals(json!(0)))),
        );
        let status = world.resource::<DriverStatus>();
        assert_eq!(status.checks_failed, 1);
        assert_eq!(
            status.checks[0].message.as_deref(),
            Some("the check returned -infinity, which cannot be compared")
        );
    }

    #[test]
    fn the_check_receives_the_script_arguments() {
        let mut world = world_with_checks();
        expect(&mut world, "echo", json!({"who": 2}), None);
        assert_eq!(
            world.resource::<DriverStatus>().checks[0].value,
            Some(json!({"who": 2}))
        );
    }

    #[test]
    fn a_check_that_returns_an_error_fails() {
        let mut world = world_with_checks();
        expect(&mut world, "fail", Value::Null, None);
        let status = world.resource::<DriverStatus>();
        assert_eq!(status.checks_failed, 1);
        assert_eq!(status.checks[0].value, None);
        assert_eq!(status.checks[0].message.as_deref(), Some("health is wrong"));
        assert_eq!(
            status.errors,
            vec!["expect fail: health is wrong".to_owned()]
        );
    }

    #[test]
    fn an_equals_mismatch_fails_with_both_values() {
        let mut world = world_with_checks();
        expect(&mut world, "five", Value::Null, Some(json!(6)));
        let status = world.resource::<DriverStatus>();
        assert_eq!(status.checks_failed, 1);
        assert_eq!(status.checks[0].value, Some(json!(5)));
        assert_eq!(
            status.checks[0].message.as_deref(),
            Some("expected 6, got 5")
        );
        assert_eq!(
            status.errors,
            vec!["expect five: expected 6, got 5".to_owned()]
        );
    }

    #[test]
    fn entity_markers_in_arguments_are_resolved_before_the_check_runs() {
        let mut world = world_with_checks();
        let entity = world.spawn(Name::new("button")).id();
        expect(
            &mut world,
            "echo",
            json!({"entity": {"entity_named": "button"}}),
            Some(json!({"entity": entity.to_bits()})),
        );
        let status = world.resource::<DriverStatus>();
        assert_eq!(status.checks_failed, 0);
        assert!(status.checks[0].passed);
    }

    #[test]
    fn a_missing_entity_name_fails_the_check() {
        let mut world = world_with_checks();
        expect(
            &mut world,
            "echo",
            json!({"entity": {"entity_named": "missing"}}),
            None,
        );
        let status = world.resource::<DriverStatus>();
        assert_eq!(status.checks_failed, 1);
        assert_eq!(
            status.checks[0].message.as_deref(),
            Some(r#"no entity named "missing" (named entities now: none)"#)
        );
        assert_eq!(
            status.errors,
            vec![r#"expect echo: no entity named "missing" (named entities now: none)"#.to_owned()]
        );
    }

    #[test]
    fn an_unknown_check_is_reported_before_a_missing_entity_name() {
        let mut world = world_with_checks();
        let error = run_check(&mut world, "nope", json!({"entity_named": "missing"}))
            .expect_err("an unknown check should fail");
        assert!(matches!(error, CheckError::Unknown { .. }), "{error:?}");
    }

    #[test]
    fn several_entities_with_one_name_fail_the_check() {
        let mut world = world_with_checks();
        world.spawn(Name::new("twin"));
        world.spawn(Name::new("twin"));
        expect(&mut world, "echo", json!({"entity_named": "twin"}), None);
        let status = world.resource::<DriverStatus>();
        assert_eq!(status.checks_failed, 1);
        assert_eq!(
            status.checks[0].message.as_deref(),
            Some(r#"2 entities are named "twin"; give each a unique Name"#)
        );
    }

    fn returns_null() -> Value {
        Value::Null
    }

    #[test]
    fn equals_null_fails_for_a_value_and_passes_for_null() {
        let mut world = world_with_checks();
        register_driver_check_in_world(&mut world, "null".to_owned(), returns_null);
        expect(&mut world, "five", Value::Null, Some(Value::Null));
        expect(&mut world, "null", Value::Null, Some(Value::Null));
        let status = world.resource::<DriverStatus>();
        assert!(!status.checks[0].passed);
        assert_eq!(
            status.checks[0].message.as_deref(),
            Some("expected null, got 5")
        );
        assert!(status.checks[1].passed);
    }

    #[test]
    fn a_huge_value_is_stored_as_a_cut_preview() {
        let small = Value::String("a".repeat(100));
        assert_eq!(CheckResult::passed("big", small.clone()).value, Some(small));

        let huge = Value::String("é".repeat(MAXIMUM_READ_VALUE_BYTES));
        let size = huge.to_string().len();
        for result in [
            CheckResult::passed("big", huge.clone()),
            CheckResult::failed("big", Some(huge.clone()), "nope"),
        ] {
            let Some(Value::String(preview)) = result.value else {
                panic!("the value should be a preview string");
            };
            assert!(preview.len() < MAXIMUM_READ_VALUE_BYTES + 200);
            assert!(
                preview.ends_with(&format!(
                    "... (cut: the value is {size} bytes serialized, over the \
                     {MAXIMUM_READ_VALUE_BYTES} byte limit)"
                )),
                "{}",
                &preview[preview.len() - 100..]
            );
        }
    }

    #[test]
    fn long_messages_are_cut_at_a_character_boundary() {
        let short = "a".repeat(MAXIMUM_MESSAGE_CHARACTERS);
        assert_eq!(truncate_message(&short), short);

        let long = format!(
            "{}é{}",
            "a".repeat(MAXIMUM_MESSAGE_CHARACTERS - 1),
            "b".repeat(50)
        );
        let cut = truncate_message(&long);
        assert_eq!(cut.chars().count(), MAXIMUM_MESSAGE_CHARACTERS + 3);
        assert!(cut.ends_with("é..."), "{cut}");

        let straddling = format!("{}éé", "a".repeat(MAXIMUM_MESSAGE_CHARACTERS - 1));
        assert!(truncate_message(&straddling).ends_with("é..."));
    }

    #[test]
    fn an_unknown_name_lists_the_registered_checks() {
        let mut world = world_with_checks();
        expect(&mut world, "nope", Value::Null, None);
        let status = world.resource::<DriverStatus>();
        assert_eq!(status.checks_failed, 1);
        assert_eq!(
            status.checks[0].message.as_deref(),
            Some("no check named \"nope\"; registered checks: echo, fail, five")
        );

        let mut empty = World::new();
        empty.init_resource::<DriverStatus>();
        expect(&mut empty, "nope", Value::Null, None);
        let message = empty.resource::<DriverStatus>().checks[0]
            .message
            .clone()
            .unwrap_or_default();
        assert!(message.contains("registered checks: none"), "{message}");
        assert!(message.contains("add_check"), "{message}");
    }

    #[test]
    fn an_unknown_name_close_to_a_registered_one_suggests_it() {
        let mut world = world_with_checks();
        let error = run_check(&mut world, "fiv", Value::Null).expect_err("no such check");
        assert_eq!(
            error.to_string(),
            "no check named \"fiv\"; did you mean \"five\"? Registered checks: echo, fail, five"
        );
    }

    #[test]
    fn a_far_unknown_name_gets_no_suggestion() {
        let mut world = world_with_checks();
        let message = run_check(&mut world, "zzzzzz", Value::Null)
            .expect_err("no such check")
            .to_string();
        assert!(!message.contains("did you mean"), "{message}");
    }

    #[test]
    fn the_cap_drops_old_results_but_keeps_counting_failures() {
        let mut world = world_with_checks();
        for _ in 0..60 {
            expect(&mut world, "fail", Value::Null, None);
        }
        let status = world.resource::<DriverStatus>();
        assert_eq!(status.checks.len(), 50);
        assert_eq!(status.checks_failed, 60);
    }

    #[test]
    fn failed_checks_targets_or_remote_calls_choose_the_error_exit() {
        let with = |change: fn(&mut DriverStatus)| {
            let mut status = DriverStatus::default();
            change(&mut status);
            exit_for_failures(&status)
        };
        assert_eq!(with(|_| {}), AppExit::Success);
        assert_eq!(with(|status| status.checks_failed = 1), AppExit::error());
        assert_eq!(
            with(|status| status.checks_failed = u64::MAX),
            AppExit::error()
        );
        assert_eq!(with(|status| status.targets_failed = 1), AppExit::error());
        assert_eq!(
            with(|status| status.remote_calls_failed = 1),
            AppExit::error()
        );
        assert_eq!(
            with(|status| status.drawn_waits_failed = 1),
            AppExit::error()
        );
        assert_eq!(with(|status| status.logs_failed = 1), AppExit::error());
        assert_eq!(with(|status| status.reads_failed = 1), AppExit::error());
        assert_eq!(
            with(|status| status.state_operations_failed = 1),
            AppExit::error()
        );
        assert_eq!(
            with(|status| status.screenshots_failed = 1),
            AppExit::error()
        );
        assert_eq!(with(|status| status.inputs_failed = 1), AppExit::error());
        assert_eq!(
            with(|status| status.clipboard_operations_failed = 1),
            AppExit::error()
        );
        assert_eq!(
            with(|status| status.window_operations_failed = 1),
            AppExit::error()
        );
        assert_eq!(
            with(|status| status.time_operations_failed = 1),
            AppExit::error()
        );
    }

    #[test]
    fn quit_exits_with_an_error_when_only_a_drawn_wait_failed() {
        let mut world = world_with_checks();
        world.init_resource::<Messages<AppExit>>();
        world.resource_mut::<DriverStatus>().drawn_waits_failed = 1;
        queue_quit(&mut world.commands());
        world.flush();
        let messages = world.resource::<Messages<AppExit>>();
        let exits: Vec<AppExit> = messages.get_cursor().read(messages).cloned().collect();
        assert_eq!(exits, vec![AppExit::error()]);
    }

    #[test]
    fn quit_exits_with_an_error_when_only_a_target_failed() {
        let mut world = world_with_checks();
        world.init_resource::<Messages<AppExit>>();
        world.resource_mut::<DriverStatus>().targets_failed = 1;
        queue_quit(&mut world.commands());
        world.flush();
        let messages = world.resource::<Messages<AppExit>>();
        let exits: Vec<AppExit> = messages.get_cursor().read(messages).cloned().collect();
        assert_eq!(exits, vec![AppExit::error()]);
    }

    #[test]
    fn quit_sees_a_check_queued_before_it_in_the_same_frame() {
        let mut world = world_with_checks();
        world.init_resource::<Messages<AppExit>>();
        queue_check(
            &mut world.commands(),
            "five".to_owned(),
            Value::Null,
            Ok(Some(Comparison::Equals(json!(6)))),
        );
        queue_quit(&mut world.commands());
        world.flush();
        let mut cursor = world.resource_mut::<Messages<AppExit>>().get_cursor();
        let exits: Vec<AppExit> = cursor
            .read(world.resource::<Messages<AppExit>>())
            .cloned()
            .collect();
        assert_eq!(exits, vec![AppExit::error()]);
    }

    fn bare_result(value: Value) -> CheckResult {
        check_result_from("expect", "has_boss", Ok(value), None)
    }

    fn does_nothing() -> Result<()> {
        Ok(())
    }

    #[test]
    fn a_bare_check_fails_on_null_and_false_and_says_how_to_accept_them() {
        let null = bare_result(Value::Null);
        assert!(!null.passed);
        assert_eq!(
            null.message.as_deref(),
            Some(
                "has_boss returned null; add a comparison such as \"expect has_boss == null\" \
                 (JSON: \"equals\": null) to accept null"
            )
        );
        let false_result = check_result_from("wait_until", "has_boss", Ok(json!(false)), None);
        assert!(!false_result.passed);
        assert_eq!(
            false_result.message.as_deref(),
            Some(
                "has_boss returned false; add a comparison such as \"wait_until has_boss == \
                 false\" (JSON: \"equals\": false) to accept false"
            )
        );
    }

    #[test]
    fn a_check_returning_ok_unit_gives_null_so_it_needs_an_equals_null() {
        let mut world = world_with_checks();
        register_driver_check_in_world(&mut world, "does_nothing".to_owned(), does_nothing);
        let bare = evaluate_check(&mut world, "does_nothing", Value::Null, None);
        assert!(!bare.passed);
        assert!(
            bare.message
                .as_deref()
                .is_some_and(|message| message.contains("\"expect does_nothing == null\""))
        );
        let equals_null = Comparison::Equals(Value::Null);
        let accepted = evaluate_check(&mut world, "does_nothing", Value::Null, Some(&equals_null));
        assert!(accepted.passed);
    }

    #[test]
    fn a_bare_check_passes_on_every_other_value() {
        for value in [json!(true), json!(0), json!(""), json!({"hp": 3})] {
            assert!(bare_result(value.clone()).passed, "{value} should pass");
        }
    }

    #[test]
    fn an_explicit_comparison_still_accepts_null_and_false() {
        let equals_null = Comparison::Equals(Value::Null);
        let judged_null =
            check_result_from("expect", "has_boss", Ok(Value::Null), Some(&equals_null));
        assert!(judged_null.passed);
        let equals_false = Comparison::Equals(json!(false));
        let judged_false =
            check_result_from("expect", "has_boss", Ok(json!(false)), Some(&equals_false));
        assert!(judged_false.passed);
    }

    // A wait ends only on a passed result, so a failed one here means it keeps waiting.
    #[test]
    fn a_bare_wait_keeps_waiting_on_false_and_ends_on_true() {
        assert!(!bare_result(json!(false)).passed);
        assert!(bare_result(json!(true)).passed);
    }
}
