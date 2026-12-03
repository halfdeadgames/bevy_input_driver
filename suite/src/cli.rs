//! The command line.

use std::ffi::OsString;
use std::path::PathBuf;

use clap::Parser;

use crate::paths;

/// Runs every `.drive` script in a folder against a game, one at a time, and compares the
/// screenshots with baseline images.
///
/// Exit code 0: every script passed. 1: at least one failed. 2: the suite could not run.
#[derive(Debug, Parser)]
#[command(name = "drive-suite", version)]
pub struct Cli {
    /// The folder that holds the `.drive` scripts, and the baseline images in one folder per
    /// script.
    pub folder: PathBuf,

    /// The game's binary, built with the driver plugin.
    #[arg(long, value_name = "FILE")]
    pub game: PathBuf,

    /// Where reports, logs, screenshots, and diff images go. Default: `<folder>/out`.
    #[arg(long, value_name = "DIR")]
    pub out: Option<PathBuf>,

    /// Run only this script (its file name without `.drive`). Can be repeated.
    #[arg(long = "only", value_name = "NAME")]
    pub only: Vec<String>,

    /// Write the screenshots as the new baselines when they are missing or do not match.
    #[arg(long)]
    pub update_baselines: bool,

    /// Also write the results as a JUnit XML file.
    #[arg(long, value_name = "FILE")]
    pub junit: Option<PathBuf>,

    /// Stop after the first script that fails.
    #[arg(long)]
    pub fail_fast: bool,

    /// Seconds a script may run before the game is killed. Overrides `suite.toml`.
    #[arg(long, value_name = "SECONDS")]
    pub timeout: Option<u64>,

    /// The fraction of pixels allowed to differ, such as 0.002. Overrides `suite.toml`.
    #[arg(long, value_name = "FRACTION")]
    pub tolerance: Option<f64>,

    /// Show the game window. Overrides `window` in `suite.toml`.
    #[arg(long)]
    pub on_screen: bool,

    /// Extra arguments for every game run, after `--`.
    #[arg(last = true, value_name = "GAME_ARGUMENTS")]
    pub extra_arguments: Vec<OsString>,
}

impl Cli {
    /// The folder for reports and screenshots.
    pub fn out_folder(&self) -> PathBuf {
        self.out.clone().unwrap_or_else(|| self.folder.join("out"))
    }

    /// The command that runs only the script `name` again, built from the arguments this run
    /// was given. It leaves out `--update-baselines`, `--fail-fast`, and `--junit`, so a rerun
    /// compares and changes nothing.
    pub fn rerun_command(&self, name: &str) -> String {
        let windows = cfg!(windows);
        let mut parts = vec![
            "drive-suite".to_owned(),
            quote_argument(&paths::show(&self.folder), windows),
            "--game".to_owned(),
            quote_argument(&paths::show(&self.game), windows),
        ];
        if let Some(out) = &self.out {
            parts.push("--out".to_owned());
            parts.push(quote_argument(&paths::show(out), windows));
        }
        if let Some(timeout) = self.timeout {
            parts.push("--timeout".to_owned());
            parts.push(timeout.to_string());
        }
        if let Some(tolerance) = self.tolerance {
            parts.push("--tolerance".to_owned());
            parts.push(tolerance.to_string());
        }
        if self.on_screen {
            parts.push("--on-screen".to_owned());
        }
        parts.push("--only".to_owned());
        parts.push(quote_argument(name, windows));
        if !self.extra_arguments.is_empty() {
            parts.push("--".to_owned());
            for argument in &self.extra_arguments {
                parts.push(quote_argument(&argument.to_string_lossy(), windows));
            }
        }
        parts.join(" ")
    }
}

/// Quotes one argument for a shell when it needs it: double quotes for Windows, single quotes
/// otherwise. An argument made only of plain characters is returned as it is.
pub fn quote_argument(text: &str, windows: bool) -> String {
    let plain = !text.is_empty()
        && text.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || "-_./:@%+=,".contains(character)
                || (windows && character == '\\')
        });
    if plain {
        text.to_owned()
    } else if windows {
        format!("\"{}\"", text.replace('"', "\\\""))
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(arguments: &[&str]) -> Cli {
        let mut all = vec!["drive-suite"];
        all.extend_from_slice(arguments);
        Cli::try_parse_from(all).expect("valid arguments")
    }

    #[test]
    fn plain_arguments_are_not_quoted() {
        assert_eq!(quote_argument("tests/drive", false), "tests/drive");
        assert_eq!(quote_argument("--only", false), "--only");
        assert_eq!(quote_argument("C:\\games\\a.exe", true), "C:\\games\\a.exe");
    }

    #[test]
    fn spaces_and_quotes_are_quoted_for_the_shell() {
        assert_eq!(quote_argument("my tests", false), "'my tests'");
        assert_eq!(quote_argument("it's", false), "'it'\\''s'");
        assert_eq!(quote_argument("my tests", true), "\"my tests\"");
        assert_eq!(quote_argument("say \"hi\"", true), "\"say \\\"hi\\\"\"");
        assert_eq!(quote_argument("", false), "''");
        assert_eq!(quote_argument("a\\b", false), "'a\\b'");
    }

    #[test]
    fn the_out_folder_defaults_to_out_inside_the_folder() {
        let cli = parse(&["tests/drive", "--game", "g"]);
        assert_eq!(cli.out_folder(), PathBuf::from("tests/drive").join("out"));
        let cli = parse(&["tests/drive", "--game", "g", "--out", "elsewhere"]);
        assert_eq!(cli.out_folder(), PathBuf::from("elsewhere"));
    }

    #[test]
    fn extra_arguments_come_after_the_double_dash() {
        let cli = parse(&[
            "d", "--game", "g", "--only", "a", "--only", "b", "--", "--flag", "x",
        ]);
        assert_eq!(cli.only, ["a", "b"]);
        assert_eq!(
            cli.extra_arguments,
            [OsString::from("--flag"), OsString::from("x")]
        );
    }

    #[test]
    fn the_game_flag_is_required() {
        assert!(Cli::try_parse_from(["drive-suite", "d"]).is_err());
    }

    #[test]
    fn the_rerun_command_keeps_the_given_arguments() {
        let cli = parse(&["tests/drive", "--game", "target/release/my_game"]);
        assert_eq!(
            cli.rerun_command("02_inventory"),
            "drive-suite tests/drive --game target/release/my_game --only 02_inventory"
        );
    }

    #[test]
    fn the_rerun_command_has_options_extras_and_quotes() {
        let cli = parse(&[
            "my tests",
            "--game",
            "g",
            "--out",
            "o",
            "--timeout",
            "5",
            "--tolerance",
            "0.01",
            "--on-screen",
            "--update-baselines",
            "--fail-fast",
            "--",
            "--level",
            "a b",
        ]);
        let command = cli.rerun_command("01_x");
        let quote = |text: &str| quote_argument(text, cfg!(windows));
        assert_eq!(
            command,
            format!(
                "drive-suite {} --game g --out o --timeout 5 --tolerance 0.01 --on-screen \
                 --only 01_x -- --level {}",
                quote("my tests"),
                quote("a b")
            )
        );
    }
}
