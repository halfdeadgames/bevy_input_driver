//! The `.drive` text script format: one command per line, written for people.
//!
//! Each line becomes the same JSON object a `.jsonl` line holds and then goes through
//! [`parse_command_value`], so defaults, validation, and value error messages are shared with
//! JSON. The format is specified in `docs/script-format.md`.
//!
//! ```text
//! # Comments start with a hash.
//! key_tap Space hold_frames=3
//! click cell(column=3, row=5)
//! wait_seconds 250ms
//! expect player_hp >= 3
//! ```

use std::fmt;

use serde_json::{Map, Number, Value};

use crate::{
    commands::{DriverCommand, ParsedCommand, parse_command_value},
    suggest::{NameKind, unknown_name_message},
};

const COMMENT_START: char = '#';
const COMPARISON_CHARACTERS: &str = "=!<>";
const ATOM_STOPS: &str = ",()[]{}\"=<>!#";
const BARE_WORD_EXTRAS: &str = "_-./:\\";
const POSITION_FIELD: &str = "at";
const WITHIN_WORD: &str = "within";
const CONTAINS_WORD: &str = "contains";
const OF_WORD: &str = "of";
const ALWAYS_WORD: &str = "always";
const READ_COMMAND: &str = "read";
const SAME_FRAME_COMMAND: &str = "same_frame";
const INVALID_STRING: &str = "invalid quoted string: the escapes are \\\" \\\\ \\/ \\b \\f \\n \\r \\t \
                              and \\uXXXX, and a raw tab or control character must be escaped";

/// Why a text line is not a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextParseError {
    /// One-based column in characters, or none when the error concerns the whole line.
    pub column: Option<usize>,
    /// What was found and what was expected.
    pub message: String,
}

impl fmt::Display for TextParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.column {
            Some(column) => write!(formatter, "column {column}: {}", self.message),
            None => write!(formatter, "{}", self.message),
        }
    }
}

impl std::error::Error for TextParseError {}

type ParseResult<Output> = Result<Output, TextParseError>;

fn fail(column: usize, message: impl Into<String>) -> TextParseError {
    TextParseError {
        column: Some(column),
        message: make_invisible_characters_visible(&message.into()),
    }
}

pub(crate) fn is_invisible_character(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{00AD}'
                | '\u{061C}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{206F}'
                | '\u{FEFF}'
        )
}

// Messages echo script text, where a zero-width character would look like it is not there.
pub(crate) fn make_invisible_characters_visible(message: &str) -> String {
    if !message.chars().any(is_invisible_character) {
        return message.to_owned();
    }
    let mut visible = String::with_capacity(message.len());
    for character in message.chars() {
        if is_invisible_character(character) {
            visible.push_str(&format!("\\u{{{:x}}}", u32::from(character)));
        } else {
            visible.push(character);
        }
    }
    visible.push_str(" (contains an invisible character)");
    visible
}

/// What a field's value becomes in JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A string: a bare word, quoted text, or a number's source text.
    Text,
    /// A file path: as `Text`, and also any unquoted atom such as `./shots/menu.png`.
    Path,
    /// A JSON number.
    Number,
    /// `true` or `false`.
    Boolean,
    /// A number of seconds, or a duration converted to seconds.
    Seconds,
    /// A number of milliseconds, or a duration converted to milliseconds.
    Milliseconds,
    /// Any value.
    Any,
    /// `[x, y]`, a quoted entity name, or a target.
    Position,
    /// A screenshot region: a target call, or any value as for `Any`.
    Region,
    /// `[dx, dy]`: a pair of numbers, never a name or a target.
    Offset,
}

#[derive(Debug, Clone, Copy)]
struct FieldSpec {
    name: &'static str,
    kind: Kind,
    required: bool,
    hint: &'static str,
}

const fn required(name: &'static str, kind: Kind) -> FieldSpec {
    FieldSpec {
        name,
        kind,
        required: true,
        hint: "",
    }
}

const fn optional(name: &'static str, kind: Kind) -> FieldSpec {
    FieldSpec {
        name,
        kind,
        required: false,
        hint: "",
    }
}

impl FieldSpec {
    const fn hinted(self, hint: &'static str) -> Self {
        Self {
            name: self.name,
            kind: self.kind,
            required: self.required,
            hint,
        }
    }
}

// The first `positional` fields may be written without their name, in order. Every field may be
// written as `name=value`, with the exact JSON field name.
#[derive(Debug)]
struct CommandSpec {
    name: &'static str,
    example: &'static str,
    fields: &'static [FieldSpec],
    positional: usize,
}

impl CommandSpec {
    // `expect` and `wait_until` read a check and one comparison instead of plain fields.
    fn takes_comparison(&self) -> bool {
        self.name == "expect" || self.name == "wait_until"
    }

    // `read` names a check like `expect` does, but a comparison after it is an error.
    fn takes_check_line(&self) -> bool {
        self.takes_comparison() || self.name == READ_COMMAND
    }

    fn field_index(&self, name: &str) -> Option<usize> {
        self.fields.iter().position(|field| field.name == name)
    }
}

const KEY_HINT: &str = "a key such as KeyA or Space";
const TEXT_HINT: &str = "text such as \"Hello\"";
const PATH_HINT: &str = "a file path such as shots/menu.png";
const POSITION_HINT: &str = "a position such as [10, 20] or \"Start\"";
const FRAMES_HINT: &str = "a frame count such as 30";
const SLOT_HINT: &str = "a gamepad slot such as 0";

static COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "key_down",
        example: "key_down ShiftLeft",
        fields: &[
            required("key", Kind::Text).hinted(KEY_HINT),
            optional("text", Kind::Text),
        ],
        positional: 1,
    },
    CommandSpec {
        name: "key_up",
        example: "key_up ShiftLeft",
        fields: &[required("key", Kind::Text).hinted(KEY_HINT)],
        positional: 1,
    },
    CommandSpec {
        name: "key_tap",
        example: "key_tap Space hold_frames=3",
        fields: &[
            required("key", Kind::Text).hinted(KEY_HINT),
            optional("text", Kind::Text),
            optional("hold_frames", Kind::Number),
        ],
        positional: 1,
    },
    CommandSpec {
        name: "type_text",
        example: "type_text \"Hero 1\"",
        fields: &[required("text", Kind::Text).hinted(TEXT_HINT)],
        positional: 1,
    },
    CommandSpec {
        name: "mouse_move",
        example: "mouse_move [10, 20]",
        fields: &[required(POSITION_FIELD, Kind::Position).hinted(POSITION_HINT)],
        positional: 1,
    },
    CommandSpec {
        name: "mouse_down",
        example: "mouse_down button=Right",
        fields: &[optional("button", Kind::Text)],
        positional: 0,
    },
    CommandSpec {
        name: "mouse_up",
        example: "mouse_up",
        fields: &[optional("button", Kind::Text)],
        positional: 0,
    },
    CommandSpec {
        name: "click",
        example: "click \"Start\"",
        fields: &[
            optional(POSITION_FIELD, Kind::Position),
            optional("button", Kind::Text),
        ],
        positional: 1,
    },
    CommandSpec {
        name: "drag",
        example: "drag [10, 20] [200, 20] frames=30 button=Right",
        fields: &[
            required("from", Kind::Position).hinted(POSITION_HINT),
            optional("to", Kind::Position),
            optional("by", Kind::Offset),
            optional("button", Kind::Text),
            optional("frames", Kind::Number),
        ],
        positional: 2,
    },
    CommandSpec {
        name: "scroll",
        example: "scroll 0 -3 unit=pixel",
        fields: &[
            optional("x", Kind::Number),
            optional("y", Kind::Number),
            optional("unit", Kind::Text),
        ],
        positional: 2,
    },
    CommandSpec {
        name: "touch",
        example: "touch started [5, 6] id=1",
        fields: &[
            required("phase", Kind::Text).hinted("a phase such as started, moved, or ended"),
            required(POSITION_FIELD, Kind::Position).hinted(POSITION_HINT),
            optional("id", Kind::Number),
        ],
        positional: 2,
    },
    CommandSpec {
        name: "touch_drag",
        example: "touch_drag [0, 0] [90, 90] frames=20",
        fields: &[
            required("from", Kind::Position).hinted(POSITION_HINT),
            optional("to", Kind::Position),
            optional("by", Kind::Offset),
            optional("id", Kind::Number),
            optional("frames", Kind::Number),
        ],
        positional: 2,
    },
    CommandSpec {
        name: "pinch",
        example: "pinch 0.5",
        fields: &[required("delta", Kind::Number).hinted("an amount such as 0.5")],
        positional: 1,
    },
    CommandSpec {
        name: "rotate",
        example: "rotate -0.25",
        fields: &[required("delta", Kind::Number).hinted("an amount such as 0.5")],
        positional: 1,
    },
    CommandSpec {
        name: "pan",
        example: "pan 10 -4",
        fields: &[
            required("x", Kind::Number).hinted("x and y amounts such as 10 -4"),
            required("y", Kind::Number).hinted("x and y amounts such as 10 -4"),
        ],
        positional: 2,
    },
    CommandSpec {
        name: "double_tap",
        example: "double_tap",
        fields: &[],
        positional: 0,
    },
    CommandSpec {
        name: "gamepad_connect",
        example: "gamepad_connect 0",
        fields: &[required("gamepad", Kind::Number).hinted(SLOT_HINT)],
        positional: 1,
    },
    CommandSpec {
        name: "gamepad_disconnect",
        example: "gamepad_disconnect 0",
        fields: &[required("gamepad", Kind::Number).hinted(SLOT_HINT)],
        positional: 1,
    },
    CommandSpec {
        name: "gamepad_button",
        example: "gamepad_button 0 south 1.0",
        fields: &[
            required("gamepad", Kind::Number).hinted(SLOT_HINT),
            required("button", Kind::Text).hinted("a button such as south"),
            required("value", Kind::Number).hinted("a value from 0.0 to 1.0"),
        ],
        positional: 3,
    },
    CommandSpec {
        name: "gamepad_axis",
        example: "gamepad_axis 0 left_stick_x -0.5",
        fields: &[
            required("gamepad", Kind::Number).hinted(SLOT_HINT),
            required("axis", Kind::Text).hinted("an axis such as left_stick_x"),
            required("value", Kind::Number).hinted("a value from -1.0 to 1.0"),
        ],
        positional: 3,
    },
    CommandSpec {
        name: "wait_frames",
        example: "wait_frames 120",
        fields: &[required("frames", Kind::Number).hinted(FRAMES_HINT)],
        positional: 1,
    },
    CommandSpec {
        name: "wait_seconds",
        example: "wait_seconds 250ms",
        fields: &[required("seconds", Kind::Seconds).hinted("a time such as 2 or 250ms")],
        positional: 1,
    },
    CommandSpec {
        name: "wait_until_drawn",
        example: "wait_until_drawn timeout_seconds=30s",
        fields: &[
            optional("timeout_seconds", Kind::Seconds),
            optional("settle_frames", Kind::Number),
        ],
        positional: 0,
    },
    CommandSpec {
        name: "wait_until",
        example: "wait_until GameState == Playing timeout_seconds=5s",
        fields: &[optional("timeout_seconds", Kind::Seconds)],
        positional: 0,
    },
    CommandSpec {
        name: "screenshot",
        example: "screenshot shots/menu.png",
        fields: &[
            required("path", Kind::Path).hinted(PATH_HINT),
            optional("region", Kind::Region),
            optional("padding", Kind::Number),
        ],
        positional: 1,
    },
    CommandSpec {
        name: "window_minimize",
        example: "window_minimize",
        fields: &[],
        positional: 0,
    },
    CommandSpec {
        name: "window_restore",
        example: "window_restore",
        fields: &[],
        positional: 0,
    },
    CommandSpec {
        name: "focus",
        example: "focus false",
        fields: &[required("focused", Kind::Boolean).hinted("true or false")],
        positional: 1,
    },
    CommandSpec {
        name: "resize",
        example: "resize 800 600",
        fields: &[
            required("width", Kind::Number).hinted("a width and a height such as 800 600"),
            required("height", Kind::Number).hinted("a width and a height such as 800 600"),
        ],
        positional: 2,
    },
    CommandSpec {
        name: "file_hover",
        example: "file_hover \"my save.json\"",
        fields: &[required("path", Kind::Path).hinted(PATH_HINT)],
        positional: 1,
    },
    CommandSpec {
        name: "file_drop",
        example: "file_drop saves/a.json",
        fields: &[required("path", Kind::Path).hinted(PATH_HINT)],
        positional: 1,
    },
    CommandSpec {
        name: "file_hover_cancel",
        example: "file_hover_cancel",
        fields: &[],
        positional: 0,
    },
    CommandSpec {
        name: "ime_enable",
        example: "ime_enable",
        fields: &[],
        positional: 0,
    },
    CommandSpec {
        name: "ime_preedit",
        example: "ime_preedit \"ni\" cursor=[0, 2]",
        fields: &[
            required("text", Kind::Text).hinted(TEXT_HINT),
            optional("cursor", Kind::Any),
        ],
        positional: 1,
    },
    CommandSpec {
        name: "ime_commit",
        example: "ime_commit \"你\"",
        fields: &[required("text", Kind::Text).hinted(TEXT_HINT)],
        positional: 1,
    },
    CommandSpec {
        name: "ime_disable",
        example: "ime_disable",
        fields: &[],
        positional: 0,
    },
    CommandSpec {
        name: "clipboard_set",
        example: "clipboard_set \"pasted text\"",
        fields: &[required("text", Kind::Text).hinted(TEXT_HINT)],
        positional: 1,
    },
    CommandSpec {
        name: "clipboard_restore",
        example: "clipboard_restore",
        fields: &[],
        positional: 0,
    },
    CommandSpec {
        name: "real_input",
        example: "real_input true",
        fields: &[required("blocked", Kind::Boolean).hinted("true or false")],
        positional: 1,
    },
    CommandSpec {
        name: "release_all",
        example: "release_all",
        fields: &[],
        positional: 0,
    },
    CommandSpec {
        name: "quit",
        example: "quit",
        fields: &[],
        positional: 0,
    },
    CommandSpec {
        name: "on_failure",
        example: "on_failure continue",
        fields: &[required("action", Kind::Text).hinted("stop, continue, or continue_expects")],
        positional: 1,
    },
    CommandSpec {
        name: "set_seed",
        example: "set_seed 42",
        fields: &[required("seed", Kind::Number).hinted("a seed such as 42")],
        positional: 1,
    },
    CommandSpec {
        name: "time_pause",
        example: "time_pause",
        fields: &[],
        positional: 0,
    },
    CommandSpec {
        name: "time_resume",
        example: "time_resume",
        fields: &[],
        positional: 0,
    },
    CommandSpec {
        name: "time_speed",
        example: "time_speed 2.0",
        fields: &[required("factor", Kind::Number).hinted("a factor such as 2.0")],
        positional: 1,
    },
    CommandSpec {
        name: "time_fixed_step",
        example: "time_fixed_step 16ms",
        fields: &[required("milliseconds", Kind::Milliseconds).hinted("a step such as 16ms")],
        positional: 1,
    },
    CommandSpec {
        name: "time_real",
        example: "time_real",
        fields: &[],
        positional: 0,
    },
    CommandSpec {
        name: "step_frames",
        example: "step_frames 120",
        fields: &[required("frames", Kind::Number).hinted(FRAMES_HINT)],
        positional: 1,
    },
    CommandSpec {
        name: "save_state",
        example: "save_state saves/before_bug.ron",
        fields: &[required("path", Kind::Path).hinted(PATH_HINT)],
        positional: 1,
    },
    CommandSpec {
        name: "load_state",
        example: "load_state saves/before_bug.ron",
        fields: &[required("path", Kind::Path).hinted(PATH_HINT)],
        positional: 1,
    },
    CommandSpec {
        name: "expect",
        example: "expect item_count(kind=Sword) == 2",
        fields: &[],
        positional: 0,
    },
    CommandSpec {
        name: "log",
        example: "log \"player ended at {player_position}\"",
        fields: &[required("text", Kind::Text).hinted(TEXT_HINT)],
        positional: 1,
    },
    CommandSpec {
        name: READ_COMMAND,
        example: "read GameState",
        fields: &[],
        positional: 0,
    },
    CommandSpec {
        name: "remote",
        example: "remote world.mutate_resources params={\"resource\": \"game::Score\", \"path\": \".points\", \"value\": 7}",
        fields: &[
            required("method", Kind::Text).hinted("a method name such as world.mutate_resources"),
            optional("params", Kind::Any),
        ],
        positional: 1,
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimeUnit {
    Seconds,
    Milliseconds,
}

#[derive(Debug)]
struct Item {
    column: usize,
    value: ItemValue,
}

#[derive(Debug)]
struct Argument {
    column: usize,
    name: String,
    value: Item,
}

#[derive(Debug)]
enum ItemValue {
    Word(String),
    Text(String),
    Number {
        number: Number,
        source: String,
    },
    Duration {
        amount: f64,
        unit: TimeUnit,
    },
    Boolean(bool),
    Null,
    List(Vec<Item>),
    Object(Value),
    Call {
        name: String,
        arguments: Vec<Argument>,
    },
}

fn describe(item: &Item) -> String {
    match &item.value {
        ItemValue::Word(word) => format!("bare word \"{word}\""),
        ItemValue::Text(text) => format!("quoted text \"{text}\""),
        ItemValue::Number { source, .. } => format!("number {source}"),
        ItemValue::Duration { .. } => "a duration".to_owned(),
        ItemValue::Boolean(flag) => format!("boolean {flag}"),
        ItemValue::Null => "null".to_owned(),
        ItemValue::List(_) => "a list".to_owned(),
        ItemValue::Object(_) => "an object".to_owned(),
        ItemValue::Call { name, .. } => format!("call {name}(...)"),
    }
}

fn is_atom_character(character: char) -> bool {
    !character.is_whitespace() && !ATOM_STOPS.contains(character)
}

fn is_bare_word(atom: &str) -> bool {
    let mut characters = atom.chars();
    characters
        .next()
        .is_some_and(|first| first.is_alphabetic() || first == '_')
        && characters
            .all(|character| character.is_alphanumeric() || BARE_WORD_EXTRAS.contains(character))
}

// Also true for near misses such as `.5` and `+5`, so they get the number message.
fn starts_like_number(atom: &str) -> bool {
    let unsigned = atom.strip_prefix(['-', '+']).unwrap_or(atom);
    let digits = unsigned.strip_prefix('.').unwrap_or(unsigned);
    digits
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_digit())
}

// A number, or a number followed at once by `s` or `ms`, which is a duration.
fn classify_number(column: usize, atom: &str) -> ParseResult<ItemValue> {
    let (number_text, unit) = if let Some(text) = atom.strip_suffix("ms") {
        (text, Some(TimeUnit::Milliseconds))
    } else if let Some(text) = atom.strip_suffix('s') {
        (text, Some(TimeUnit::Seconds))
    } else {
        (atom, None)
    };
    let number = serde_json::from_str::<Number>(number_text).map_err(|_| {
        if number_text.parse::<f64>().is_ok_and(f64::is_infinite) {
            return fail(column, format!("\"{atom}\" is too large for a number"));
        }
        fail(
            column,
            format!(
                "\"{atom}\" is not a valid number: use digits on both sides of a point, no \
                 leading zeros, and no \"+\"; a duration is a number followed by s or ms; if \
                 this is text, put it in quotes"
            ),
        )
    })?;
    match unit {
        None => Ok(ItemValue::Number {
            number,
            source: atom.to_owned(),
        }),
        Some(unit) => {
            let amount = number.as_f64().filter(|amount| amount.is_finite());
            amount
                .map(|amount| ItemValue::Duration { amount, unit })
                .ok_or_else(|| fail(column, format!("the duration \"{atom}\" is too large")))
        }
    }
}

fn convert_duration(
    column: usize,
    amount: f64,
    from: TimeUnit,
    to: TimeUnit,
) -> ParseResult<Value> {
    let converted = match (from, to) {
        (TimeUnit::Seconds, TimeUnit::Milliseconds) => amount * 1000.0,
        (TimeUnit::Milliseconds, TimeUnit::Seconds) => amount / 1000.0,
        _ => amount,
    };
    // Rounding hides float noise such as 0.07 * 1000 = 70.00000000000001.
    let rounded = (converted * 1_000_000.0).round() / 1_000_000.0;
    Number::from_f64(rounded)
        .map(Value::Number)
        .ok_or_else(|| fail(column, "the duration is too large"))
}

// Fields whose JSON type is an integer; a whole float such as 1e3 is accepted for them.
const INTEGER_FIELDS: [&str; 6] = [
    "frames",
    "hold_frames",
    "settle_frames",
    "id",
    "gamepad",
    "seed",
];

fn whole_number(number: &Number, source: &str, field: &str, column: usize) -> ParseResult<Value> {
    if number.is_i64() || number.is_u64() {
        return Ok(Value::Number(number.clone()));
    }
    let wrong = || {
        fail(
            column,
            format!("\"{field}\" must be a whole number, found {source}"),
        )
    };
    let value = number.as_f64().ok_or_else(wrong)?;
    if value.fract().abs() > 0.0 {
        return Err(wrong());
    }
    format!("{value:.0}")
        .parse::<i64>()
        .map(|whole| Value::Number(whole.into()))
        .map_err(|_| wrong())
}

fn expected_message(kind: Kind, field: &str, item: &Item) -> String {
    let wanted = match kind {
        Kind::Number => "a number",
        Kind::Seconds | Kind::Milliseconds => "a duration or number",
        Kind::Text | Kind::Path => "text",
        Kind::Boolean => "true or false",
        Kind::Any => "a value",
        Kind::Position => "a position ([x, y], a quoted entity name, or a target such as cell)",
        Kind::Region => {
            "a UI node's Name, a target call such as ui_text(text=\"Options\"), \
             or [x, y, width, height]"
        }
        Kind::Offset => "an offset such as [100, 0]",
    };
    format!(
        "expected {wanted} for \"{field}\", found {}",
        describe(item)
    )
}

