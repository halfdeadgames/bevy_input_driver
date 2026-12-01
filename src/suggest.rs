//! Messages for enum-valued command fields (keys, mouse buttons, gamepad buttons and axes, touch
//! phases, and scroll units) whose value is not a known name.
//!
//! Serde's own message for an unknown `KeyCode` lists all 190 names and carries no position. The
//! text here names the kind of value, suggests the closest name, and never prints a long list.
//! Both script formats use it: `.drive` text checks each value where it knows the column, and JSON
//! commands check after serde fails.

use std::sync::OnceLock;

use bevy::{
    input::{
        gamepad::{GamepadAxis, GamepadButton},
        keyboard::KeyCode,
        mouse::MouseButton,
    },
    reflect::{Typed, enums::VariantInfo},
};
use serde::de::{
    IntoDeserializer,
    value::{Error as ValueError, StrDeserializer},
};
use serde_json::Value;

use crate::{
    gamepad_injection::{deserialize_gamepad_axis, deserialize_gamepad_button},
    text_script::{closest, did_you_mean},
};

/// The JSON fields that can hold an enum name, in any command.
const NAME_FIELDS: [&str; 5] = ["key", "button", "axis", "unit", "phase"];

/// Names the crate's own `ScrollUnit` enum accepts (its serde names).
const SCROLL_UNIT_NAMES: [&str; 2] = ["line", "pixel"];

/// Names the crate's own `TouchCommandPhase` enum accepts (its serde names).
const TOUCH_PHASE_NAMES: [&str; 4] = ["started", "moved", "ended", "canceled"];

/// Which enum a command field holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NameKind {
    /// A `KeyCode`.
    Key,
    /// A `MouseButton`.
    MouseButton,
    /// A `GamepadButton`.
    GamepadButton,
    /// A `GamepadAxis`.
    GamepadAxis,
    /// A `TouchCommandPhase`.
    TouchPhase,
    /// A `ScrollUnit`.
    ScrollUnit,
}

impl NameKind {
    /// The kind of enum the named field of the named command holds, if it holds one.
    pub(crate) fn for_field(command: &str, field: &str) -> Option<Self> {
        match (command, field) {
            ("key_down" | "key_up" | "key_tap", "key") => Some(Self::Key),
            ("mouse_down" | "mouse_up" | "click" | "drag", "button") => Some(Self::MouseButton),
            ("gamepad_button", "button") => Some(Self::GamepadButton),
            ("gamepad_axis", "axis") => Some(Self::GamepadAxis),
            ("touch", "phase") => Some(Self::TouchPhase),
            ("scroll", "unit") => Some(Self::ScrollUnit),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Key => "key",
            Self::MouseButton => "mouse button",
            Self::GamepadButton => "gamepad button",
            Self::GamepadAxis => "gamepad axis",
            Self::TouchPhase => "touch phase",
            Self::ScrollUnit => "scroll unit",
        }
    }

