//! The optional `suite.toml` in the scripts folder, and the stable seed for scripts without one.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use serde::Deserialize;

use crate::error::SuiteError;
use crate::paths;
use crate::suggest::close_names;

/// The name of the settings file inside the scripts folder.
pub const CONFIG_FILE_NAME: &str = "suite.toml";

/// How long a script may run when nothing else says.
pub const DEFAULT_TIMEOUT_SECONDS: u64 = 60;
/// The fraction of pixels that may differ when nothing else says.
pub const DEFAULT_SCREENSHOT_TOLERANCE: f64 = 0.002;
/// How far a color channel may differ and still count as equal, when nothing else says.
pub const DEFAULT_PIXEL_THRESHOLD: u8 = 2;

/// Whether the game window is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Window {
    /// The window is not shown (`--drive-off-screen`).
    Offscreen,
    /// The window is shown (`--drive-on-screen`).
    Onscreen,
}

impl Window {
    /// The word used in `suite.toml` and in the console header.
    pub fn word(self) -> &'static str {
        match self {
            Self::Offscreen => "offscreen",
            Self::Onscreen => "onscreen",
        }
    }
}

/// The settings after reading `suite.toml`, with the defaults filled in.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// Whether the game window is shown.
    pub window: Window,
    /// How many seconds a script may run before the game is killed.
    pub timeout_seconds: u64,
    /// The fraction of pixels allowed to differ, from 0 to 1.
    pub screenshot_tolerance: f64,
    /// A channel that differs by at most this much (0 to 255) counts as equal.
    pub pixel_threshold: u8,
    /// The game window's logical width and height, when `size` is set. The game then runs at
    /// scale factor 1, so screenshots are exactly this many pixels.
    pub size: Option<(u32, u32)>,
    /// Fixed seeds by script name.
    pub seeds: BTreeMap<String, u64>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            window: Window::Offscreen,
            timeout_seconds: DEFAULT_TIMEOUT_SECONDS,
            screenshot_tolerance: DEFAULT_SCREENSHOT_TOLERANCE,
            pixel_threshold: DEFAULT_PIXEL_THRESHOLD,
            size: None,
            seeds: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    #[serde(default)]
    defaults: RawDefaults,
    #[serde(default)]
    seeds: BTreeMap<String, u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDefaults {
    window: Option<Window>,
    timeout_seconds: Option<u64>,
    screenshot_tolerance: Option<f64>,
    pixel_threshold: Option<u8>,
    size: Option<Vec<i64>>,
}

impl Config {
    /// Reads `suite.toml` from `folder`. A missing file gives the defaults.
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be read or is not valid.
    pub fn load(folder: &Path) -> Result<Self, SuiteError> {
        let path = folder.join(CONFIG_FILE_NAME);
        match fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text, &paths::show(&path)),
            Err(problem) if problem.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(problem) => Err(SuiteError::new(format!(
                "cannot read {}: {problem}. Fix the file's permissions or delete it",
                paths::show(&path)
            ))),
        }
    }

    /// Parses the text of a `suite.toml`. `file` names the file in error messages.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid TOML, a key or table that is not known, or a value out of
    /// range, including a `size` that is not two whole numbers from 1 to 8192.
    pub fn parse(text: &str, file: &str) -> Result<Self, SuiteError> {
        let table: toml::Table = toml::from_str(text)
            .map_err(|problem| SuiteError::new(format!("{file}: {problem}")))?;
        check_known_keys(&table, text, file)?;
        let raw: RawConfig = toml::from_str(text)
            .map_err(|problem| SuiteError::new(format!("{file}: {problem}")))?;
        let defaults = Self::default();
        let config = Self {
            window: raw.defaults.window.unwrap_or(defaults.window),
            timeout_seconds: raw
                .defaults
                .timeout_seconds
                .unwrap_or(defaults.timeout_seconds),
            screenshot_tolerance: raw
                .defaults
                .screenshot_tolerance
                .unwrap_or(defaults.screenshot_tolerance),
            pixel_threshold: raw
                .defaults
                .pixel_threshold
                .unwrap_or(defaults.pixel_threshold),
            size: match &raw.defaults.size {
                Some(numbers) => Some(validate_size(numbers, &format!("{file}: size"))?),
                None => None,
            },
            seeds: raw.seeds,
        };
        validate_timeout(config.timeout_seconds, &format!("{file}: timeout_seconds"))?;
        validate_tolerance(
            config.screenshot_tolerance,
            &format!("{file}: screenshot_tolerance"),
        )?;
        Ok(config)
    }

    /// The seed for a script: the one in `[seeds]`, or a stable one made from the name.
    pub fn seed_for(&self, name: &str) -> u64 {
        self.seeds
            .get(name)
            .copied()
            .unwrap_or_else(|| stable_seed(name))
    }

    /// Checks that every name in `[seeds]` is a script in the folder, because a typo would
    /// silently use the hashed seed.
    ///
    /// # Errors
    ///
    /// Returns an error naming the first seed that has no script.
    pub fn check_seed_names(&self, scripts: &[String], file: &str) -> Result<(), SuiteError> {
        for name in self.seeds.keys() {
            if scripts.iter().any(|script| script == name) {
                continue;
            }
            let close = close_names(name, scripts);
            let hint = match close.first() {
                Some(closest) => format!("did you mean \"{closest}\"?"),
                None => format!("the scripts are: {}", scripts.join(", ")),
            };
            return Err(SuiteError::new(format!(
                "{file}: [seeds] has \"{name}\", but there is no script {name}.drive in the \
                 folder; {hint} Fix the name or remove the line"
            )));
        }
        Ok(())
    }
}