fn call_arguments(arguments: &[Argument]) -> ParseResult<Map<String, Value>> {
    let mut map = Map::new();
    for argument in arguments {
        let value = convert_value(&argument.value, Kind::Any, &argument.name)?;
        if map.insert(argument.name.clone(), value).is_some() {
            return Err(fail(
                argument.column,
                format!("argument \"{}\" is given twice", argument.name),
            ));
        }
    }
    Ok(map)
}

fn pixel_pair(items: &[Item], column: usize, field: &str) -> ParseResult<[Value; 2]> {
    let [x_item, y_item] = items else {
        return Err(fail(
            column,
            format!(
                "a position must be [x, y] with two numbers, found {} items",
                items.len()
            ),
        ));
    };
    Ok([
        convert_value(x_item, Kind::Number, field)?,
        convert_value(y_item, Kind::Number, field)?,
    ])
}

fn call_target(name: &str, arguments: &[Argument]) -> ParseResult<Value> {
    let mut target = Map::new();
    target.insert("target".to_owned(), Value::String(name.to_owned()));
    for argument in arguments {
        if argument.name == "target" {
            return Err(fail(
                argument.column,
                "the argument name \"target\" is reserved for the target's own name",
            ));
        }
    }
    target.extend(call_arguments(arguments)?);
    Ok(Value::Object(target))
}

fn convert_position(item: &Item, field: &str) -> ParseResult<Value> {
    match &item.value {
        ItemValue::Text(name) => Ok(Value::String(name.clone())),
        ItemValue::Word(name) => {
            let mut target = Map::new();
            target.insert("target".to_owned(), Value::String(name.clone()));
            Ok(Value::Object(target))
        }
        ItemValue::Call { name, arguments } => call_target(name, arguments),
        // A raw JSON object passes through; parse_command_value validates it.
        ItemValue::Object(object) => Ok(object.clone()),
        ItemValue::List(items) => {
            let pair = pixel_pair(items, item.column, field)?;
            Ok(Value::Array(pair.into()))
        }
        _ => Err(fail(
            item.column,
            expected_message(Kind::Position, field, item),
        )),
    }
}

fn convert_value(item: &Item, kind: Kind, field: &str) -> ParseResult<Value> {
    if let ItemValue::Duration { amount, unit } = &item.value {
        let target = match kind {
            Kind::Seconds => TimeUnit::Seconds,
            Kind::Milliseconds => TimeUnit::Milliseconds,
            _ => {
                let advice = if matches!(
                    kind,
                    Kind::Text | Kind::Path | Kind::Position | Kind::Region | Kind::Any
                ) {
                    "; put text in quotes"
                } else {
                    ""
                };
                return Err(fail(
                    item.column,
                    format!("a duration like 5s is not accepted for \"{field}\"{advice}"),
                ));
            }
        };
        return convert_duration(item.column, *amount, *unit, target);
    }
    let wrong = || fail(item.column, expected_message(kind, field, item));
    match kind {
        Kind::Number | Kind::Seconds | Kind::Milliseconds => match &item.value {
            ItemValue::Number { number, source }
                if kind == Kind::Number && INTEGER_FIELDS.contains(&field) =>
            {
                whole_number(number, source, field, item.column)
            }
            ItemValue::Number { number, .. } => Ok(Value::Number(number.clone())),
            _ => Err(wrong()),
        },
        Kind::Text | Kind::Path => match &item.value {
            ItemValue::Word(text) | ItemValue::Text(text) => Ok(Value::String(text.clone())),
            ItemValue::Number { source, .. } => Ok(Value::String(source.clone())),
            _ => Err(wrong()),
        },
        Kind::Boolean => match &item.value {
            ItemValue::Boolean(flag) => Ok(Value::Bool(*flag)),
            _ => Err(wrong()),
        },
        Kind::Position => convert_position(item, field),
        Kind::Region => match &item.value {
            ItemValue::Call { name, arguments } => call_target(name, arguments),
            _ => convert_value(item, Kind::Any, field),
        },
        Kind::Offset => match &item.value {
            ItemValue::List(items) => {
                let pair = pixel_pair(items, item.column, field)?;
                Ok(Value::Array(pair.into()))
            }
            _ => Err(wrong()),
        },
        Kind::Any => match &item.value {
            ItemValue::Word(text) | ItemValue::Text(text) => Ok(Value::String(text.clone())),
            ItemValue::Number { number, .. } => Ok(Value::Number(number.clone())),
            ItemValue::Boolean(flag) => Ok(Value::Bool(*flag)),
            ItemValue::Null => Ok(Value::Null),
            ItemValue::Object(object) => Ok(object.clone()),
            ItemValue::List(items) => items
                .iter()
                .map(|element| convert_value(element, Kind::Any, field))
                .collect::<ParseResult<Vec<Value>>>()
                .map(Value::Array),
            ItemValue::Call { name, .. } => Err(fail(
                item.column,
                format!(
                    "a call like {name}(...) is not accepted for \"{field}\"; \
                     write a raw JSON object such as {{\"key\": value}}"
                ),
            )),
            ItemValue::Duration { .. } => Err(wrong()),
        },
    }
}

// Characters of one line, read left to right. Columns are one-based character positions.
struct Cursor {
    characters: Vec<char>,
    position: usize,
    command_column: usize,
}

impl Cursor {
    fn new(text: &str) -> Self {
        Self {
            characters: text.chars().collect(),
            position: 0,
            command_column: 1,
        }
    }

    fn peek(&self) -> Option<char> {
        self.characters.get(self.position).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.characters.get(self.position + offset).copied()
    }

    fn column(&self) -> usize {
        self.position + 1
    }

    fn end_column(&self) -> usize {
        self.characters.len() + 1
    }

    fn slice(&self, start: usize, end: usize) -> String {
        self.characters[start..end].iter().collect()
    }