    fn plural_label(self) -> &'static str {
        match self {
            Self::Key => "keys",
            Self::MouseButton => "mouse buttons",
            Self::GamepadButton => "gamepad buttons",
            Self::GamepadAxis => "gamepad axes",
            Self::TouchPhase => "touch phases",
            Self::ScrollUnit => "scroll units",
        }
    }

    // Words that start many names, so that `I` can find `KeyI` and `up` can find `ArrowUp`.
    fn prefixes(self) -> &'static [&'static str] {
        match self {
            Self::Key => &["Key", "Digit", "Numpad", "Arrow"],
            _ => &[],
        }
    }

    // The names a script may write, exactly as the parser accepts them. Built once per kind, so
    // checking a valid name costs a lookup and no allocation.
    fn names(self) -> &'static [String] {
        static KEY: OnceLock<Vec<String>> = OnceLock::new();
        static MOUSE_BUTTON: OnceLock<Vec<String>> = OnceLock::new();
        static GAMEPAD_BUTTON: OnceLock<Vec<String>> = OnceLock::new();
        static GAMEPAD_AXIS: OnceLock<Vec<String>> = OnceLock::new();
        static TOUCH_PHASE: OnceLock<Vec<String>> = OnceLock::new();
        static SCROLL_UNIT: OnceLock<Vec<String>> = OnceLock::new();
        let cache = match self {
            Self::Key => &KEY,
            Self::MouseButton => &MOUSE_BUTTON,
            Self::GamepadButton => &GAMEPAD_BUTTON,
            Self::GamepadAxis => &GAMEPAD_AXIS,
            Self::TouchPhase => &TOUCH_PHASE,
            Self::ScrollUnit => &SCROLL_UNIT,
        };
        cache.get_or_init(|| self.build_names())
    }

    fn build_names(self) -> Vec<String> {
        match self {
            Self::Key => unit_variant_names::<KeyCode>(),
            Self::MouseButton => unit_variant_names::<MouseButton>(),
            // The scripts spell these in snake_case, so Bevy's variant names are converted and
            // only the results the parser really accepts are kept.
            Self::GamepadButton => unit_variant_names::<GamepadButton>()
                .iter()
                .map(|name| snake_case(name))
                .filter(|name| gamepad_button_is_accepted(name))
                .collect(),
            Self::GamepadAxis => unit_variant_names::<GamepadAxis>()
                .iter()
                .map(|name| snake_case(name))
                .filter(|name| gamepad_axis_is_accepted(name))
                .collect(),
            Self::TouchPhase => TOUCH_PHASE_NAMES.map(str::to_owned).to_vec(),
            Self::ScrollUnit => SCROLL_UNIT_NAMES.map(str::to_owned).to_vec(),
        }
    }

    // What to say when nothing is close: where the names live, or the names when there are few.
    fn no_match_hint(self, names: &[String]) -> String {
        match self {
            Self::Key => "; see KeyCode in the Bevy docs for the names".to_owned(),
            Self::GamepadButton => {
                "; see GamepadButton in the Bevy docs, written in snake_case such as south or \
                 d_pad_up"
                    .to_owned()
            }
            _ => format!("; the {} are {}", self.plural_label(), names.join(", ")),
        }
    }
}

// The unit variants of a reflected enum. Tuple variants such as `KeyCode::Unidentified` and
// `MouseButton::Other` are left out: a bare word cannot name them.
fn unit_variant_names<Enumeration: Typed>() -> Vec<String> {
    Enumeration::type_info().as_enum().map_or_else(
        |_| Vec::new(),
        |info| {
            info.iter()
                .filter_map(|variant| match variant {
                    VariantInfo::Unit(unit) => Some(unit.name().to_owned()),
                    _ => None,
                })
                .collect()
        },
    )
}

// `DPadUp` becomes `d_pad_up` and `LeftTrigger2` becomes `left_trigger2`.
fn snake_case(name: &str) -> String {
    let characters: Vec<char> = name.chars().collect();
    let mut snake = String::new();
    for (index, character) in characters.iter().enumerate() {
        if index > 0 && character.is_uppercase() {
            let previous = characters[index - 1];
            let next_is_lowercase = characters
                .get(index + 1)
                .is_some_and(|next| next.is_lowercase());
            if previous.is_lowercase()
                || previous.is_ascii_digit()
                || (previous.is_uppercase() && next_is_lowercase)
            {
                snake.push('_');
            }
        }
        snake.extend(character.to_lowercase());
    }
    snake
}

fn gamepad_button_is_accepted(name: &str) -> bool {
    let deserializer: StrDeserializer<'_, ValueError> = name.into_deserializer();
    deserialize_gamepad_button(deserializer).is_ok()
}

fn gamepad_axis_is_accepted(name: &str) -> bool {
    let deserializer: StrDeserializer<'_, ValueError> = name.into_deserializer();
    deserialize_gamepad_axis(deserializer).is_ok()
}

// Lowercase without underscores, so `d_pad_up`, `DPadUp`, and `dpadup` compare equal.
fn normalized(name: &str) -> String {
    name.chars()
        .filter(|character| *character != '_')
        .flat_map(char::to_lowercase)
        .collect()
}