/// Checks a timeout in seconds. `what` names the setting for the message.
///
/// # Errors
///
/// Returns an error for zero.
pub fn validate_timeout(seconds: u64, what: &str) -> Result<(), SuiteError> {
    if seconds == 0 {
        return Err(SuiteError::new(format!(
            "{what} is 0; use a whole number of seconds of at least 1"
        )));
    }
    Ok(())
}

/// Checks a tolerance. `what` names the setting for the message.
///
/// # Errors
///
/// Returns an error when the value is not a number from 0 to 1.
pub fn validate_tolerance(fraction: f64, what: &str) -> Result<(), SuiteError> {
    if !(0.0..=1.0).contains(&fraction) {
        return Err(SuiteError::new(format!(
            "{what} is {fraction}; use a fraction from 0 to 1, such as 0.002 for 0.2% of the pixels"
        )));
    }
    Ok(())
}

/// The largest window width or height `size` accepts, as in the game's `resize` command.
const MAXIMUM_SIZE: i64 = 8192;

/// Checks a window size given as a list. `what` names the setting for the message.
///
/// # Errors
///
/// Returns an error unless the list holds two whole numbers from 1 to 8192.
pub fn validate_size(numbers: &[i64], what: &str) -> Result<(u32, u32), SuiteError> {
    let usable = |number: i64| (1..=MAXIMUM_SIZE).contains(&number);
    match numbers {
        [width, height] if usable(*width) && usable(*height) => {
            // Both are within 1..=8192, so they fit in u32.
            Ok((*width as u32, *height as u32))
        }
        _ => Err(SuiteError::new(format!(
            "{what} is {numbers:?}; use two whole numbers from 1 to {MAXIMUM_SIZE}, such as \
             [1280, 720]"
        ))),
    }
}

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// FNV-1a, 64 bits, over the UTF-8 bytes of `name`. It is written out here because the standard
/// library's hasher may change between Rust versions, and a seed must stay the same.
fn fnv1a_64(name: &str) -> u64 {
    name.bytes().fold(FNV_OFFSET_BASIS, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(FNV_PRIME)
    })
}

/// The seed for a script without one in `suite.toml`: the 64-bit FNV-1a hash of the name, folded
/// to 32 bits (`hash ^ (hash >> 32)`, low half). A short seed is easy to read, type, and paste
/// into `[seeds]`.
pub fn stable_seed(name: &str) -> u64 {
    let hash = fnv1a_64(name);
    // Keeping only the low 32 bits is the point of the fold.
    u64::from((hash ^ (hash >> 32)) as u32)
}

/// The keys `suite.toml` allows at the top level.
const TOP_LEVEL_KEYS: [&str; 2] = ["defaults", "seeds"];
/// The keys `suite.toml` allows under `[defaults]`.
const DEFAULTS_KEYS: [&str; 5] = [
    "window",
    "timeout_seconds",
    "screenshot_tolerance",
    "pixel_threshold",
    "size",
];

