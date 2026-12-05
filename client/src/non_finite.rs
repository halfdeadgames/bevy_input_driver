// Keep in step with the `non_finite` module in src/checks.rs: a fix in one belongs in both.
//! Turns a value into JSON and finds the first NaN or infinity inside it, because `serde_json`
//! would silently write each of them as `null`.

use serde::{
    Serialize,
    ser::{
        self, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant, SerializeTuple,
        SerializeTupleStruct, SerializeTupleVariant,
    },
};
use serde_json::{Error, Value};

/// Why a value given to a builder cannot be sent: the builder's name for it and what is wrong.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ValueProblem {
    /// What the caller wrote, such as `equals` or `with("row")`.
    pub(crate) field: String,
    /// The rest of the sentence, such as `is NaN at [2].speed; numbers must be finite`.
    pub(crate) detail: String,
}

impl ValueProblem {
    /// The sentence with the name of the command in front.
    pub(crate) fn message(&self, command: &str) -> String {
        format!("{command} {} {}", self.field, self.detail)
    }
}

/// The value as JSON, plus the first problem found: a NaN or infinity at any depth, or any other
/// error `serde_json` reports. On a problem the value is `null`.
pub(crate) fn checked_value<T: Serialize + ?Sized>(
    field: impl Into<String>,
    value: &T,
) -> (Value, Option<ValueProblem>) {
    let problem = |detail: String| ValueProblem {
        field: field.into(),
        detail,
    };
    let json = match serde_json::to_value(value) {
        Ok(json) => json,
        Err(error) => {
            return (
                Value::Null,
                Some(problem(format!(
                    "cannot be turned into JSON: {error}; give a value that serializes"
                ))),
            );
        }
    };
    let mut state = State::default();
    if let Err(error) = value.serialize(Finder { state: &mut state }) {
        return (
            Value::Null,
            Some(problem(format!(
                "cannot be turned into JSON: {error}; give a value that serializes"
            ))),
        );
    }
    match state.found {
        Some((number, path)) => {
            let place = match path.trim_start_matches('.') {
                "" => String::new(),
                place => format!(" at {place}"),
            };
            (
                Value::Null,
                Some(problem(format!(
                    "is {number}{place}; numbers must be finite"
                ))),
            )
        }
        None => (json, None),
    }
}

#[derive(Default)]
struct State {
    /// Where the serializer is now, such as `[2].speed`.
    path: String,
    /// The first non-finite number and the path it sits at.
    found: Option<(f64, String)>,
}

impl State {
    fn note(&mut self, value: f64) {
        if self.found.is_none() && !value.is_finite() {
            self.found = Some((value, self.path.clone()));
        }
    }

    fn nested<T: ?Sized + Serialize>(&mut self, segment: &str, value: &T) -> Result<(), Error> {
        let length = self.path.len();
        self.path.push_str(segment);
        let result = value.serialize(Finder { state: self });
        self.path.truncate(length);
        result
    }
}

// A serializer that writes nothing and only notes the first NaN or infinity it is given.
struct Finder<'state> {
    state: &'state mut State,
}

// The compound values: where in a sequence, struct, or map the next element sits.
struct Compound<'state> {
    state: &'state mut State,
    index: usize,
    key: String,
}

impl<'state> Finder<'state> {
    fn compound(self) -> Result<Compound<'state>, Error> {
        Ok(Compound {
            state: self.state,
            index: 0,
            key: String::new(),
        })
    }
}

macro_rules! ignore_scalars {
    ($($method:ident($type:ty)),* $(,)?) => {
        $(fn $method(self, _value: $type) -> Result<(), Error> { Ok(()) })*
    };
}

impl<'state> ser::Serializer for Finder<'state> {
    type Ok = ();
    type Error = Error;
    type SerializeSeq = Compound<'state>;
    type SerializeTuple = Compound<'state>;
    type SerializeTupleStruct = Compound<'state>;
    type SerializeTupleVariant = Compound<'state>;
    type SerializeMap = Compound<'state>;
    type SerializeStruct = Compound<'state>;
    type SerializeStructVariant = Compound<'state>;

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

    fn serialize_f32(self, value: f32) -> Result<(), Error> {
        self.state.note(f64::from(value));
        Ok(())
    }

    fn serialize_f64(self, value: f64) -> Result<(), Error> {
        self.state.note(value);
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

    fn serialize_seq(self, _length: Option<usize>) -> Result<Compound<'state>, Error> {
        self.compound()
    }

    fn serialize_tuple(self, _length: usize) -> Result<Compound<'state>, Error> {
        self.compound()
    }

    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        _length: usize,
    ) -> Result<Compound<'state>, Error> {
        self.compound()
    }

    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _index: u32,
        _variant: &'static str,
        _length: usize,
    ) -> Result<Compound<'state>, Error> {
        self.compound()
    }

    fn serialize_map(self, _length: Option<usize>) -> Result<Compound<'state>, Error> {
        self.compound()
    }

    fn serialize_struct(
        self,
        _name: &'static str,
        _length: usize,
    ) -> Result<Compound<'state>, Error> {
        self.compound()
    }

    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _index: u32,
        _variant: &'static str,
        _length: usize,
    ) -> Result<Compound<'state>, Error> {
        self.compound()
    }
}