// The name a script most likely meant: a case-insensitive match, then a match once a known prefix
// is added, then the closest spelling.
fn likely_name<'names>(
    kind: NameKind,
    value: &str,
    names: &'names [String],
) -> Option<&'names str> {
    let find = |wanted: &str| {
        let wanted = normalized(wanted);
        names
            .iter()
            .find(|name| normalized(name) == wanted)
            .map(String::as_str)
    };
    find(value)
        .or_else(|| {
            kind.prefixes()
                .iter()
                .find_map(|prefix| find(&format!("{prefix}{value}")))
        })
        .or_else(|| closest(value, names.iter().map(String::as_str)))
}

/// The problem with `value` as a name of the given kind, or none when it is a known name.
pub(crate) fn unknown_name_message(kind: NameKind, value: &str) -> Option<String> {
    let names = kind.names();
    if names.iter().any(|name| name == value) {
        return None;
    }
    let hint = likely_name(kind, value, names).map_or_else(
        || kind.no_match_hint(names),
        |name| did_you_mean(Some(name)),
    );
    Some(format!("unknown {} \"{value}\"{hint}", kind.label()))
}

/// The problem with an enum-valued field of a decoded JSON command, if one has an unknown name.
/// The message names the command and the field. Values that are not strings are left to serde.
pub(crate) fn json_name_problem(command_value: &Value) -> Option<String> {
    let object = command_value.as_object()?;
    let command = object.get("command")?.as_str()?;
    NAME_FIELDS.iter().find_map(|field| {
        let kind = NameKind::for_field(command, field)?;
        let text = object.get(*field)?.as_str()?;
        unknown_name_message(kind, text)
            .map(|message| format!("{command} field \"{field}\": {message}"))
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::commands::{ScrollUnit, TouchCommandPhase};

    fn message(kind: NameKind, value: &str) -> String {
        unknown_name_message(kind, value).expect("the name should be unknown")
    }

    #[test]
    fn known_names_have_no_problem() {
        assert_eq!(unknown_name_message(NameKind::Key, "KeyI"), None);
        assert_eq!(unknown_name_message(NameKind::MouseButton, "Left"), None);
        assert_eq!(
            unknown_name_message(NameKind::GamepadButton, "d_pad_up"),
            None
        );
        assert_eq!(
            unknown_name_message(NameKind::GamepadAxis, "left_stick_x"),
            None
        );
        assert_eq!(unknown_name_message(NameKind::TouchPhase, "ended"), None);
        assert_eq!(unknown_name_message(NameKind::ScrollUnit, "pixel"), None);
    }

    #[test]
    fn every_offered_name_is_one_serde_accepts() {
        for name in NameKind::Key.names() {
            serde_json::from_value::<KeyCode>(json!(name)).expect(name);
        }
        for name in NameKind::MouseButton.names() {
            serde_json::from_value::<MouseButton>(json!(name)).expect(name);
        }
        for name in NameKind::TouchPhase.names() {
            serde_json::from_value::<TouchCommandPhase>(json!(name)).expect(name);
        }
        for name in NameKind::ScrollUnit.names() {
            serde_json::from_value::<ScrollUnit>(json!(name)).expect(name);
        }
        assert_eq!(NameKind::GamepadButton.names().len(), 19);
        assert_eq!(NameKind::GamepadAxis.names().len(), 6);
    }

    #[test]
    fn tuple_variants_are_never_offered() {
        assert!(
            !NameKind::Key
                .names()
                .iter()
                .any(|name| name == "Unidentified")
        );
        assert!(
            !NameKind::MouseButton
                .names()
                .iter()
                .any(|name| name == "Other")
        );
        assert_eq!(
            message(NameKind::Key, "Unidentified"),
            "unknown key \"Unidentified\"; see KeyCode in the Bevy docs for the names"
        );
    }

    #[test]
    fn a_key_matches_by_case_then_prefix_then_spelling() {
        assert_eq!(
            message(NameKind::Key, "space"),
            "unknown key \"space\"; did you mean \"Space\"?"
        );
        assert_eq!(
            message(NameKind::Key, "I"),
            "unknown key \"I\"; did you mean \"KeyI\"?"
        );
        assert_eq!(
            message(NameKind::Key, "1"),
            "unknown key \"1\"; did you mean \"Digit1\"?"
        );
        assert_eq!(
            message(NameKind::Key, "up"),
            "unknown key \"up\"; did you mean \"ArrowUp\"?"
        );
        assert_eq!(
            message(NameKind::Key, "Spce"),
            "unknown key \"Spce\"; did you mean \"Space\"?"
        );
    }

    #[test]
    fn a_key_with_no_close_name_points_at_the_bevy_docs() {
        assert_eq!(
            message(NameKind::Key, "Zzzzzz"),
            "unknown key \"Zzzzzz\"; see KeyCode in the Bevy docs for the names"
        );
    }

    #[test]
    fn a_mouse_button_matches_and_lists_its_few_names() {
        assert_eq!(
            message(NameKind::MouseButton, "left"),
            "unknown mouse button \"left\"; did you mean \"Left\"?"
        );
        assert_eq!(
            message(NameKind::MouseButton, "Lft"),
            "unknown mouse button \"Lft\"; did you mean \"Left\"?"
        );
        assert_eq!(
            message(NameKind::MouseButton, "Banana"),
            "unknown mouse button \"Banana\"; the mouse buttons are Left, Right, Middle, Back, \
             Forward"
        );
    }

    #[test]
    fn a_gamepad_button_matches_snake_case_names() {
        assert_eq!(
            message(NameKind::GamepadButton, "South"),
            "unknown gamepad button \"South\"; did you mean \"south\"?"
        );
        assert_eq!(
            message(NameKind::GamepadButton, "DPadUp"),
            "unknown gamepad button \"DPadUp\"; did you mean \"d_pad_up\"?"
        );
        assert_eq!(
            message(NameKind::GamepadButton, "sout"),
            "unknown gamepad button \"sout\"; did you mean \"south\"?"
        );
        assert_eq!(
            message(NameKind::GamepadButton, "cross"),
            "unknown gamepad button \"cross\"; see GamepadButton in the Bevy docs, written in \
             snake_case such as south or d_pad_up"
        );
    }

    #[test]
    fn a_gamepad_axis_matches_and_lists_its_names() {
        assert_eq!(
            message(NameKind::GamepadAxis, "LeftStickX"),
            "unknown gamepad axis \"LeftStickX\"; did you mean \"left_stick_x\"?"
        );
        assert_eq!(
            message(NameKind::GamepadAxis, "tilt"),
            "unknown gamepad axis \"tilt\"; the gamepad axes are left_stick_x, left_stick_y, \
             left_z, right_stick_x, right_stick_y, right_z"
        );
    }

    #[test]
    fn a_touch_phase_matches_and_lists_its_names() {
        assert_eq!(
            message(NameKind::TouchPhase, "Started"),
            "unknown touch phase \"Started\"; did you mean \"started\"?"
        );
        assert_eq!(
            message(NameKind::TouchPhase, "start"),
            "unknown touch phase \"start\"; did you mean \"started\"?"
        );
        assert_eq!(
            message(NameKind::TouchPhase, "dragged"),
            "unknown touch phase \"dragged\"; the touch phases are started, moved, ended, \
             canceled"
        );
    }

    #[test]
    fn a_scroll_unit_matches_and_lists_its_names() {
        assert_eq!(
            message(NameKind::ScrollUnit, "Pixel"),
            "unknown scroll unit \"Pixel\"; did you mean \"pixel\"?"
        );
        assert_eq!(
            message(NameKind::ScrollUnit, "pixels"),
            "unknown scroll unit \"pixels\"; did you mean \"pixel\"?"
        );
        assert_eq!(
            message(NameKind::ScrollUnit, "page"),
            "unknown scroll unit \"page\"; the scroll units are line, pixel"
        );
    }

    #[test]
    fn a_json_command_names_the_field() {
        let command = json!({"command": "key_tap", "key": "I"});
        assert_eq!(
            json_name_problem(&command).as_deref(),
            Some("key_tap field \"key\": unknown key \"I\"; did you mean \"KeyI\"?")
        );
        assert_eq!(
            json_name_problem(&json!({"command": "key_tap", "key": "KeyI"})),
            None
        );
        assert_eq!(
            json_name_problem(&json!({"command": "log", "key": "I"})),
            None
        );
        assert_eq!(
            json_name_problem(&json!({"command": "mouse_down", "button": {"Other": 4}})),
            None
        );
    }
}
