//! What the game returns: check values, command results, and screenshots.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::error::DriverError;

/// The value a check returned, with the check's name for error messages. `Driver::check` gives
/// you one.
///
/// Its `Display` shows text without quotes and every other value as compact JSON.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckValue {
    check: String,
    value: Value,
}

fn describe_type(value: &Value) -> String {
    let kind = match value {
        Value::Null => return "null".to_owned(),
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "a list",
        Value::Object(_) => "an object",
    };
    format!("{kind} {value}")
}

impl std::fmt::Display for CheckValue {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.value {
            Value::String(text) => formatter.write_str(text),
            other => write!(formatter, "{other}"),
        }
    }
}

impl CheckValue {
    /// Wraps a value that check `check` returned.
    #[must_use]
    pub(crate) fn new(check: impl Into<String>, value: Value) -> Self {
        Self {
            check: check.into(),
            value,
        }
    }

    fn wrong_type(&self, expected: &'static str) -> DriverError {
        DriverError::WrongType {
            check: self.check.clone(),
            expected,
            actual: describe_type(&self.value),
        }
    }

    /// The check's name.
    #[must_use]
    pub fn check(&self) -> &str {
        &self.check
    }

    /// The value as a whole number.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::WrongType`] when the value is not a whole number that fits in an
    /// `i64`.
    pub fn as_i64(&self) -> Result<i64, DriverError> {
        self.value
            .as_i64()
            .ok_or_else(|| self.wrong_type("a whole number"))
    }

    /// The value as a number. Whole numbers convert.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::WrongType`] when the value is not a number.
    pub fn as_f64(&self) -> Result<f64, DriverError> {
        self.value
            .as_f64()
            .ok_or_else(|| self.wrong_type("a number"))
    }

    /// The value as true or false.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::WrongType`] when the value is not a boolean.
    pub fn as_bool(&self) -> Result<bool, DriverError> {
        self.value
            .as_bool()
            .ok_or_else(|| self.wrong_type("true or false"))
    }

    /// The value as text, consuming this wrapper.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::WrongType`] when the value is not a string.
    pub fn into_string(self) -> Result<String, DriverError> {
        match self.value {
            Value::String(text) => Ok(text),
            other => Err(DriverError::WrongType {
                check: self.check,
                expected: "text",
                actual: describe_type(&other),
            }),
        }
    }

    /// The value as the JSON the game sent, for lists, objects, and anything else.
    #[must_use]
    pub fn as_json(&self) -> &Value {
        &self.value
    }
}

/// The result of one command that finished without failing.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandOutput {
    pub(crate) index: usize,
    pub(crate) command: String,
    pub(crate) value: Option<Value>,
    pub(crate) message: Option<String>,
}

impl CommandOutput {
    /// How many commands the driver sent before this one, counting from 0.
    #[must_use]
    pub fn index(&self) -> usize {
        self.index
    }

    /// The command in a short readable form.
    #[must_use]
    pub fn command(&self) -> &str {
        &self.command
    }

    /// What the command produced: a `read`'s value, a screenshot's `{path, region, clipped}`, or
    /// the reply of a `remote` method. None for every other command.
    #[must_use]
    pub fn value(&self) -> Option<&Value> {
        self.value.as_ref()
    }

    /// A note from the game, such as the problem of a `read` whose check returned an error.
    #[must_use]
    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// The value, consuming the output.
    #[must_use]
    pub fn into_value(self) -> Option<Value> {
        self.value
    }
}

/// A screenshot the game saved. The file exists while this value is in your hands, until the
/// driver is dropped and removes its temp folder.
#[derive(Debug, Clone, PartialEq)]
pub struct Screenshot {
    pub(crate) path: PathBuf,
    pub(crate) details: Option<Value>,
    pub(crate) image: Option<[u32; 2]>,
}

impl Screenshot {
    /// The absolute path of the PNG file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// What the game reported about the capture (`path`, `region`, and `clipped`), when it said.
    #[must_use]
    pub fn details(&self) -> Option<&Value> {
        self.details.as_ref()
    }

    /// The width and height of the saved file in pixels, when the game reported them.
    #[must_use]
    pub fn image_size(&self) -> Option<[u32; 2]> {
        self.image
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn numbers_text_and_booleans_convert() {
        assert_eq!(CheckValue::new("hp", json!(20)).as_i64().ok(), Some(20));
        assert_eq!(CheckValue::new("hp", json!(20)).as_f64().ok(), Some(20.0));
        assert_eq!(CheckValue::new("x", json!(1.5)).as_f64().ok(), Some(1.5));
        assert_eq!(
            CheckValue::new("on", json!(true)).as_bool().ok(),
            Some(true)
        );
        assert_eq!(
            CheckValue::new("name", json!("Ayla")).into_string().ok(),
            Some("Ayla".to_owned())
        );
        assert_eq!(
            CheckValue::new("l", json!([1, 2])).as_json(),
            &json!([1, 2])
        );
    }

    #[test]
    fn display_shows_text_plain_and_other_values_as_json() {
        assert_eq!(CheckValue::new("a", json!("Ayla")).to_string(), "Ayla");
        assert_eq!(CheckValue::new("a", json!(20)).to_string(), "20");
        assert_eq!(
            CheckValue::new("a", json!([1, "x"])).to_string(),
            "[1,\"x\"]"
        );
        assert_eq!(CheckValue::new("a", Value::Null).to_string(), "null");
    }

    #[test]
    fn a_wrong_type_names_the_check_and_the_actual_value() {
        let error = CheckValue::new("player_hp", json!("high"))
            .as_i64()
            .expect_err("text is not a number");
        assert_eq!(
            error.to_string(),
            "check \"player_hp\" holds a string \"high\", but a whole number was asked for"
        );
        let fractional = CheckValue::new("x", json!(1.5))
            .as_i64()
            .expect_err("not whole");
        assert!(
            fractional.to_string().contains("a number 1.5"),
            "{fractional}"
        );
        let null = CheckValue::new("x", Value::Null)
            .as_bool()
            .expect_err("null");
        assert_eq!(
            null.to_string(),
            "check \"x\" holds null, but true or false was asked for"
        );
        let list = CheckValue::new("x", json!([1]))
            .into_string()
            .expect_err("list");
        assert!(list.to_string().contains("a list [1]"), "{list}");
    }
}