    fn skip_blanks(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.position += 1;
        }
    }

    fn read_atom(&mut self) -> String {
        let start = self.position;
        while self.peek().is_some_and(is_atom_character) {
            self.position += 1;
        }
        self.slice(start, self.position)
    }

    fn peek_atom(&self) -> String {
        let mut end = self.position;
        while self
            .characters
            .get(end)
            .copied()
            .is_some_and(is_atom_character)
        {
            end += 1;
        }
        self.slice(self.position, end)
    }

    fn read_operator(&mut self) -> String {
        let start = self.position;
        while self
            .peek()
            .is_some_and(|character| COMPARISON_CHARACTERS.contains(character))
        {
            self.position += 1;
        }
        self.slice(start, self.position)
    }

    // What sits at the cursor, for "found ..." messages.
    fn found_here(&self) -> String {
        let atom = self.peek_atom();
        if atom.is_empty() {
            self.peek()
                .map_or_else(|| "the end of the line".to_owned(), String::from)
        } else {
            atom
        }
    }

    fn unexpected(&self) -> TextParseError {
        let column = self.column();
        match self.peek() {
            None => fail(column, "expected a value, found the end of the line"),
            Some(character) if character.is_whitespace() => {
                fail(column, "expected a value, found a space")
            }
            Some('(') if self.word_before_blanks().is_some() => {
                let word = self.word_before_blanks().unwrap_or_default();
                fail(
                    column,
                    format!("write the call as {word}(...) with no space before \"(\""),
                )
            }
            Some(character) => fail(column, format!("unexpected \"{character}\"")),
        }
    }

    // A value must end at a space or the end of the line.
    fn require_boundary(&self) -> ParseResult<()> {
        match self.peek() {
            None => Ok(()),
            Some(character) if character.is_whitespace() => Ok(()),
            Some(character) if COMPARISON_CHARACTERS.contains(character) => Err(fail(
                self.column(),
                "a comparison operator needs a space on both sides, as in \"hp >= 3\"",
            )),
            Some(character) => Err(fail(
                self.column(),
                format!(
                    "expected a space or the end of the line after a value, found \"{character}\""
                ),
            )),
        }
    }

    // After `name`, an `=` that is not the start of `==` makes it a `name=value` field. Field
    // names start with a letter or `_`, so `./a=b.png` stays a value (an unquoted path).
    fn take_field_name(&mut self) -> Option<String> {
        let start = self.position;
        let atom = self.read_atom();
        let looks_like_name = atom.starts_with(|first: char| first.is_alphabetic() || first == '_');
        if looks_like_name && self.peek() == Some('=') && self.peek_at(1) != Some('=') {
            self.position += 1;
            return Some(atom);
        }
        self.position = start;
        None
    }

    fn parse_value_item(&mut self) -> ParseResult<Item> {
        let item = self.parse_item(true)?;
        self.require_boundary()?;
        Ok(item)
    }

    // An unquoted path: the atom's exact source text, whatever it looks like.
    fn parse_path_item(&mut self) -> ParseResult<Item> {
        let column = self.column();
        let atom = self.read_atom();
        if atom.is_empty() {
            return Err(self.unexpected());
        }
        if atom.starts_with('~') {
            return Err(fail(
                column,
                format!(
                    "\"{atom}\" is not expanded to your home folder; use a relative or full path"
                ),
            ));
        }
        // The atom stops at characters such as `!`, `<`, `=`, and `,`; inside a path the only
        // fix is quotes, whatever the character means elsewhere.
        if let Some(character) = self.peek().filter(|character| !character.is_whitespace()) {
            return Err(fail(
                self.column(),
                format!("put a path that contains \"{character}\" in quotes"),
            ));
        }
        Ok(Item {
            column,
            value: ItemValue::Text(atom),
        })
    }

    fn parse_item(&mut self, allow_call: bool) -> ParseResult<Item> {
        let column = self.column();
        let value = match self.peek() {
            Some('"') => ItemValue::Text(self.parse_quoted()?),
            Some('[') => ItemValue::List(self.parse_list()?),
            Some('{') => ItemValue::Object(self.parse_object()?),
            _ => self.parse_atom_item(allow_call)?,
        };
        Ok(Item { column, value })
    }

    fn parse_atom_item(&mut self, allow_call: bool) -> ParseResult<ItemValue> {
        let column = self.column();
        let atom = self.read_atom();
        if atom.is_empty() {
            return Err(self.unexpected());
        }
        match atom.as_str() {
            "true" => return Ok(ItemValue::Boolean(true)),
            "false" => return Ok(ItemValue::Boolean(false)),
            "null" => return Ok(ItemValue::Null),
            _ => {}
        }
        if starts_like_number(&atom) {
            return classify_number(column, &atom);
        }
        if !is_bare_word(&atom) {
            return Err(fail(
                column,
                format!("\"{atom}\" is not a bare word or a number; put text in quotes"),
            ));
        }
        if self.peek() == Some('(') {
            if !allow_call {
                return Err(fail(
                    column,
                    "a call cannot be nested inside a list or another call; write a raw JSON \
                     object instead",
                ));
            }
            return self.parse_call(atom);
        }
        Ok(ItemValue::Word(atom))
    }

    fn parse_quoted(&mut self) -> ParseResult<String> {
        let start = self.position;
        let mut index = start + 1;
        let mut end = None;
        while index < self.characters.len() {
            match self.characters[index] {
                '\\' => index += 2,
                '"' => {
                    end = Some(index);
                    break;
                }
                _ => index += 1,
            }
        }
        let Some(end) = end else {
            return Err(fail(
                start + 1,
                "unterminated string, a quote opened here has no closing quote on this line",
            ));
        };
        let raw = self.slice(start, end + 1);
        self.position = end + 1;
        serde_json::from_str::<String>(&raw)
            .map_err(|_| fail(self.invalid_string_column(start, end), INVALID_STRING))
    }

    // Column of the first bad escape or raw control character in the string at start..=end.
    fn invalid_string_column(&self, start: usize, end: usize) -> usize {
        let mut index = start + 1;
        while index < end {
            let character = self.characters[index];
            if character == '\\' {
                let valid = match self.peek_from(index + 1) {
                    Some('"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't') => true,
                    Some('u') => (index + 2..index + 6)
                        .all(|digit| self.peek_from(digit).is_some_and(|c| c.is_ascii_hexdigit())),
                    _ => false,
                };
                if !valid {
                    return index + 1;
                }
                index += 2;
            } else if character.is_control() {
                return index + 1;
            } else {
                index += 1;
            }
        }
        start + 1
    }

    fn peek_from(&self, index: usize) -> Option<char> {
        self.characters.get(index).copied()
    }

    // The bare word just before a run of spaces ending at the cursor, if there is one.
    fn word_before_blanks(&self) -> Option<String> {
        let mut end = self.position;
        while end > 0 && self.characters[end - 1].is_whitespace() {
            end -= 1;
        }
        if end == self.position {
            return None;
        }
        let mut start = end;
        while start > 0 && is_atom_character(self.characters[start - 1]) {
            start -= 1;
        }
        let word = self.slice(start, end);
        is_bare_word(&word).then_some(word)
    }

    fn parse_object(&mut self) -> ParseResult<Value> {
        let start = self.position;
        let mut depth = 0_usize;
        let mut in_string = false;
        let mut escaped = false;
        let mut end = None;
        for (index, character) in self.characters.iter().enumerate().skip(start) {
            if in_string {
                if escaped {
                    escaped = false;
                } else if *character == '\\' {
                    escaped = true;
                } else if *character == '"' {
                    in_string = false;
                }
                continue;
            }
            match *character {
                '"' => in_string = true,
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(index);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(end) = end else {
            return Err(fail(
                start + 1,
                "unterminated object, a { opened here has no closing } on this line",
            ));
        };
        let raw = self.slice(start, end + 1);
        self.position = end + 1;
        serde_json::from_str::<Value>(&raw)
            .map_err(|problem| fail(start + 1, format!("invalid JSON object: {problem}")))
    }

    fn parse_list(&mut self) -> ParseResult<Vec<Item>> {
        let opened = self.column();
        self.position += 1;
        let mut items = Vec::new();
        loop {
            self.skip_blanks();
            match self.peek() {
                None => {
                    return Err(fail(
                        opened,
                        "unterminated list, a [ opened here has no closing ] on this line",
                    ));
                }
                Some(']') => {
                    self.position += 1;
                    return Ok(items);
                }
                Some(_) => {}
            }
            items.push(self.parse_item(false)?);
            self.skip_blanks();
            match self.peek() {
                Some(',') => self.position += 1,
                Some(']') | None => {}
                Some(other) => {
                    return Err(fail(
                        self.column(),
                        format!("expected \",\" or \"]\" in a list, found \"{other}\""),
                    ));
                }
            }
        }
    }

    fn parse_call(&mut self, name: String) -> ParseResult<ItemValue> {
        let opened = self.column();
        self.position += 1;
        let mut arguments = Vec::new();
        loop {
            self.skip_blanks();
            let column = self.column();
            match self.peek() {
                None => {
                    return Err(fail(
                        opened,
                        format!(
                            "unterminated call, the ( after \"{name}\" has no closing ) on this line"
                        ),
                    ));
                }
                Some(')') => {
                    self.position += 1;
                    return Ok(ItemValue::Call { name, arguments });
                }
                Some(_) => {}
            }
            let found = self.found_here();
            let key = self.read_atom();
            if !is_bare_word(&key) {
                return Err(fail(
                    column,
                    format!("expected an argument name such as column=3, found \"{found}\""),
                ));
            }
            if self.peek() != Some('=') {
                return Err(fail(
                    self.column(),
                    format!("expected \"=\" after the argument name \"{key}\""),
                ));
            }
            self.position += 1;
            let value = self.parse_item(false)?;
            arguments.push(Argument {
                column,
                name: key,
                value,
            });
            self.skip_blanks();
            match self.peek() {
                Some(',') => self.position += 1,
                Some(')') | None => {}
                Some(other) => {
                    return Err(fail(
                        self.column(),
                        format!("expected \",\" or \")\" in a call, found \"{other}\""),
                    ));
                }
            }
        }
    }
}

fn edit_distance(left: &str, right: &str) -> usize {
    let right_characters: Vec<char> = right.chars().collect();
    let mut previous: Vec<usize> = (0..=right_characters.len()).collect();
    for (row, left_character) in left.chars().enumerate() {
        let mut current = Vec::with_capacity(previous.len());
        current.push(row + 1);
        for (column, right_character) in right_characters.iter().enumerate() {
            let substitution = previous[column] + usize::from(left_character != *right_character);
            let insertion = current[column] + 1;
            let deletion = previous[column + 1] + 1;
            current.push(substitution.min(insertion).min(deletion));
        }
        previous = current;
    }
    previous[right_characters.len()]
}

// The candidate closest to `name`, when it is close enough to be a likely typo.
pub(crate) fn closest<'candidate>(
    name: &str,
    candidates: impl Iterator<Item = &'candidate str>,
) -> Option<&'candidate str> {
    let limit = 2.max(name.chars().count() / 3);
    candidates
        .map(|candidate| (edit_distance(name, candidate), candidate))
        .filter(|(distance, candidate)| *distance <= limit && *distance < candidate.chars().count())
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, candidate)| candidate)
}

pub(crate) fn did_you_mean(suggestion: Option<&str>) -> String {
    suggestion.map_or_else(String::new, |close| format!("; did you mean \"{close}\"?"))
}

// Builds one command's JSON object from the rest of the line.
struct LineParser {
    cursor: Cursor,
    spec: &'static CommandSpec,
    object: Map<String, Value>,
    filled: Vec<bool>,
}

impl LineParser {
    fn new(cursor: Cursor, spec: &'static CommandSpec) -> Self {
        let mut object = Map::new();
        object.insert("command".to_owned(), Value::String(spec.name.to_owned()));
        Self {
            cursor,
            spec,
            object,
            filled: vec![false; spec.fields.len()],
        }
    }

    fn unknown_field(&self, name: &str, column: usize) -> TextParseError {
        let command = self.spec.name;
        if self.spec.fields.is_empty() {
            return fail(
                column,
                format!(
                    "unknown field \"{name}\" for {command}; {command} takes no name=value fields"
                ),
            );
        }
        let names: Vec<&str> = self.spec.fields.iter().map(|field| field.name).collect();
        fail(
            column,
            format!(
                "unknown field \"{name}\" for {command}; fields are {}{}",
                names.join(", "),
                did_you_mean(closest(name, names.iter().copied()))
            ),
        )
    }

    fn assign_field(&mut self, index: usize, column: usize, item: &Item) -> ParseResult<()> {
        let field = &self.spec.fields[index];
        if self.filled[index] {
            return Err(fail(
                column,
                format!("field \"{}\" is given twice", field.name),
            ));
        }
        self.filled[index] = true;
        match &item.value {
            ItemValue::List(items) if field.name == POSITION_FIELD => {
                let [x_value, y_value] = pixel_pair(items, item.column, field.name)?;
                self.object.insert("x".to_owned(), x_value);
                self.object.insert("y".to_owned(), y_value);
            }
            _ => {
                let value = convert_value(item, field.kind, field.name)?;
                // Checked here so the error points at the value, not at the command.
                let name_problem = NameKind::for_field(self.spec.name, field.name)
                    .zip(value.as_str())
                    .and_then(|(kind, text)| unknown_name_message(kind, text));
                if let Some(message) = name_problem {
                    return Err(fail(item.column, message));
                }
                self.object.insert(field.name.to_owned(), value);
            }
        }
        Ok(())
    }

    fn assign_named(&mut self, name: &str, column: usize) -> ParseResult<()> {
        let index = self
            .spec
            .field_index(name)
            .ok_or_else(|| self.unknown_field(name, column))?;
        let item = self.parse_field_item(index)?;
        self.assign_field(index, column, &item)
    }

    // A path field takes any unquoted atom as text; every other field uses the normal rules.
    fn parse_field_item(&mut self, index: usize) -> ParseResult<Item> {
        let is_path = self.spec.fields[index].kind == Kind::Path;
        if is_path && !matches!(self.cursor.peek(), Some('"' | '[' | '{')) {
            return self.cursor.parse_path_item();
        }
        self.cursor.parse_value_item()
    }

    fn extra_value_error(&self) -> TextParseError {
        let command = self.spec.name;
        let atom = self.cursor.peek_atom();
        let column = self.cursor.column();
        if self.cursor.peek() == Some('(') && self.cursor.word_before_blanks().is_some() {
            return self.cursor.unexpected();
        }
        if COMMANDS.iter().any(|other| other.name == atom) {
            return fail(
                self.cursor.command_column,
                format!(
                    ".drive files hold one command per line; found text after the command at \
                     column {column}"
                ),
            );
        }
        let allowed = if self.spec.positional == 0 && self.spec.fields.is_empty() {
            format!("{command} takes no values")
        } else if self.spec.positional == 0 {
            format!("{command} takes no positional values; write each field as name=value")
        } else {
            let plural = if self.spec.positional == 1 { "" } else { "s" };
            format!(
                "{command} takes at most {} positional value{plural}; write the others as \
                 name=value",
                self.spec.positional
            )
        };
        fail(column, format!("{allowed}; found another value"))
    }

    fn parse_plain_fields(&mut self) -> ParseResult<()> {
        loop {
            self.cursor.skip_blanks();
            if self.cursor.peek().is_none() {
                return Ok(());
            }
            let column = self.cursor.column();
            if let Some(name) = self.cursor.take_field_name() {
                self.assign_named(&name, column)?;
                continue;
            }
            let Some(index) = self
                .filled
                .iter()
                .take(self.spec.positional)
                .position(|done| !*done)
            else {
                return Err(self.extra_value_error());
            };
            let item = self.parse_field_item(index)?;
            self.assign_field(index, column, &item)?;
        }
    }

    fn missing_check(&self) -> TextParseError {
        fail(
            self.cursor.end_column(),
            format!(
                "{} needs a check name such as player_hp after the command",
                self.spec.name
            ),
        )
    }