impl Compound<'_> {
    fn element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
        let segment = format!("[{}]", self.index);
        self.index += 1;
        self.state.nested(&segment, value)
    }

    fn field<T: ?Sized + Serialize>(&mut self, name: &str, value: &T) -> Result<(), Error> {
        self.state.nested(&format!(".{name}"), value)
    }
}

impl SerializeSeq for Compound<'_> {
    type Ok = ();
    type Error = Error;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
        self.element(value)
    }

    fn end(self) -> Result<(), Error> {
        Ok(())
    }
}

impl SerializeTuple for Compound<'_> {
    type Ok = ();
    type Error = Error;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
        self.element(value)
    }

    fn end(self) -> Result<(), Error> {
        Ok(())
    }
}

impl SerializeTupleStruct for Compound<'_> {
    type Ok = ();
    type Error = Error;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
        self.element(value)
    }

    fn end(self) -> Result<(), Error> {
        Ok(())
    }
}

impl SerializeTupleVariant for Compound<'_> {
    type Ok = ();
    type Error = Error;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
        self.element(value)
    }

    fn end(self) -> Result<(), Error> {
        Ok(())
    }
}

impl SerializeMap for Compound<'_> {
    type Ok = ();
    type Error = Error;

    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), Error> {
        // A key that is not text is only named in the path; `serde_json` refuses it itself.
        self.key = match serde_json::to_value(key) {
            Ok(Value::String(text)) => text,
            Ok(other) => other.to_string(),
            Err(_) => String::new(),
        };
        Ok(())
    }

    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
        let key = std::mem::take(&mut self.key);
        self.field(&key, value)
    }

    fn end(self) -> Result<(), Error> {
        Ok(())
    }
}

impl SerializeStruct for Compound<'_> {
    type Ok = ();
    type Error = Error;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        name: &'static str,
        value: &T,
    ) -> Result<(), Error> {
        self.field(name, value)
    }

    fn end(self) -> Result<(), Error> {
        Ok(())
    }
}

impl SerializeStructVariant for Compound<'_> {
    type Ok = ();
    type Error = Error;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        name: &'static str,
        value: &T,
    ) -> Result<(), Error> {
        self.field(name, value)
    }

    fn end(self) -> Result<(), Error> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn detail_of<T: Serialize>(value: &T) -> Option<String> {
        checked_value("equals", value)
            .1
            .map(|problem| problem.detail)
    }

    #[test]
    fn finds_non_finite_floats_at_any_depth_and_names_the_place() {
        assert_eq!(
            detail_of(&f32::NAN).as_deref(),
            Some("is NaN; numbers must be finite")
        );
        assert_eq!(
            detail_of(&[0.0, f64::INFINITY]).as_deref(),
            Some("is inf at [1]; numbers must be finite")
        );
        assert_eq!(
            detail_of(&(1, Some(f32::NEG_INFINITY))).as_deref(),
            Some("is -inf at [1]; numbers must be finite")
        );
        assert_eq!(
            detail_of(&json!({"a": [1]})),
            None,
            "a finite value has no problem"
        );
    }

    #[test]
    fn names_struct_fields_after_sequence_positions() {
        #[derive(Serialize)]
        struct Unit {
            speed: f64,
        }
        let units = vec![
            Unit { speed: 1.0 },
            Unit { speed: 2.0 },
            Unit { speed: f64::NAN },
        ];
        assert_eq!(
            detail_of(&units).as_deref(),
            Some("is NaN at [2].speed; numbers must be finite")
        );
    }

    #[test]
    fn names_map_keys() {
        let mut map = std::collections::BTreeMap::new();
        map.insert("speed", f64::INFINITY);
        assert_eq!(
            detail_of(&map).as_deref(),
            Some("is inf at speed; numbers must be finite")
        );
    }

    #[test]
    fn a_finite_value_keeps_its_json() {
        assert_eq!(
            checked_value("equals", &json!({"row": 3})),
            (json!({"row": 3}), None)
        );
        assert_eq!(checked_value("equals", &20), (json!(20), None));
        assert_eq!(checked_value("equals", "Playing"), (json!("Playing"), None));
    }

    #[test]
    fn other_serialize_errors_are_reported() {
        let mut map = std::collections::BTreeMap::new();
        map.insert([1, 2], 3);
        let (value, problem) = checked_value("equals", &map);
        assert_eq!(value, Value::Null);
        let problem = problem.expect("a problem");
        assert!(problem.detail.starts_with("cannot be turned into JSON"));
    }
}