/// The one-based line where `key` is written as a key or a table name, if it can be found.
fn line_of_key(text: &str, key: &str) -> Option<usize> {
    text.lines()
        .position(|line| {
            let line = line
                .trim_start()
                .trim_start_matches('[')
                .trim_start()
                .trim_start_matches(['"', '\'']);
            line.strip_prefix(key)
                .is_some_and(|rest| rest.trim_start().starts_with(['=', ']', '.', '"', '\'']))
        })
        .map(|index| index + 1)
}

/// The error for a key that `suite.toml` does not know, with the line and the closest name.
fn unknown_key_error(
    file: &str,
    text: &str,
    key: &str,
    kind: &str,
    place: &str,
    allowed: &[&str],
) -> SuiteError {
    let allowed: Vec<String> = allowed.iter().map(|name| (*name).to_owned()).collect();
    let line = line_of_key(text, key).map_or_else(String::new, |line| format!("line {line}: "));
    let hint = close_names(key, &allowed)
        .first()
        .map_or_else(String::new, |closest| {
            format!("; did you mean \"{closest}\"?")
        });
    SuiteError::new(format!(
        "{file}: {line}unknown {kind} \"{key}\" in {place}{hint}"
    ))
}

/// The error for a table that `suite.toml` does not know, written the way it looks in the file:
/// `unknown table [default]; did you mean [defaults]?`.
fn unknown_table_error(file: &str, text: &str, name: &str) -> SuiteError {
    let allowed: Vec<String> = TOP_LEVEL_KEYS
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    let line = line_of_key(text, name).map_or_else(String::new, |line| format!("line {line}: "));
    let hint = close_names(name, &allowed)
        .first()
        .map_or_else(String::new, |closest| {
            format!("; did you mean [{closest}]?")
        });
    SuiteError::new(format!("{file}: {line}unknown table [{name}]{hint}"))
}