    // `expect CHECK [COMPARISON]` and `wait_until CHECK [COMPARISON] [timeout_seconds=...]`.
    fn parse_check_line(&mut self) -> ParseResult<()> {
        self.cursor.skip_blanks();
        if self.cursor.peek().is_none() {
            return Err(self.missing_check());
        }
        let check = self.cursor.parse_value_item()?;
        match check.value {
            ItemValue::Word(name) => {
                self.object.insert("check".to_owned(), Value::String(name));
            }
            ItemValue::Call { name, arguments } => {
                self.object.insert("check".to_owned(), Value::String(name));
                if !arguments.is_empty() {
                    self.object.insert(
                        "arguments".to_owned(),
                        Value::Object(call_arguments(&arguments)?),
                    );
                }
            }
            _ => {
                return Err(fail(
                    check.column,
                    format!(
                        "expected a check name such as player_hp after {}, found {}",
                        self.spec.name,
                        describe(&check)
                    ),
                ));
            }
        }
        let mut comparison_seen = false;
        loop {
            self.cursor.skip_blanks();
            let Some(first) = self.cursor.peek() else {
                return Ok(());
            };
            let column = self.cursor.column();
            if self.spec.name == READ_COMMAND {
                let found = self.cursor.found_here();
                return Err(fail(
                    column,
                    format!(
                        "read takes only a check name and no comparison; found \"{found}\" \
                         (use expect to compare a value)"
                    ),
                ));
            }
            let is_operator = COMPARISON_CHARACTERS.contains(first);
            let word = self.cursor.peek_atom();
            if is_operator || word == WITHIN_WORD || word == CONTAINS_WORD {
                let token = if is_operator {
                    self.cursor.read_operator()
                } else {
                    self.cursor.read_atom()
                };
                if comparison_seen {
                    return Err(fail(
                        column,
                        format!(
                            "{} takes one comparison; found a second one \"{token}\" here",
                            self.spec.name
                        ),
                    ));
                }
                comparison_seen = true;
                self.parse_comparison(&token, column)?;
            } else if let Some(name) = self.cursor.take_field_name() {
                self.assign_named(&name, column)?;
            } else {
                if first == '(' {
                    return Err(self.cursor.unexpected());
                }
                let found = self.cursor.found_here();
                return Err(fail(
                    column,
                    format!(
                        "expected a comparison (==, !=, <, <=, >, >=, contains VALUE, \
                         or within N of VALUE) after the check, found \"{found}\""
                    ),
                ));
            }
        }
    }

    fn require_value_after(&mut self, token: &str) -> ParseResult<()> {
        if self.cursor.peek().is_some_and(|next| !next.is_whitespace()) {
            return Err(fail(
                self.cursor.column(),
                format!("\"{token}\" needs a space after it"),
            ));
        }
        self.cursor.skip_blanks();
        if self.cursor.peek().is_none() {
            return Err(fail(
                self.cursor.end_column(),
                format!("expected a value after \"{token}\""),
            ));
        }
        Ok(())
    }

    fn number_after(&mut self, token: &str) -> ParseResult<Value> {
        self.require_value_after(token)?;
        let item = self.cursor.parse_value_item()?;
        match &item.value {
            ItemValue::Number { number, .. } => Ok(Value::Number(number.clone())),
            _ => Err(fail(
                item.column,
                format!(
                    "expected a number after \"{token}\", found {}",
                    describe(&item)
                ),
            )),
        }
    }

    fn parse_comparison(&mut self, token: &str, column: usize) -> ParseResult<()> {
        let key = match token {
            "==" => "equals",
            "!=" => "not_equals",
            "<" => "less_than",
            "<=" => "at_most",
            ">" => "greater_than",
            ">=" => "at_least",
            WITHIN_WORD => return self.parse_within(),
            CONTAINS_WORD => "contains",
            _ => {
                return Err(fail(
                    column,
                    format!(
                        "unknown comparison \"{token}\"; use ==, !=, <, <=, >, >=, contains, or within"
                    ),
                ));
            }
        };
        let value = if matches!(token, "==" | "!=" | CONTAINS_WORD) {
            self.require_value_after(token)?;
            let item = self.cursor.parse_value_item()?;
            convert_value(&item, Kind::Any, key)?
        } else {
            self.number_after(token)?
        };
        self.object.insert(key.to_owned(), value);
        Ok(())
    }

    // `within N of VALUE` means `equals=VALUE, within=N`.
    fn parse_within(&mut self) -> ParseResult<()> {
        let distance = self.number_after(WITHIN_WORD)?;
        self.cursor.skip_blanks();
        let of_column = self.cursor.column();
        let found = self.cursor.found_here();
        if self.cursor.read_atom() != OF_WORD {
            return Err(fail(
                of_column,
                format!("expected \"{OF_WORD}\" after the distance in within, found \"{found}\""),
            ));
        }
        self.require_value_after(OF_WORD)?;
        let item = self.cursor.parse_value_item()?;
        let target = convert_value(&item, Kind::Any, "equals")?;
        self.object.insert("equals".to_owned(), target);
        self.object.insert(WITHIN_WORD.to_owned(), distance);
        Ok(())
    }

    fn require_fields(&self) -> ParseResult<()> {
        for (field, done) in self.spec.fields.iter().zip(&self.filled) {
            if field.required && !done {
                let needs = if field.hint.is_empty() {
                    format!("\"{}\"", field.name)
                } else {
                    field.hint.to_owned()
                };
                return Err(fail(
                    self.cursor.end_column(),
                    format!("{} needs {needs} after the command", self.spec.name),
                ));
            }
        }
        Ok(())
    }
}

fn read_command_spec(cursor: &mut Cursor) -> ParseResult<&'static CommandSpec> {
    let column = cursor.column();
    let found = cursor.found_here();
    let word = cursor.read_atom();
    if !is_bare_word(&word) {
        let hint = if found.starts_with('{') {
            "; JSON command lines belong in .jsonl files"
        } else {
            ""
        };
        return Err(fail(
            column,
            format!("expected a command name such as key_tap, found \"{found}\"{hint}"),
        ));
    }
    // A group holds a list of commands, which a one-line text command has no way to write.
    if word == SAME_FRAME_COMMAND {
        return Err(fail(
            column,
            "same_frame is not available in .drive text scripts; use a .jsonl script or drive/send",
        ));
    }
    COMMANDS
        .iter()
        .find(|spec| spec.name == word)
        .ok_or_else(|| {
            fail(
                column,
                format!(
                    "unknown command \"{word}\"{}",
                    did_you_mean(closest(&word, COMMANDS.iter().map(|spec| spec.name)))
                ),
            )
        })
}

/// One script command as `drive/list` shows it.
pub(crate) struct CommandListing {
    pub(crate) name: &'static str,
    pub(crate) example: &'static str,
    /// Field name and whether it is required, in table order.
    pub(crate) fields: Vec<(&'static str, bool)>,
    /// How many leading fields may be written without their name.
    pub(crate) positional: usize,
}

/// Every script command in table order, for `drive/list`.
pub(crate) fn command_listings() -> Vec<CommandListing> {
    COMMANDS
        .iter()
        .map(|spec| CommandListing {
            name: spec.name,
            example: spec.example,
            fields: spec
                .fields
                .iter()
                .map(|field| (field.name, field.required))
                .collect(),
            positional: spec.positional,
        })
        .collect()
}

/// Cuts a trailing `#` comment off a line. A `#` inside a quoted string does not start one.
#[must_use]
pub fn strip_text_comment(line: &str) -> &str {
    let mut in_string = false;
    let mut escaped = false;
    for (index, character) in line.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
        } else if character == '"' {
            in_string = true;
        } else if character == COMMENT_START {
            return &line[..index];
        }
    }
    line
}

/// Parses one `.drive` text line into a command. Returns `None` for a blank line or a line that
/// holds only a comment.
///
/// The line goes through the same validation as a JSON command, so defaults and value messages
/// match. A leading `always` word is refused, because a bare command has nowhere to keep it:
/// only a script file or `drive/send` keeps it.
///
/// # Errors
///
/// Returns [`TextParseError`] with the one-based column of the problem for a syntax error, an
/// unknown command or field, a wrong value type, or a value the JSON rules reject, and for a
/// line marked `always`.
pub fn parse_text_line(line: &str) -> Result<Option<DriverCommand>, TextParseError> {
    match parse_marked_text_line(line)? {
        Some(ParsedCommand { always: true, .. }) => Err(TextParseError {
            column: None,
            message: "`always` is only kept in a script file or drive/send, not by this parser"
                .to_owned(),
        }),
        parsed => Ok(parsed.map(|marked| marked.command)),
    }
}