/// Refuses any key or table that `suite.toml` does not know.
fn check_known_keys(table: &toml::Table, text: &str, file: &str) -> Result<(), SuiteError> {
    for (key, value) in table {
        if !TOP_LEVEL_KEYS.contains(&key.as_str()) {
            if value.is_table() {
                return Err(unknown_table_error(file, text, key));
            }
            return Err(unknown_key_error(
                file,
                text,
                key,
                "key",
                "the top of the file",
                &TOP_LEVEL_KEYS,
            ));
        }
    }
    if let Some(defaults) = table.get("defaults").and_then(toml::Value::as_table) {
        for key in defaults.keys() {
            if !DEFAULTS_KEYS.contains(&key.as_str()) {
                return Err(unknown_key_error(
                    file,
                    text,
                    key,
                    "key",
                    "[defaults]",
                    &DEFAULTS_KEYS,
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Config, SuiteError> {
        Config::parse(text, "suite.toml")
    }

    #[test]
    fn the_hash_matches_the_published_fnv_values() {
        assert_eq!(fnv1a_64(""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a_64("a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a_64("foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn the_seed_is_the_hash_folded_to_32_bits() {
        assert_eq!(stable_seed(""), 0x4fd0_bfc1);
        assert_eq!(stable_seed("a"), 0x2962_30c0);
        assert_eq!(stable_seed("foobar"), 0x72ad_2699);
        assert!(stable_seed("01_main_menu") <= u64::from(u32::MAX));
    }

    #[test]
    fn an_empty_file_gives_the_defaults() {
        assert_eq!(parse("").expect("empty file"), Config::default());
        let defaults = Config::default();
        assert_eq!(defaults.window, Window::Offscreen);
        assert_eq!(defaults.timeout_seconds, 60);
        assert_eq!(defaults.screenshot_tolerance, 0.002);
        assert_eq!(defaults.pixel_threshold, 2);
    }

    #[test]
    fn every_key_is_read() {
        let config = parse(
            "[defaults]\nwindow = \"onscreen\"\ntimeout_seconds = 5\n\
             screenshot_tolerance = 0.5\npixel_threshold = 9\n\n[seeds]\n\"01_a\" = 1\n",
        )
        .expect("valid file");
        assert_eq!(config.window, Window::Onscreen);
        assert_eq!(config.timeout_seconds, 5);
        assert_eq!(config.screenshot_tolerance, 0.5);
        assert_eq!(config.pixel_threshold, 9);
        assert_eq!(config.seed_for("01_a"), 1);
        assert_eq!(config.seed_for("02_b"), stable_seed("02_b"));
    }

    #[test]
    fn an_integer_tolerance_is_accepted() {
        let config = parse("[defaults]\nscreenshot_tolerance = 1\n").expect("integer one");
        assert_eq!(config.screenshot_tolerance, 1.0);
    }

    #[test]
    fn an_unknown_key_names_the_key_and_the_file() {
        let problem = parse("[defaults]\ntimeout = 5\n").expect_err("unknown key");
        let text = problem.to_string();
        assert!(text.contains("suite.toml"), "{text}");
        assert!(text.contains("timeout"), "{text}");
    }

    #[test]
    fn an_unknown_key_is_one_line_with_the_line_number_and_a_hint() {
        let problem =
            parse("[defaults]\nwindow = \"onscreen\"\ntimeout = 5\n").expect_err("unknown key");
        assert_eq!(
            problem.to_string(),
            "suite.toml: line 3: unknown key \"timeout\" in [defaults]; did you mean \
             \"timeout_seconds\"?"
        );
    }

    #[test]
    fn an_unknown_key_with_no_close_name_has_no_hint() {
        let problem = parse("[defaults]\nzzzzzzzzzzzz = 5\n").expect_err("unknown key");
        assert_eq!(
            problem.to_string(),
            "suite.toml: line 2: unknown key \"zzzzzzzzzzzz\" in [defaults]"
        );
    }

    #[test]
    fn an_unknown_table_is_refused_the_same_way() {
        let problem = parse("[default]\nx = 1\n").expect_err("unknown table");
        assert_eq!(
            problem.to_string(),
            "suite.toml: line 1: unknown table [default]; did you mean [defaults]?"
        );
    }

    #[test]
    fn a_good_size_is_read() {
        let config = parse("[defaults]\nsize = [1280, 720]\n").expect("valid size");
        assert_eq!(config.size, Some((1280, 720)));
        let edge = parse("[defaults]\nsize = [1, 8192]\n").expect("edge sizes");
        assert_eq!(edge.size, Some((1, 8192)));
        assert_eq!(parse("").expect("empty").size, None);
    }

    #[test]
    fn a_bad_size_names_the_value() {
        for text in [
            "size = [1280]",
            "size = [1, 2, 3]",
            "size = [0, 720]",
            "size = [-5, 720]",
            "size = [9000, 10]",
        ] {
            let problem = parse(&format!("[defaults]\n{text}\n")).expect_err("bad size");
            let message = problem.to_string();
            assert!(message.starts_with("suite.toml: size is ["), "{message}");
            assert!(message.contains("1 to 8192"), "{message}");
        }
        assert!(parse("[defaults]\nsize = \"1280x720\"\n").is_err());
        assert!(parse("[defaults]\nsize = [1.5, 720]\n").is_err());
    }

    #[test]
    fn values_out_of_range_are_refused() {
        assert!(parse("[defaults]\ntimeout_seconds = 0\n").is_err());
        assert!(parse("[defaults]\nscreenshot_tolerance = 1.5\n").is_err());
        assert!(parse("[defaults]\npixel_threshold = 300\n").is_err());
        assert!(parse("[defaults]\nwindow = \"sideways\"\n").is_err());
    }

    #[test]
    fn a_seed_for_a_missing_script_is_refused() {
        let config = parse("[seeds]\n\"01_main_menus\" = 1\n").expect("valid toml");
        let scripts = vec!["01_main_menu".to_owned(), "02_inventory".to_owned()];
        let problem = config
            .check_seed_names(&scripts, "suite.toml")
            .expect_err("no such script");
        let text = problem.to_string();
        assert!(text.contains("01_main_menus"), "{text}");
        assert!(text.contains("did you mean \"01_main_menu\""), "{text}");
        let fine = parse("[seeds]\n\"01_main_menu\" = 1\n").expect("valid toml");
        assert!(fine.check_seed_names(&scripts, "suite.toml").is_ok());
    }
}