/// Parses one `.drive` text line like [`parse_text_line`], and also reads the `always` word that
/// may come before the command name, as in `always screenshot out/after.png`.
///
/// # Errors
///
/// Returns [`TextParseError`] under the same conditions as [`parse_text_line`], and for `always`
/// with no command after it or followed by a second `always`.
pub(crate) fn parse_marked_text_line(line: &str) -> Result<Option<ParsedCommand>, TextParseError> {
    if line.contains(['\n', '\r']) {
        return Err(TextParseError {
            column: None,
            message: "a text command is one line; found a line break".to_owned(),
        });
    }
    let content = strip_text_comment(line).trim_end();
    if content.trim_start().is_empty() {
        return Ok(None);
    }
    let mut cursor = Cursor::new(content);
    cursor.skip_blanks();
    let always = cursor.peek_atom() == ALWAYS_WORD;
    if always {
        cursor.read_atom();
        cursor.skip_blanks();
        if cursor.peek().is_none() {
            return Err(fail(
                cursor.end_column(),
                "always needs a command after it, such as always screenshot out/after.png",
            ));
        }
        if cursor.peek_atom() == ALWAYS_WORD {
            return Err(fail(
                cursor.column(),
                "always takes one command; found a second \"always\" here",
            ));
        }
    }
    cursor.command_column = cursor.column();
    let command_column = cursor.command_column;
    let spec = read_command_spec(&mut cursor)?;
    let mut parser = LineParser::new(cursor, spec);
    if spec.takes_check_line() {
        parser.parse_check_line()?;
    } else {
        parser.parse_plain_fields()?;
    }
    parser.require_fields()?;
    parse_command_value(Value::Object(parser.object))
        .map(|command| Some(ParsedCommand { command, always }))
        .map_err(|problem| fail(command_column, problem.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{parse_command_text, parse_marked_command_text};

    const EXAMPLES: &str = include_str!("../tests/data/script_format_examples.tsv");

    fn parse(line: &str) -> DriverCommand {
        parse_text_line(line)
            .expect("line should parse")
            .expect("line should hold a command")
    }

    fn parse_error(line: &str) -> TextParseError {
        parse_text_line(line).expect_err("line should fail")
    }

    #[test]
    fn time_speed_and_fixed_step_are_capped_in_text() {
        assert!(parse_text_line("time_speed 1000").is_ok());
        let error = parse_error("time_speed 1001");
        assert!(error.message.contains("at most 1000"), "{}", error.message);
        assert!(parse_text_line("time_fixed_step 10000").is_ok());
        assert!(parse_text_line("time_fixed_step 10s").is_ok());
        let error = parse_error("time_fixed_step 10001");
        assert!(error.message.contains("at most 10000"), "{}", error.message);
    }

    #[test]
    fn wait_seconds_is_capped_at_3600_in_text() {
        assert!(parse_text_line("wait_seconds 3600").is_ok());
        let error = parse_error("wait_seconds 3601");
        assert!(
            error.message.contains("from 0 to 3600"),
            "{}",
            error.message
        );
    }

    #[test]
    fn wait_seconds_is_capped_at_3600_in_json() {
        assert!(parse_command_text(r#"{"command":"wait_seconds","seconds":3600}"#).is_ok());
        let error = parse_command_text(r#"{"command":"wait_seconds","seconds":3601}"#)
            .expect_err("3601 should fail");
        assert!(error.to_string().contains("from 0 to 3600"), "{error}");
    }

    #[test]
    fn too_large_number_is_not_called_a_syntax_error() {
        let error = parse_error("wait_seconds 1e400");
        assert_eq!(error.message, "\"1e400\" is too large for a number");
    }

    #[test]
    fn invisible_characters_are_shown_escaped() {
        let error = parse_error("\u{200b}quit");
        assert!(error.message.contains("\\u{200b}quit"), "{}", error.message);
        assert!(
            error.message.contains("(contains an invisible character)"),
            "{}",
            error.message
        );
    }

    fn assert_error(line: &str, column: Option<usize>, message: &str) {
        let error = parse_error(line);
        assert_eq!(error.message, message, "{line}");
        assert_eq!(error.column, column, "{line}");
    }

    #[test]
    fn every_documented_example_equals_its_json() {
        let mut count = 0;
        for row in EXAMPLES.lines().filter(|row| !row.trim().is_empty()) {
            let (text, json) = row.split_once('\t').expect("row should hold a tab");
            let from_json = parse_marked_command_text(json).expect("example JSON should parse");
            let from_text = parse_marked_text_line(text)
                .expect("example line should parse")
                .expect("example line should hold a command");
            assert_eq!(from_text, from_json, "{text}");
            count += 1;
        }
        assert!(count >= 50, "only {count} examples");
    }

    #[test]
    fn every_command_example_parses_into_its_own_command() {
        // `every_documented_example_equals_its_json` checks that each row's text and JSON parse
        // to the same command, so the JSON's `command` names the command the example parses to.
        for spec in COMMANDS {
            parse(spec.example);
            let json = EXAMPLES
                .lines()
                .find_map(|row| {
                    row.split_once('\t')
                        .filter(|(text, _)| *text == spec.example)
                        .map(|(_, json)| json)
                })
                .unwrap_or_else(|| panic!("no tsv row for {}", spec.example));
            let json: serde_json::Value =
                serde_json::from_str(json).expect("tsv JSON should parse");
            assert_eq!(json["command"], spec.name, "{}", spec.example);
        }
    }

    #[test]
    fn every_command_example_is_a_documented_example() {
        let documented: Vec<&str> = EXAMPLES
            .lines()
            .filter_map(|row| row.split_once('\t').map(|(text, _)| text))
            .collect();
        for spec in COMMANDS {
            assert!(
                documented.contains(&spec.example),
                "the example for {} is not a row in script_format_examples.tsv: {}",
                spec.name,
                spec.example
            );
        }
    }

    #[test]
    fn same_frame_is_refused_in_text_scripts_with_a_pointer_to_jsonl() {
        let error = parse_error("same_frame mouse_up");
        assert_eq!(error.column, Some(1));
        assert!(error.message.contains(".jsonl"), "{error}");
    }

    #[test]
    fn every_command_name_is_unique() {
        for (index, spec) in COMMANDS.iter().enumerate() {
            assert!(
                COMMANDS[index + 1..]
                    .iter()
                    .all(|other| other.name != spec.name),
                "{}",
                spec.name
            );
        }
    }

    #[test]
    fn the_always_word_marks_a_command_and_is_not_a_command() {
        let marked = parse_marked_text_line("always screenshot out/after.png")
            .expect("line should parse")
            .expect("line should hold a command");
        assert!(marked.always);
        assert_eq!(
            marked.command,
            parse("screenshot out/after.png"),
            "the marker does not change the command"
        );
        let plain = parse_marked_text_line("quit")
            .expect("line should parse")
            .expect("line should hold a command");
        assert!(!plain.always);
        assert!(parse_error("always quit").message.contains("`always`"));
        assert!(COMMANDS.iter().all(|spec| spec.name != ALWAYS_WORD));
    }

    #[test]
    fn always_alone_and_always_always_are_refused_with_columns() {
        assert_eq!(
            parse_marked_text_line("always").expect_err("always alone"),
            TextParseError {
                column: Some(7),
                message: "always needs a command after it, such as always screenshot out/after.png"
                    .to_owned()
            }
        );
        assert_eq!(
            parse_marked_text_line("always always quit").expect_err("always twice"),
            TextParseError {
                column: Some(8),
                message: "always takes one command; found a second \"always\" here".to_owned()
            }
        );
    }

    #[test]
    fn errors_after_always_point_at_the_command_columns() {
        let error = parse_marked_text_line("always key_tapp Space").expect_err("typo");
        assert_eq!(error.column, Some(8));
        assert!(error.message.contains("unknown command"), "{error}");
    }

    #[test]
    fn on_failure_takes_stop_or_continue() {
        assert_eq!(
            parse("on_failure continue"),
            parse_command_text(r#"{"command":"on_failure","action":"continue"}"#)
                .expect("JSON should parse")
        );
        assert_eq!(
            parse("on_failure continue_expects"),
            parse_command_text(r#"{"command":"on_failure","action":"continue_expects"}"#)
                .expect("JSON should parse")
        );
        assert!(parse_text_line("on_failure").is_err());
        assert!(parse_text_line("on_failure sometimes").is_err());
    }

    #[test]
    fn blank_and_comment_lines_hold_no_command() {
        for line in ["", "   ", "\t", "# note", "   # note", "#"] {
            assert_eq!(parse_text_line(line), Ok(None), "{line:?}");
        }
    }

    #[test]
    fn a_trailing_comment_is_ignored() {
        assert_eq!(parse("quit # done"), DriverCommand::Quit {});
        assert_eq!(parse("quit#done"), DriverCommand::Quit {});
    }

    #[test]
    fn a_hash_inside_quotes_is_text() {
        assert_eq!(
            parse("type_text \"a # b\" # trailing"),
            DriverCommand::TypeText {
                text: "a # b".to_owned()
            }
        );
        assert_eq!(
            parse(r#"type_text "say \"hi\" #1""#),
            DriverCommand::TypeText {
                text: "say \"hi\" #1".to_owned()
            }
        );
    }

    #[test]
    fn slash_slash_is_not_a_comment_in_text_files() {
        assert!(
            parse_error("// note")
                .message
                .contains("expected a command name")
        );
    }

    #[test]
    fn quoted_strings_use_the_json_escapes() {
        assert_eq!(
            parse(r#"type_text "tab\thereé\n""#),
            DriverCommand::TypeText {
                text: "tab\there\u{e9}\n".to_owned()
            }
        );
        assert_eq!(
            parse("type_text \"\""),
            DriverCommand::TypeText {
                text: String::new()
            }
        );
        let error = parse_error(r#"type_text "a\qb""#);
        assert_eq!(error.column, Some(13));
        assert!(
            error.message.starts_with("invalid quoted string"),
            "{error}"
        );
    }

    #[test]
    fn screenshot_regions_match_their_json() {
        assert_eq!(
            parse("screenshot shots/top.png region=[0, 0, 320, 120]"),
            parse_command_text(
                r#"{"command":"screenshot","path":"shots/top.png","region":[0,0,320,120]}"#
            )
            .expect("json")
        );
        assert_eq!(
            parse(r#"screenshot shots/inv.png region="Inventory Panel" padding=8"#),
            parse_command_text(
                r#"{"command":"screenshot","path":"shots/inv.png","region":"Inventory Panel","padding":8}"#
            )
            .expect("json")
        );
        assert_eq!(
            parse("screenshot shots/top.png region=Panel"),
            parse_command_text(
                r#"{"command":"screenshot","path":"shots/top.png","region":"Panel"}"#
            )
            .expect("json")
        );
    }

    #[test]
    fn screenshot_regions_accept_the_call_form() {
        assert_eq!(
            parse(r#"screenshot shots/opt.png region=ui_text(text="Options")"#),
            parse_command_text(
                r#"{"command":"screenshot","path":"shots/opt.png","region":{"target":"ui_text","text":"Options"}}"#
            )
            .expect("json")
        );
        assert_eq!(
            parse(r#"screenshot shots/inv.png region=name(name="Inventory Panel") padding=8"#),
            parse_command_text(
                r#"{"command":"screenshot","path":"shots/inv.png","region":{"target":"name","name":"Inventory Panel"},"padding":8}"#
            )
            .expect("json")
        );
        let message = parse_error(r#"screenshot shots/opt.png region=ui_text(target="x")"#).message;
        assert!(
            message.contains("is reserved for the target's own name"),
            "{message}"
        );
        let message = parse_error(r#"screenshot shots/opt.png region=[ui_text(text="A")]"#).message;
        assert!(
            message.contains("a call cannot be nested inside a list"),
            "{message}"
        );
    }

    #[test]
    fn a_digit_led_bare_value_suggests_quotes() {
        for line in ["log 01_menu.png", "key_down 1.bin"] {
            let message = parse_error(line).message;
            assert!(
                message.ends_with("; if this is text, put it in quotes"),
                "{message}"
            );
        }
        assert_eq!(
            parse("screenshot \"01_menu.png\""),
            parse_command_text(r#"{"command":"screenshot","path":"01_menu.png"}"#).expect("json")
        );
    }

    #[test]
    fn path_fields_take_unquoted_paths_as_exact_text() {
        for path in [
            "./menu.png",
            "../out/menu.png",
            "2024/shot.png",
            ".hidden/x.png",
            "01_menu.png",
            "2024",
            "5s",
        ] {
            for command in ["screenshot", "save_state", "load_state"] {
                let json = format!(r#"{{"command":"{command}","path":"{path}"}}"#);
                let expected = parse_command_text(&json).expect("json");
                assert_eq!(parse(&format!("{command} {path}")), expected, "{path}");
                assert_eq!(parse(&format!("{command} path={path}")), expected, "{path}");
            }
        }
    }

    #[test]
    fn quoted_paths_are_unchanged() {
        assert_eq!(
            parse(r#"screenshot "./my shots/menu.png""#),
            parse_command_text(r#"{"command":"screenshot","path":"./my shots/menu.png"}"#)
                .expect("json")
        );
        assert_eq!(
            parse(r#"load_state "~/a.ron""#),
            parse_command_text(r#"{"command":"load_state","path":"~/a.ron"}"#).expect("json")
        );
    }

    #[test]
    fn an_unquoted_tilde_path_explains_that_it_is_not_expanded() {
        for line in ["screenshot ~/menu.png", "save_state path=~/a.ron"] {
            let message = parse_error(line).message;
            assert!(
                message
                    .contains("is not expanded to your home folder; use a relative or full path"),
                "{message}"
            );
            assert!(message.contains('~'), "{message}");
        }
    }

    #[test]
    fn an_unquoted_path_with_a_stop_character_asks_for_quotes() {
        for (line, character) in [
            ("screenshot ./a!.png", '!'),
            ("screenshot ./a<b.png", '<'),
            ("screenshot ./a=b.png", '='),
            ("screenshot ./a,b.png", ','),
            ("save_state path=2024/a(1).ron", '('),
        ] {
            let message = parse_error(line).message;
            assert_eq!(
                message,
                format!("put a path that contains \"{character}\" in quotes"),
                "{line}"
            );
        }
        assert_eq!(
            parse(r#"screenshot "./a=b.png""#),
            serde_json::from_str::<DriverCommand>(r#"{"command":"screenshot","path":"./a=b.png"}"#)
                .expect("json")
        );
    }

    #[test]
    fn non_path_fields_still_reject_unquoted_dotted_values() {
        let message = parse_error("log ./x").message;
        assert!(
            message.contains("is not a bare word or a number; put text in quotes"),
            "{message}"
        );
    }

    #[test]
    fn duration_conversion_has_no_float_noise() {
        assert_eq!(
            parse("time_fixed_step 0.07s"),
            DriverCommand::TimeFixedStep { milliseconds: 70.0 }
        );
        assert_eq!(
            parse("wait_seconds 70ms"),
            DriverCommand::WaitSeconds { seconds: 0.07 }
        );
    }

    #[test]
    fn integer_fields_take_whole_numbers_only() {
        assert_eq!(
            parse("wait_frames 1e3"),
            DriverCommand::WaitFrames { frames: 1000 }
        );
        assert_eq!(
            parse("wait_frames 5.0"),
            DriverCommand::WaitFrames { frames: 5 }
        );
        let error = parse_error("wait_frames 2.5");
        assert_eq!(error.column, Some(13));
        assert_eq!(
            error.message,
            "\"frames\" must be a whole number, found 2.5"
        );
        assert!(
            parse_error("key_tap Space hold_frames=1.5")
                .message
                .contains("\"hold_frames\" must be a whole number")
        );
        assert!(
            parse_error("set_seed 1e400")
                .message
                .contains("is too large for a number")
        );
    }

    #[test]
    fn a_duration_in_a_text_field_suggests_quotes() {
        assert!(
            parse_error("type_text 5s")
                .message
                .ends_with("; put text in quotes")
        );
        assert!(
            parse_error("click 5s")
                .message
                .ends_with("; put text in quotes")
        );
        assert!(
            !parse_error("wait_frames 5s")
                .message
                .contains("put text in quotes")
        );
    }

    #[test]
    fn a_space_before_a_call_paren_is_explained() {
        let error = parse_error("click cell (column=3)");
        assert_eq!(error.column, Some(12));
        assert_eq!(
            error.message,
            "write the call as cell(...) with no space before \"(\""
        );
        assert!(
            parse_error("expect check (a=1) == 1")
                .message
                .contains("write the call as check(...)")
        );
    }

    #[test]
    fn spaces_and_tabs_separate_tokens() {
        assert_eq!(
            parse("  key_tap \t Space   hold_frames=2  "),
            parse("key_tap Space hold_frames=2")
        );
        assert_eq!(parse("drag [1,2] [3,4]"), parse("drag [ 1 , 2 ] [ 3 , 4 ]"));
        assert!(
            parse_error("drag [1,2][3,4]")
                .message
                .contains("expected a space")
        );
    }

    #[test]
    fn drag_by_reads_a_named_offset_pair() {
        assert_eq!(
            parse(r#"drag "Volume Handle" by=[100, 0]"#),
            parse_command_text(r#"{"command":"drag","from":"Volume Handle","by":[100,0]}"#)
                .expect("json")
        );
        assert_eq!(
            parse("touch_drag [1, 2] by=[-3, 4] id=2"),
            parse_command_text(r#"{"command":"touch_drag","from":[1,2],"by":[-3,4],"id":2}"#)
                .expect("json")
        );
        for (line, expected) in [
            ("drag [1, 2]", "drag needs a \"to\""),
            (
                "drag [1, 2] [3, 4] by=[1, 1]",
                "drag has both \"to\" and \"by\"",
            ),
        ] {
            assert!(parse_error(line).message.contains(expected), "{line}");
        }
        assert!(
            parse_error("drag [1, 2] by=Handle")
                .message
                .contains("an offset")
        );
    }

    #[test]
    fn a_line_break_inside_a_text_command_is_refused() {
        assert_eq!(parse_error("quit\nquit").column, None);
    }

    #[test]
    fn numbers_become_text_in_text_fields() {
        assert_eq!(
            parse("type_text 42"),
            DriverCommand::TypeText {
                text: "42".to_owned()
            }
        );
        assert_eq!(
            parse("type_text 1e3"),
            DriverCommand::TypeText {
                text: "1e3".to_owned()
            }
        );
    }

    #[test]
    fn named_fields_can_skip_a_middle_field_and_come_first() {
        assert_eq!(parse("scroll y=-3"), parse("scroll 0 -3"));
        assert_eq!(
            parse("key_tap hold_frames=3 Space"),
            parse("key_tap Space hold_frames=3")
        );
        assert_eq!(parse("drag to=[5, 6] [1, 2]"), parse("drag [1, 2] [5, 6]"));
        assert_eq!(parse("click at=[1, 2]"), parse("click [1, 2]"));
    }

    #[test]
    fn positions_take_pixels_names_and_targets() {
        assert_eq!(
            parse("click \"New Game\""),
            parse_command_text(r#"{"command":"click","at":"New Game"}"#).expect("json")
        );
        assert_eq!(
            parse("click cell"),
            parse_command_text(r#"{"command":"click","at":{"target":"cell"}}"#).expect("json")
        );
        assert_eq!(parse("click cell()"), parse("click cell"));
        assert_eq!(
            parse("drag \"A\" cell(column=1, row=2) frames=4"),
            parse_command_text(
                r#"{"command":"drag","from":"A","to":{"target":"cell","column":1,"row":2},"frames":4}"#
            )
            .expect("json")
        );
        assert_eq!(
            parse("touch moved \"Start\" id=2"),
            parse_command_text(r#"{"command":"touch","phase":"moved","at":"Start","id":2}"#)
                .expect("json")
        );
        assert_eq!(
            parse("click"),
            parse_command_text(r#"{"command":"click"}"#).expect("json")
        );
        assert_eq!(
            parse("click button=Right"),
            parse_command_text(r#"{"command":"click","button":"Right"}"#).expect("json")
        );
    }

    #[test]
    fn raw_json_objects_work_in_position_slots() {
        let start = r#"{"target":"name","name":"Volume Slider","fraction":[0.5,0.5]}"#;
        let end = r#"{"target":"name","name":"Volume Slider","fraction":[0.0,0.5]}"#;
        assert_eq!(
            parse(&format!("click {start}")),
            parse_command_text(&format!(r#"{{"command":"click","at":{start}}}"#)).expect("json")
        );
        assert_eq!(
            parse(&format!("drag {start} {end}")),
            parse_command_text(&format!(
                r#"{{"command":"drag","from":{start},"to":{end}}}"#
            ))
            .expect("json")
        );
        assert_eq!(
            parse(&format!("touch started {start} id=1")),
            parse_command_text(&format!(
                r#"{{"command":"touch","phase":"started","at":{start},"id":1}}"#
            ))
            .expect("json")
        );
    }

    #[test]
    fn name_call_with_fraction_works_in_position_slots() {
        assert_eq!(
            parse(
                r#"drag name(name="Volume Slider", fraction=[0.5, 0.5]) name(name="Volume Slider", fraction=[0.0, 0.5])"#
            ),
            parse_command_text(
                r#"{"command":"drag","from":{"target":"name","name":"Volume Slider","fraction":[0.5,0.5]},"to":{"target":"name","name":"Volume Slider","fraction":[0.0,0.5]}}"#
            )
            .expect("json")
        );
        assert_eq!(
            parse(r#"click name(name="Start", fraction=[0.9, 0.5])"#),
            parse_command_text(
                r#"{"command":"click","at":{"target":"name","name":"Start","fraction":[0.9,0.5]}}"#
            )
            .expect("json")
        );
    }

    #[test]
    fn target_arguments_take_every_value_kind() {
        assert_eq!(
            parse(r#"click spot(a=1, b=two, c="three four", d=true, e=null, f=[1, "x"], g={"k": 1})"#),
            parse_command_text(
                r#"{"command":"click","at":{"target":"spot","a":1,"b":"two","c":"three four","d":true,"e":null,"f":[1,"x"],"g":{"k":1}}}"#
            )
            .expect("json")
        );
    }

    #[test]
    fn expect_maps_each_comparison_to_its_json_key() {
        for (text, json) in [
            (
                "expect player_hp",
                r#"{"command":"expect","check":"player_hp"}"#,
            ),
            (
                "expect player_hp >= 3",
                r#"{"command":"expect","check":"player_hp","at_least":3}"#,
            ),
            (
                "expect player_hp > 3",
                r#"{"command":"expect","check":"player_hp","greater_than":3}"#,
            ),
            (
                "expect player_hp <= 3",
                r#"{"command":"expect","check":"player_hp","at_most":3}"#,
            ),
            (
                "expect player_hp < 3.5",
                r#"{"command":"expect","check":"player_hp","less_than":3.5}"#,
            ),
            (
                "expect state != Menu",
                r#"{"command":"expect","check":"state","not_equals":"Menu"}"#,
            ),
            (
                "expect player_pos within 0.5 of [14, 3.25]",
                r#"{"command":"expect","check":"player_pos","equals":[14,3.25],"within":0.5}"#,
            ),
            (
                "expect last_message contains \"Bought\"",
                r#"{"command":"expect","check":"last_message","contains":"Bought"}"#,
            ),
            (
                "expect items contains 3",
                r#"{"command":"expect","check":"items","contains":3}"#,
            ),
            (
                "expect cursor == null",
                r#"{"command":"expect","check":"cursor","equals":null}"#,
            ),
            (
                "expect name == \"007\"",
                r#"{"command":"expect","check":"name","equals":"007"}"#,
            ),
            (
                "expect flag == true",
                r#"{"command":"expect","check":"flag","equals":true}"#,
            ),
            (
                "expect check_with(a=1,) == 2",
                r#"{"command":"expect","check":"check_with","arguments":{"a":1},"equals":2}"#,
            ),
            (
                r#"expect entity_name(entity={"entity_named": "square"}) == "square""#,
                r#"{"command":"expect","check":"entity_name","arguments":{"entity":{"entity_named":"square"}},"equals":"square"}"#,
            ),
        ] {
            assert_eq!(
                parse(text),
                parse_command_text(json).expect("json should parse"),
                "{text}"
            );
        }
    }

    #[test]
    fn wait_until_takes_the_same_comparisons_and_a_duration_limit() {
        assert_eq!(
            parse("wait_until ready"),
            parse_command_text(r#"{"command":"wait_until","check":"ready"}"#).expect("json")
        );
        assert_eq!(
            parse("wait_until hp >= 3 timeout_seconds=500ms"),
            parse_command_text(
                r#"{"command":"wait_until","check":"hp","at_least":3,"timeout_seconds":0.5}"#
            )
            .expect("json")
        );
    }

    #[test]
    fn wait_until_takes_contains() {
        assert_eq!(
            parse("wait_until last_message contains \"Bought\" timeout_seconds=2"),
            parse_command_text(
                r#"{"command":"wait_until","check":"last_message","contains":"Bought","timeout_seconds":2}"#
            )
            .expect("json")
        );
    }

    #[test]
    fn contains_cannot_combine_with_another_comparison() {
        assert!(
            parse_error("expect hp contains 1 == 3")
                .message
                .contains("second one")
        );
        assert!(
            parse_error("expect hp == 3 contains 1")
                .message
                .contains("second one")
        );
        assert!(
            parse_error("expect hp contains")
                .message
                .contains("expected a value after \"contains\"")
        );
    }

    #[test]
    fn durations_convert_to_each_fields_unit() {
        assert_eq!(
            parse("wait_seconds 250ms"),
            DriverCommand::WaitSeconds { seconds: 0.25 }
        );
        assert_eq!(parse("wait_seconds 5s"), parse("wait_seconds 5"));
        assert_eq!(
            parse("wait_seconds 1.5s"),
            DriverCommand::WaitSeconds { seconds: 1.5 }
        );
        assert_eq!(
            parse("wait_until_drawn timeout_seconds=500ms settle_frames=1"),
            DriverCommand::WaitUntilDrawn {
                timeout_seconds: 0.5,
                settle_frames: 1
            }
        );
        assert_eq!(
            parse("time_fixed_step 16"),
            DriverCommand::TimeFixedStep { milliseconds: 16.0 }
        );
        let DriverCommand::TimeFixedStep { milliseconds } = parse("time_fixed_step 0.016s") else {
            panic!("expected time_fixed_step");
        };
        assert!((milliseconds - 16.0).abs() < 1e-9, "{milliseconds}");
    }

    #[test]
    fn durations_are_refused_where_the_field_is_not_a_time() {
        assert_error(
            "wait_frames 5s",
            Some(13),
            "a duration like 5s is not accepted for \"frames\"",
        );
        assert_error(
            "type_text 5s",
            Some(11),
            "a duration like 5s is not accepted for \"text\"; put text in quotes",
        );
        assert!(
            parse_error("expect hp == 5s")
                .message
                .contains("not accepted")
        );
        assert!(
            parse_error("expect hp >= 5s")
                .message
                .contains("expected a number")
        );
    }

    #[test]
    fn a_duration_outside_the_json_rules_is_rejected_by_the_json_check() {
        let error = parse_error("wait_until_drawn timeout_seconds=0s");
        assert!(error.message.contains("above 0"), "{error}");
        assert_eq!(error.column, Some(1));
    }

    #[test]
    fn json_value_errors_follow_the_line_and_column() {
        let error = parse_error("step_frames 0 # x");
        assert_eq!(error.column, Some(1));
        let error = parse_error("key_tap Spacebar");
        assert!(error.message.contains("Spacebar"), "{error}");
        let error = parse_error("key_tap Space hold_frames=0");
        assert!(
            error.message.contains("hold_frames must be at least 1"),
            "{error}"
        );
    }

    #[test]
    fn an_unknown_enum_name_points_at_its_value_and_suggests_one() {
        assert_error(
            "key_tap I",
            Some(9),
            "unknown key \"I\"; did you mean \"KeyI\"?",
        );
        assert_error(
            "key_tap key=space",
            Some(13),
            "unknown key \"space\"; did you mean \"Space\"?",
        );
        assert_error(
            "key_down Zzzzzz",
            Some(10),
            "unknown key \"Zzzzzz\"; see KeyCode in the Bevy docs for the names",
        );
        assert_error(
            "click button=Lft",
            Some(14),
            "unknown mouse button \"Lft\"; did you mean \"Left\"?",
        );
        assert_error(
            "gamepad_button 0 DPadUp 1",
            Some(18),
            "unknown gamepad button \"DPadUp\"; did you mean \"d_pad_up\"?",
        );
        assert_error(
            "gamepad_axis 0 tilt 1",
            Some(16),
            "unknown gamepad axis \"tilt\"; the gamepad axes are left_stick_x, left_stick_y, \
             left_z, right_stick_x, right_stick_y, right_z",
        );
        assert_error(
            "touch Started [1, 2]",
            Some(7),
            "unknown touch phase \"Started\"; did you mean \"started\"?",
        );
        assert_error(
            "scroll 0 1 unit=pixels",
            Some(17),
            "unknown scroll unit \"pixels\"; did you mean \"pixel\"?",
        );
    }

    #[test]
    fn an_unknown_enum_name_after_always_still_points_at_its_value() {
        assert_error(
            "always key_tap 1",
            Some(16),
            "unknown key \"1\"; did you mean \"Digit1\"?",
        );
    }

    #[test]
    fn syntax_errors_name_the_column() {
        assert_error(
            "key_tapp Space",
            Some(1),
            "unknown command \"key_tapp\"; did you mean \"key_tap\"?",
        );
        assert_error(
            "key_tap",
            Some(8),
            "key_tap needs a key such as KeyA or Space after the command",
        );
        assert_error(
            "key_tap Space hold_frame=3",
            Some(15),
            "unknown field \"hold_frame\" for key_tap; fields are key, text, hold_frames; \
             did you mean \"hold_frames\"?",
        );
        assert_error(
            "wait_frames ten",
            Some(13),
            "expected a number for \"frames\", found bare word \"ten\"",
        );
        assert_error(
            "type_text \"abc",
            Some(11),
            "unterminated string, a quote opened here has no closing quote on this line",
        );
        assert_error(
            "expect hp >= 3 <= 9",
            Some(16),
            "expect takes one comparison; found a second one \"<=\" here",
        );
        assert_error(
            "quit key_tap",
            Some(1),
            ".drive files hold one command per line; found text after the command at column 6",
        );
    }

    #[test]
    fn columns_count_characters_not_bytes() {
        assert_error(
            "type_text \"\u{4f60}\" bogus=1",
            Some(15),
            "unknown field \"bogus\" for type_text; fields are text",
        );
    }

    #[test]
    fn comparison_operators_need_spaces() {
        assert!(
            parse_error("expect hp>=3")
                .message
                .contains("needs a space")
        );
        assert!(
            parse_error("expect hp >=3")
                .message
                .contains("needs a space")
        );
        assert!(
            parse_error("expect hp == ")
                .message
                .contains("expected a value")
        );
    }

    #[test]
    fn ordering_comparisons_need_a_number() {
        let error = parse_error("expect hp >= high");
        assert_eq!(error.column, Some(14));
        assert!(
            error.message.contains("expected a number after \">=\""),
            "{error}"
        );
        assert!(
            parse_error("expect hp within x of 3")
                .message
                .contains("expected a number")
        );
        assert!(
            parse_error("expect hp within 1 3")
                .message
                .contains("\"of\"")
        );
    }

    #[test]
    fn within_cannot_combine_with_another_comparison() {
        assert!(
            parse_error("expect hp == 3 within 1 of 3")
                .message
                .contains("second one")
        );
        assert!(
            parse_error("expect hp within 1 of 3 == 3")
                .message
                .contains("second one")
        );
    }

    #[test]
    fn calls_cannot_nest() {
        assert!(
            parse_error("click cell(inner=other(a=1))")
                .message
                .contains("nested")
        );
        assert!(
            parse_error("expect check([cell(a=1)]) == 1")
                .message
                .contains("expected an argument name")
        );
        assert!(
            parse_error("click cell(target=1)")
                .message
                .contains("reserved")
        );
        assert!(
            parse_error("click cell(a=1, a=2)")
                .message
                .contains("given twice")
        );
    }

    #[test]
    fn a_json_line_gets_a_pointer_to_jsonl() {
        let error = parse_error(r#"{"command":"quit"}"#);
        assert_eq!(error.column, Some(1));
        assert!(error.message.contains(".jsonl"), "{error}");
    }

    #[test]
    fn extra_and_repeated_values_are_errors() {
        assert!(
            parse_error("key_tap Space Enter")
                .message
                .contains("at most 1 positional value")
        );
        assert!(parse_error("quit now").message.contains("takes no values"));
        assert!(
            parse_error("key_tap Space key=Enter")
                .message
                .contains("given twice")
        );
        assert!(
            parse_error("expect hp foo=1")
                .message
                .contains("takes no name=value fields")
        );
        assert!(
            parse_error("quit x=1")
                .message
                .contains("takes no name=value fields")
        );
    }

    #[test]
    fn booleans_and_null_are_never_text() {
        assert!(
            parse_error("type_text true")
                .message
                .contains("expected text")
        );
        assert_eq!(
            parse("type_text \"true\""),
            DriverCommand::TypeText {
                text: "true".to_owned()
            }
        );
        assert!(parse_error("focus yes").message.contains("true or false"));
    }

    #[test]
    fn numbers_follow_the_json_grammar() {
        for line in [
            "pinch .5",
            "pinch 5.",
            "pinch +5",
            "pinch 007",
            "expect build == 007",
        ] {
            assert!(
                parse_error(line).message.contains("not a valid number"),
                "{line}"
            );
        }
        assert_eq!(parse("pinch 1e3"), DriverCommand::Pinch { delta: 1000.0 });
        assert_eq!(parse("pinch -0.5"), DriverCommand::Pinch { delta: -0.5 });
    }

    #[test]
    fn a_missing_required_field_names_the_hint() {
        assert!(parse_error("drag").message.contains("a position such as"));
        assert!(parse_error("expect").message.contains("needs a check name"));
        assert!(parse_error("remote").message.contains("a method name"));
    }

    #[test]
    fn read_takes_a_bare_word_or_a_call_and_no_comparison() {
        assert_eq!(
            parse("read GameState"),
            DriverCommand::Read {
                check: "GameState".to_owned(),
                arguments: None
            }
        );
        assert_eq!(
            parse(r#"read resource(type=Score, path=".points")"#),
            parse_command_text(
                r#"{"command":"read","check":"resource","arguments":{"type":"Score","path":".points"}}"#
            )
            .expect("JSON should parse")
        );
        for line in [
            "read hp >= 3",
            "read hp == 3",
            "read hp contains 3",
            "read hp within 1 of 3",
            "read hp extra",
        ] {
            let message = parse_error(line).message;
            assert!(
                message.starts_with("read takes only a check name"),
                "{message}"
            );
        }
        assert!(parse_error("read").message.contains("needs a check name"));
    }

    #[test]
    fn remote_keeps_its_json_rules() {
        assert!(
            parse_error("remote drive/clear")
                .message
                .contains("reserved")
        );
    }

    #[test]
    fn edit_distance_counts_single_character_changes() {
        assert_eq!(edit_distance("kitten", "sitting"), 3);
        assert_eq!(edit_distance("", "abc"), 3);
        assert_eq!(edit_distance("same", "same"), 0);
    }
}
