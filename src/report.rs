//! The run report file (`--drive-report`) and the screenshot folder flag
//! (`--drive-screenshot-dir`).

use std::{
    fmt, fs,
    path::{Path, PathBuf},
    time::Instant,
};

use bevy::prelude::*;
use serde_json::{Value, json};

use crate::{
    script_file::{GAME_EXITED_EARLY_EXIT_CODE, SCRIPT_NOT_RUN_EXIT_CODE},
    seed::DriverSeed,
    status::{CommandOutcome, CommandResult, DriverStatus},
    steps::CommandOrigin,
};

const REPORT_ARGUMENT: &str = "--drive-report";
const SCREENSHOT_DIRECTORY_ARGUMENT: &str = "--drive-screenshot-dir";

/// The `version` field of the report file.
const REPORT_VERSION: u64 = 1;

/// A flag that was given without a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MissingFlagValue {
    flag: &'static str,
    wanted: &'static str,
}

impl fmt::Display for MissingFlagValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} needs {} after it, as {} <value> or {}=<value>",
            self.flag, self.wanted, self.flag, self.flag
        )
    }
}

impl std::error::Error for MissingFlagValue {}

/// Finds `flag <value>` or `flag=<value>` in process arguments, like `--drive-script`. The first
/// argument is the program name and is ignored by callers. An empty value counts as missing.
fn path_after_flag(
    arguments: impl IntoIterator<Item = String>,
    flag: &'static str,
    wanted: &'static str,
) -> Result<Option<PathBuf>, MissingFlagValue> {
    let missing = MissingFlagValue { flag, wanted };
    let with_equals = format!("{flag}=");
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        let value = if argument == flag {
            // Another flag is not a value: `--drive-report --seed 42` has no report file.
            arguments.next().filter(|next| !next.starts_with("--"))
        } else if let Some(value) = argument.strip_prefix(&with_equals) {
            Some(value.to_owned())
        } else {
            continue;
        };
        return match value {
            Some(value) if !value.is_empty() => Ok(Some(PathBuf::from(value))),
            _ => Err(missing),
        };
    }
    Ok(None)
}

/// Finds the report file in process arguments, as `--drive-report <file>` or
/// `--drive-report=<file>`.
pub(crate) fn report_path_from_arguments(
    arguments: impl IntoIterator<Item = String>,
) -> Result<Option<PathBuf>, MissingFlagValue> {
    path_after_flag(arguments, REPORT_ARGUMENT, "a file path")
}

/// Finds the screenshot folder in process arguments, as `--drive-screenshot-dir <dir>` or
/// `--drive-screenshot-dir=<dir>`.
pub(crate) fn screenshot_directory_from_arguments(
    arguments: impl IntoIterator<Item = String>,
) -> Result<Option<PathBuf>, MissingFlagValue> {
    path_after_flag(arguments, SCREENSHOT_DIRECTORY_ARGUMENT, "a folder")
}

/// The message for every flag of this module that has no value, report flag first, then the
/// message for an unusable `--drive-window-size`. The startup system stops the run with these,
/// like a bad `--drive-script`.
pub(crate) fn flag_value_problems(arguments: impl IntoIterator<Item = String>) -> Vec<String> {
    let arguments: Vec<String> = arguments.into_iter().collect();
    let mut problems = Vec::new();
    if let Err(problem) = report_path_from_arguments(arguments.iter().cloned()) {
        problems.push(problem.to_string());
    }
    if let Err(problem) = screenshot_directory_from_arguments(arguments.iter().cloned()) {
        problems.push(problem.to_string());
    }
    if let Err(problem) = crate::window_control::window_size_from_arguments(arguments) {
        problems.push(problem);
    }
    problems
}

/// The written file as text for the report. On Windows the separators become `/`, so a joined
/// path such as `out\shots/a.png` reads as `out/shots/a.png` (Windows accepts both).
fn report_file_text(file: &Path) -> String {
    let text = file.to_string_lossy();
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    }
}

/// The file a screenshot is written to: `path` under `directory` when it is relative, else `path`
/// itself. A path with a root but no drive letter (`/shot.png` on Windows) counts as absolute, and
/// so does a drive-relative one (`C:shot.png`): joining it would build a nonsense path.
fn screenshot_file(path: &str, directory: Option<&Path>) -> PathBuf {
    let given = Path::new(path);
    let has_prefix = matches!(
        given.components().next(),
        Some(std::path::Component::Prefix(_))
    );
    match directory {
        Some(directory) if !given.is_absolute() && !given.has_root() && !has_prefix => {
            directory.join(given)
        }
        _ => given.to_path_buf(),
    }
}

fn screenshot_path_problem(path: &str, directory: Option<&Path>) -> Option<&'static str> {
    let given = Path::new(path);
    let joined = screenshot_file(path, directory) != given;
    (directory.is_some()
        && joined
        && given
            .components()
            .any(|component| component == std::path::Component::ParentDir))
    .then_some(
        "the path leaves the screenshot folder (--drive-screenshot-dir); remove the .. parts or \
         use an absolute path",
    )
}

/// How the run ended, with what only that path knows.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RunEnd {
    /// A `quit` ran; `passed` is false when any check, target, or screenshot failed.
    Quit { passed: bool },
    /// The launch script could not be used.
    NotRun {
        script: Option<String>,
        line: Option<usize>,
        message: String,
    },
    /// The game exited before its script reached `quit`.
    ExitedEarly {
        line: Option<usize>,
        text: Option<String>,
        message: String,
    },
}

/// What the report needs from outside the counters.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ReportContext {
    pub script: Option<String>,
    pub seed: Option<u64>,
    pub duration_seconds: f64,
    /// The first recorded error, used as the failure message when a run fails with no failed
    /// command (a screenshot that could not be written, for example).
    pub first_error: Option<String>,
    /// True when `first_error` came from a screenshot that could not be saved.
    pub first_error_is_screenshot: bool,
}

/// What `failure.kind` says in the report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailureKind {
    /// A failed `expect`.
    Check,
    /// Any other failed or skipped command.
    Command,
    /// A screenshot that could not be saved.
    Screenshot,
    /// Any other recorded driver error, or a run that failed with no detail.
    Error,
    /// The script did not run.
    Script,
    /// The game ended before the script finished.
    Exited,
}

impl FailureKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Command => "command",
            Self::Screenshot => "screenshot",
            Self::Error => "error",
            Self::Script => "script",
            Self::Exited => "exited",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct FirstProblem {
    kind: FailureKind,
    line: Option<usize>,
    text: Option<String>,
    message: String,
}

impl FirstProblem {
    fn to_json(&self) -> Value {
        json!({
            "kind": self.kind.as_str(),
            "line": self.line,
            "text": self.text,
            "message": self.message,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
struct WrittenScreenshot {
    path: String,
    file: String,
    line: Option<usize>,
}

/// Counts of every command result, kept in `DriverStatus` and updated as each result is pushed, so
/// the status dropping old results never loses one. The `quit` that ends a run has no result by
/// the time the report is written, so it is not counted.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct RunCounts {
    commands: u64,
    passed: u64,
    failed: u64,
    skipped: u64,
    checks: u64,
    first_failed: Option<FirstProblem>,
    first_skipped: Option<FirstProblem>,
}

impl RunCounts {
    /// Counts one result, so `passed` plus `failed` plus `skipped` is `commands`. The first failed
    /// result becomes the failure; the first skipped one is used only when nothing failed.
    pub(crate) fn note_result(&mut self, result: &CommandResult) {
        self.commands += 1;
        if is_expect_command(&result.text) {
            self.checks += 1;
        }
        let (count, first) = match result.outcome {
            CommandOutcome::Ok => {
                self.passed += 1;
                return;
            }
            CommandOutcome::Failed => (&mut self.failed, &mut self.first_failed),
            CommandOutcome::Skipped => (&mut self.skipped, &mut self.first_skipped),
        };
        *count += 1;
        if first.is_none() {
            let kind =
                if result.outcome == CommandOutcome::Failed && is_expect_command(&result.text) {
                    FailureKind::Check
                } else {
                    FailureKind::Command
                };
            *first = Some(FirstProblem {
                kind,
                line: result.line,
                text: Some(result.text.clone()),
                message: result.message.clone().unwrap_or_default(),
            });
        }
    }
}

/// Facts the report file is built from, besides the counts in `DriverStatus`.
#[derive(Resource, Debug)]
pub(crate) struct RunReport {
    started: Instant,
    report_path: Option<PathBuf>,
    argument_problem: Option<String>,
    screenshot_directory: Option<PathBuf>,
    screenshots: Vec<WrittenScreenshot>,
}

/// The progress file that goes with a report file: `report.json` gets `report.progress.json` in
/// the same folder, and `r` gets `r.progress.json`.
pub(crate) fn progress_path_for(report_path: &Path) -> PathBuf {
    let stem = report_path
        .file_stem()
        .map_or_else(|| "report".into(), |stem| stem.to_string_lossy());
    report_path.with_file_name(format!("{stem}.progress.json"))
}

/// The content of the progress file: the script, the line, and the command that just started.
fn progress_json(origin: &CommandOrigin, line: usize) -> Value {
    json!({
        "script": origin.source,
        "line": line,
        "command": origin.text,
    })
}

impl RunReport {
    /// Reads `--drive-report` and `--drive-screenshot-dir` from `arguments`, once. The clock for
    /// `duration_seconds` starts here.
    fn from_arguments(arguments: impl IntoIterator<Item = String>) -> Self {
        let arguments: Vec<String> = arguments.into_iter().collect();
        let (report_path, argument_problem) =
            match report_path_from_arguments(arguments.iter().cloned()) {
                Ok(path) => (path, None),
                Err(problem) => (None, Some(problem.to_string())),
            };
        Self {
            started: Instant::now(),
            report_path,
            argument_problem,
            // A flag with no value stops the run at startup, so no screenshot is taken then.
            screenshot_directory: screenshot_directory_from_arguments(arguments)
                .ok()
                .flatten(),
            screenshots: Vec::new(),
        }
    }

    /// The progress file that goes with the report file, when `--drive-report` is set.
    pub(crate) fn progress_path(&self) -> Option<PathBuf> {
        self.report_path.as_deref().map(progress_path_for)
    }

    /// Deletes the progress file once the final report is written, only when this run wrote one
    /// (`written`), so a file that was already there is left alone. A problem prints one note.
    fn remove_progress_file(&self, written: bool) {
        let Some(path) = self.progress_path().filter(|_| written) else {
            return;
        };
        if let Err(problem) = fs::remove_file(&path)
            && problem.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!(
                "drive progress file problem: cannot delete {}: {problem}",
                path.display()
            );
        }
    }

    /// The file a screenshot is written to, given the path as the command named it.
    pub(crate) fn screenshot_file(&self, path: &str) -> PathBuf {
        screenshot_file(path, self.screenshot_directory.as_deref())
    }

    /// Why a screenshot at `path` must not be written, when a screenshot folder is set and the
    /// relative path climbs out of it with `..`.
    pub(crate) fn screenshot_path_problem(&self, path: &str) -> Option<&'static str> {
        screenshot_path_problem(path, self.screenshot_directory.as_deref())
    }

    /// Remembers a screenshot file that was written, when a report will be written.
    pub(crate) fn note_screenshot_written(&mut self, path: &str, file: &Path, line: Option<usize>) {
        if self.report_path.is_some() {
            self.screenshots.push(WrittenScreenshot {
                path: path.to_owned(),
                file: report_file_text(file),
                line,
            });
        }
    }

    /// The report as JSON.
    fn to_json(&self, counts: &RunCounts, end: &RunEnd, context: &ReportContext) -> Value {
        let (verdict, exit_code, failure) = match end {
            RunEnd::Quit { passed: true } => ("pass", 0, None),
            RunEnd::Quit { passed: false } => {
                // A failed command comes first, then the run's first recorded error (a screenshot
                // that could not be saved, for example), then a skipped command.
                let error_kind = if context.first_error_is_screenshot {
                    FailureKind::Screenshot
                } else {
                    FailureKind::Error
                };
                let from_error = context.first_error.as_ref().map(|message| FirstProblem {
                    kind: error_kind,
                    line: None,
                    text: None,
                    message: message.clone(),
                });
                let failure = counts
                    .first_failed
                    .clone()
                    .or(from_error)
                    .or_else(|| counts.first_skipped.clone())
                    .unwrap_or_else(|| FirstProblem {
                        kind: FailureKind::Error,
                        line: None,
                        text: None,
                        message: "the run failed".to_owned(),
                    });
                ("fail", 1, Some(failure))
            }
            RunEnd::NotRun { line, message, .. } => (
                "not_run",
                SCRIPT_NOT_RUN_EXIT_CODE,
                Some(FirstProblem {
                    kind: FailureKind::Script,
                    line: *line,
                    text: None,
                    message: message.clone(),
                }),
            ),
            RunEnd::ExitedEarly {
                line,
                text,
                message,
            } => (
                "exited_early",
                GAME_EXITED_EARLY_EXIT_CODE,
                Some(FirstProblem {
                    kind: FailureKind::Exited,
                    line: *line,
                    text: text.clone(),
                    message: message.clone(),
                }),
            ),
        };
        let screenshots: Vec<Value> = self
            .screenshots
            .iter()
            .map(|screenshot| {
                json!({
                    "path": screenshot.path,
                    "file": screenshot.file,
                    "line": screenshot.line,
                })
            })
            .collect();
        json!({
            "version": REPORT_VERSION,
            "script": context.script,
            "verdict": verdict,
            "exit_code": exit_code,
            "seed": context.seed,
            "failure": failure.as_ref().map(FirstProblem::to_json),
            "counts": {
                "commands": counts.commands,
                "passed": counts.passed,
                "failed": counts.failed,
                "skipped": counts.skipped,
                "checks": counts.checks,
                "screenshots": self.screenshots.len(),
            },
            "screenshots": screenshots,
            "duration_seconds": context.duration_seconds,
        })
    }
}

impl Default for RunReport {
    fn default() -> Self {
        Self::from_arguments(std::env::args().skip(1))
    }
}

/// True when the command text is an `expect`: `expect ...` or `always expect ...` in the text
/// format, or a JSON object whose `command` is `expect`. `wait_until` is not counted.
fn is_expect_command(text: &str) -> bool {
    let text = text.trim();
    if text.starts_with('{') {
        return serde_json::from_str::<Value>(text)
            .is_ok_and(|command| command["command"] == "expect");
    }
    let mut words = text.split_whitespace();
    let first = words.next();
    let command = if first == Some("always") {
        words.next()
    } else {
        first
    };
    command == Some("expect")
}

/// Queues a world command that writes the report file for a run that ends as `end`.
pub(crate) fn queue_run_report(commands: &mut Commands, end: RunEnd) {
    commands.queue(move |world: &mut World| write_run_report(world, &end));
}

/// Writes the report file named by `--drive-report`, if any. A problem is printed to stderr and
/// never changes the exit code.
pub(crate) fn write_run_report(world: &mut World, end: &RunEnd) {
    world.init_resource::<RunReport>();
    world.resource_scope(|world, report: Mut<RunReport>| {
        if let Some(problem) = &report.argument_problem {
            eprintln!("drive report not written: {problem}");
            return;
        }
        let Some(path) = report.report_path.clone() else {
            return;
        };
        let status = world.get_resource::<DriverStatus>();
        let counts = match (end, status) {
            (RunEnd::NotRun { .. }, _) | (_, None) => RunCounts::default(),
            (_, Some(status)) => status.run_counts.clone(),
        };
        let script = match end {
            RunEnd::NotRun { script, .. } => script.clone(),
            _ => status.and_then(|status| status.script_loaded.clone()),
        };
        let seed = world
            .get_resource::<DriverSeed>()
            .and_then(|seed| seed.0)
            .or_else(|| status.and_then(|status| status.seed));
        let context = ReportContext {
            script,
            seed,
            duration_seconds: (report.started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0,
            first_error: status.and_then(|status| status.errors.first().cloned()),
            first_error_is_screenshot: status.is_some_and(DriverStatus::first_error_is_screenshot),
        };
        if let Err(problem) = write_report_file(&path, &report.to_json(&counts, end, &context)) {
            eprintln!("drive report not written: {problem}");
        }
        let progress_written = world
            .get_resource::<DriverStatus>()
            .is_some_and(|status| status.progress_written);
        report.remove_progress_file(progress_written);
    });
}

/// Writes the progress file for the script command `origin`, which sits at `line`.
pub(crate) fn write_progress_file(
    path: &Path,
    origin: &CommandOrigin,
    line: usize,
) -> Result<(), String> {
    fs::write(path, progress_json(origin, line).to_string())
        .map_err(|problem| format!("cannot write {}: {problem}", path.display()))
}

fn write_report_file(path: &Path, report: &Value) -> Result<(), String> {
    if let Some(folder) = path
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty())
    {
        fs::create_dir_all(folder)
            .map_err(|problem| format!("cannot create folder {}: {problem}", folder.display()))?;
    }
    let mut text = serde_json::to_string_pretty(report)
        .map_err(|problem| format!("cannot encode the report: {problem}"))?;
    text.push('\n');
    fs::write(path, text).map_err(|problem| format!("cannot write {}: {problem}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn result(id: u64, line: usize, text: &str, outcome: CommandOutcome) -> CommandResult {
        CommandResult {
            id,
            source: "t.drive".to_owned(),
            line: Some(line),
            text: text.to_owned(),
            outcome,
            message: (outcome != CommandOutcome::Ok).then(|| format!("{text} went wrong")),
            value: None,
        }
    }

    fn context(script: Option<&str>) -> ReportContext {
        ReportContext {
            script: script.map(str::to_owned),
            seed: Some(42),
            duration_seconds: 2.4,
            first_error: None,
            first_error_is_screenshot: false,
        }
    }

    #[test]
    fn the_screenshot_directory_flag_has_both_forms() {
        assert_eq!(
            screenshot_directory_from_arguments(arguments(&["--drive-screenshot-dir", "out"]))
                .expect("spaced form"),
            Some(PathBuf::from("out"))
        );
        assert_eq!(
            screenshot_directory_from_arguments(arguments(&["a", "--drive-screenshot-dir=out/b"]))
                .expect("equals form"),
            Some(PathBuf::from("out/b"))
        );
        assert_eq!(
            screenshot_directory_from_arguments(arguments(&["--other"])).expect("no flag"),
            None
        );
    }

    #[test]
    fn the_report_flag_has_both_forms() {
        assert_eq!(
            report_path_from_arguments(arguments(&["--drive-report", "r.json"]))
                .expect("spaced form"),
            Some(PathBuf::from("r.json"))
        );
        assert_eq!(
            report_path_from_arguments(arguments(&["--drive-report=out/r.json"]))
                .expect("equals form"),
            Some(PathBuf::from("out/r.json"))
        );
        assert_eq!(
            report_path_from_arguments(arguments(&["--drive-script", "a.drive"])).expect("no flag"),
            None
        );
    }

    #[test]
    fn a_flag_without_a_value_names_the_flag() {
        let problem = report_path_from_arguments(arguments(&["--drive-report"]))
            .expect_err("missing value")
            .to_string();
        assert!(
            problem.contains("--drive-report needs a file path"),
            "{problem}"
        );
        let problem = screenshot_directory_from_arguments(arguments(&["--drive-screenshot-dir="]))
            .expect_err("empty value")
            .to_string();
        assert!(
            problem.contains("--drive-screenshot-dir needs a folder after it"),
            "{problem}"
        );
    }

    #[test]
    fn a_following_flag_is_not_a_value() {
        let problems = flag_value_problems(arguments(&["--drive-report", "--seed", "42"]));
        assert_eq!(problems.len(), 1);
        assert!(problems[0].starts_with("--drive-report needs a file path after it"));
        let problems = flag_value_problems(arguments(&["--drive-screenshot-dir", "--seed=1"]));
        assert_eq!(problems.len(), 1);
        assert!(problems[0].starts_with("--drive-screenshot-dir needs a folder after it"));
        assert_eq!(
            crate::seed::seed_from_arguments(arguments(&["--drive-report", "--seed", "42"]))
                .expect("seed"),
            Some(42)
        );
    }

    #[test]
    fn a_failed_screenshot_is_named_before_a_skipped_command() {
        let report = RunReport::from_arguments(Vec::new());
        let mut counts = RunCounts::default();
        counts.note_result(&result(1, 4, "key_tap A", CommandOutcome::Skipped));
        let mut with_error = context(None);
        with_error.first_error = Some("screenshot a.png: cannot write file".to_owned());
        let json = report.to_json(&counts, &RunEnd::Quit { passed: false }, &with_error);
        assert_eq!(
            json["failure"]["message"],
            "screenshot a.png: cannot write file"
        );
        assert_eq!(json["failure"]["line"], Value::Null);
        counts.note_result(&result(2, 5, "expect hp == 1", CommandOutcome::Failed));
        let json = report.to_json(&counts, &RunEnd::Quit { passed: false }, &with_error);
        assert_eq!(json["failure"]["line"], 5);
    }

    #[test]
    fn a_missing_value_for_either_flag_is_a_startup_problem() {
        assert!(flag_value_problems(arguments(&["--drive-script", "a.drive"])).is_empty());
        assert!(
            flag_value_problems(arguments(&[
                "--drive-report",
                "r.json",
                "--drive-screenshot-dir=o"
            ]))
            .is_empty()
        );
        let problems = flag_value_problems(arguments(&["--drive-report"]));
        assert_eq!(problems.len(), 1);
        assert!(problems[0].starts_with("--drive-report needs a file path after it"));
        let problems = flag_value_problems(arguments(&["--drive-screenshot-dir"]));
        assert_eq!(problems.len(), 1);
        assert!(problems[0].starts_with("--drive-screenshot-dir needs a folder after it"));
        let problems =
            flag_value_problems(arguments(&["--drive-report=", "--drive-screenshot-dir"]));
        assert_eq!(problems.len(), 2);
    }

    #[test]
    fn a_bad_window_size_is_a_startup_problem() {
        assert!(flag_value_problems(arguments(&["--drive-window-size", "64x48"])).is_empty());
        let problems = flag_value_problems(arguments(&["--drive-window-size=9000x10"]));
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("9000x10"), "{}", problems[0]);
    }

    #[test]
    fn a_relative_screenshot_path_goes_under_the_folder() {
        let directory = Path::new("tests/out");
        assert_eq!(
            screenshot_file("open.png", Some(directory)),
            directory.join("open.png")
        );
        assert_eq!(
            screenshot_file("menu/open.png", Some(directory)),
            directory.join("menu/open.png")
        );
    }

    #[test]
    fn an_absolute_path_or_no_folder_leaves_the_path_alone() {
        let absolute = std::env::temp_dir().join("shot.png");
        let absolute_text = absolute.to_string_lossy().into_owned();
        assert_eq!(
            screenshot_file(&absolute_text, Some(Path::new("out"))),
            absolute
        );
        assert_eq!(screenshot_file("open.png", None), PathBuf::from("open.png"));
    }

    #[test]
    fn a_relative_path_with_parent_parts_is_refused_only_with_a_folder() {
        let directory = Some(Path::new("out"));
        assert!(screenshot_path_problem("../x.png", directory).is_some());
        assert!(screenshot_path_problem("a/../../x.png", directory).is_some());
        assert!(screenshot_path_problem("a/x.png", directory).is_none());
        assert!(screenshot_path_problem("../x.png", None).is_none());
        let absolute = std::env::temp_dir().join("..").join("x.png");
        assert!(screenshot_path_problem(&absolute.to_string_lossy(), directory).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn a_drive_relative_windows_path_is_not_joined() {
        assert_eq!(
            screenshot_file("C:shot.png", Some(Path::new("out"))),
            PathBuf::from("C:shot.png")
        );
    }

    #[test]
    fn the_report_resource_joins_the_screenshot_folder_it_read_once() {
        let report = RunReport::from_arguments(arguments(&["--drive-screenshot-dir=out"]));
        assert_eq!(
            report.screenshot_file("a.png"),
            Path::new("out").join("a.png")
        );
    }

    #[test]
    fn counts_keep_every_result_past_the_status_cap() {
        let mut counts = RunCounts::default();
        for id in 0..500 {
            counts.note_result(&result(id, 1, "key_tap A", CommandOutcome::Skipped));
        }
        assert_eq!(counts.commands, 500);
        assert_eq!(counts.skipped, 500);
        assert_eq!(counts.failed, 0);
        assert_eq!(
            counts.first_skipped.map(|problem| problem.line),
            Some(Some(1))
        );
    }

    #[test]
    fn expect_commands_are_found_in_both_formats() {
        assert!(is_expect_command("expect player_health == 80"));
        assert!(is_expect_command("always expect hp"));
        assert!(is_expect_command(r#"{"command":"expect","check":"hp"}"#));
        assert!(!is_expect_command("wait_until hp == 3"));
        assert!(!is_expect_command("expected_thing"));
        assert!(!is_expect_command(
            r#"{"command":"wait_until","check":"hp"}"#
        ));
    }

    #[test]
    fn a_passing_run_reports_counts_and_no_failure() {
        let mut report = RunReport::from_arguments(Vec::new());
        let mut counts = RunCounts::default();
        counts.note_result(&result(1, 2, "key_tap Space", CommandOutcome::Ok));
        counts.note_result(&result(2, 3, "expect hp == 3", CommandOutcome::Ok));
        report.screenshots.push(WrittenScreenshot {
            path: "open.png".to_owned(),
            file: "out/open.png".to_owned(),
            line: Some(7),
        });
        let json = report.to_json(
            &counts,
            &RunEnd::Quit { passed: true },
            &context(Some("tests/a.drive")),
        );
        assert_eq!(
            json,
            json!({
                "version": 1,
                "script": "tests/a.drive",
                "verdict": "pass",
                "exit_code": 0,
                "seed": 42,
                "failure": null,
                "counts": {
                    "commands": 2, "passed": 2, "failed": 0, "skipped": 0,
                    "checks": 1, "screenshots": 1
                },
                "screenshots": [{"path": "open.png", "file": "out/open.png", "line": 7}],
                "duration_seconds": 2.4,
            })
        );
    }

    #[test]
    fn a_failing_run_names_the_first_failed_or_skipped_command_once() {
        let report = RunReport::from_arguments(Vec::new());
        let mut counts = RunCounts::default();
        counts.note_result(&result(1, 2, "key_tap Space", CommandOutcome::Ok));
        counts.note_result(&result(
            2,
            5,
            "expect player_health == 80",
            CommandOutcome::Failed,
        ));
        counts.note_result(&result(3, 6, "key_tap Enter", CommandOutcome::Skipped));
        let json = report.to_json(&counts, &RunEnd::Quit { passed: false }, &context(None));
        assert_eq!(json["verdict"], "fail");
        assert_eq!(json["exit_code"], 1);
        assert_eq!(json["script"], Value::Null);
        assert_eq!(
            json["failure"],
            json!({
                "kind": "check",
                "line": 5,
                "text": "expect player_health == 80",
                "message": "expect player_health == 80 went wrong",
            })
        );
        assert_eq!(
            json["counts"],
            json!({
                "commands": 3, "passed": 1, "failed": 1, "skipped": 1,
                "checks": 1, "screenshots": 0
            })
        );
    }

    #[test]
    fn a_run_with_only_skipped_commands_names_the_first_skipped_one() {
        let report = RunReport::from_arguments(Vec::new());
        let mut counts = RunCounts::default();
        counts.note_result(&result(1, 4, "key_tap A", CommandOutcome::Skipped));
        counts.note_result(&result(2, 5, "key_tap B", CommandOutcome::Skipped));
        let json = report.to_json(&counts, &RunEnd::Quit { passed: false }, &context(None));
        assert_eq!(json["failure"]["line"], 4);
        assert_eq!(json["counts"]["skipped"], 2);
        assert_eq!(json["counts"]["failed"], 0);
    }

    #[test]
    fn a_failure_without_a_failed_command_uses_the_first_error() {
        let report = RunReport::from_arguments(Vec::new());
        let mut with_error = context(None);
        with_error.first_error = Some("screenshot a.png: cannot write file".to_owned());
        let json = report.to_json(
            &RunCounts::default(),
            &RunEnd::Quit { passed: false },
            &with_error,
        );
        assert_eq!(
            json["failure"],
            json!({
                "kind": "error",
                "line": null,
                "text": null,
                "message": "screenshot a.png: cannot write file",
            })
        );
    }

    #[test]
    fn a_script_that_did_not_run_reports_the_load_problem() {
        let report = RunReport::from_arguments(Vec::new());
        let end = RunEnd::NotRun {
            script: Some("missing.drive".to_owned()),
            line: Some(4),
            message: "script missing.drive line 4: unknown command".to_owned(),
        };
        let json = report.to_json(&RunCounts::default(), &end, &context(Some("missing.drive")));
        assert_eq!(json["verdict"], "not_run");
        assert_eq!(json["exit_code"], 2);
        assert_eq!(
            json["failure"],
            json!({
                "kind": "script",
                "line": 4,
                "text": null,
                "message": "script missing.drive line 4: unknown command",
            })
        );
        assert_eq!(json["counts"]["commands"], 0);
        assert_eq!(json["screenshots"], json!([]));
    }

    #[test]
    fn a_game_that_exited_early_reports_exit_code_three() {
        let report = RunReport::from_arguments(Vec::new());
        let end = RunEnd::ExitedEarly {
            line: Some(9),
            text: Some("wait_seconds 5".to_owned()),
            message: "the game exited before the script finished".to_owned(),
        };
        let json = report.to_json(&RunCounts::default(), &end, &context(Some("a.drive")));
        assert_eq!(json["verdict"], "exited_early");
        assert_eq!(json["exit_code"], 3);
        assert_eq!(json["failure"]["line"], 9);
        assert_eq!(json["failure"]["kind"], "exited");
    }

    fn failure_kind_of(counts: &RunCounts, with_context: &ReportContext) -> Value {
        let report = RunReport::from_arguments(Vec::new());
        let json = report.to_json(counts, &RunEnd::Quit { passed: false }, with_context);
        json["failure"]["kind"].clone()
    }

    #[test]
    fn a_failed_expect_has_the_check_kind() {
        let mut counts = RunCounts::default();
        counts.note_result(&result(1, 2, "expect hp == 1", CommandOutcome::Failed));
        assert_eq!(failure_kind_of(&counts, &context(None)), "check");
        let mut json_form = RunCounts::default();
        json_form.note_result(&result(
            1,
            2,
            r#"{"command":"expect","check":"hp"}"#,
            CommandOutcome::Failed,
        ));
        assert_eq!(failure_kind_of(&json_form, &context(None)), "check");
    }

    #[test]
    fn any_other_failed_command_has_the_command_kind() {
        let mut counts = RunCounts::default();
        counts.note_result(&result(1, 2, "wait_until hp == 3", CommandOutcome::Failed));
        assert_eq!(failure_kind_of(&counts, &context(None)), "command");
    }

    #[test]
    fn a_skipped_command_has_the_command_kind() {
        let mut counts = RunCounts::default();
        counts.note_result(&result(1, 2, "expect hp == 1", CommandOutcome::Skipped));
        assert_eq!(failure_kind_of(&counts, &context(None)), "command");
    }

    #[test]
    fn an_unsaved_screenshot_has_the_screenshot_kind() {
        let mut with_error = context(None);
        with_error.first_error = Some("screenshot a.png: cannot write file".to_owned());
        with_error.first_error_is_screenshot = true;
        assert_eq!(
            failure_kind_of(&RunCounts::default(), &with_error),
            "screenshot"
        );
    }

    #[test]
    fn any_other_recorded_error_has_the_error_kind() {
        let mut with_error = context(None);
        with_error.first_error = Some("gamepad: no such pad".to_owned());
        assert_eq!(failure_kind_of(&RunCounts::default(), &with_error), "error");
        assert_eq!(
            failure_kind_of(&RunCounts::default(), &context(None)),
            "error"
        );
    }

    #[test]
    fn a_script_that_did_not_run_has_the_script_kind() {
        let report = RunReport::from_arguments(Vec::new());
        let end = RunEnd::NotRun {
            script: None,
            line: None,
            message: "no such file".to_owned(),
        };
        let json = report.to_json(&RunCounts::default(), &end, &context(None));
        assert_eq!(json["failure"]["kind"], "script");
    }

    #[test]
    fn the_status_tells_a_screenshot_error_from_another_one() {
        let mut status = DriverStatus::default();
        status.note_screenshot_failed("a.png", "disk full");
        status.record_error("other");
        assert!(status.first_error_is_screenshot());
        let mut other_first = DriverStatus::default();
        other_first.record_error("other");
        other_first.note_screenshot_failed("a.png", "disk full");
        assert!(!other_first.first_error_is_screenshot());
    }

    #[test]
    fn errors_pushed_directly_by_a_game_never_panic_or_mislabel() {
        let mut status = DriverStatus::default();
        status
            .errors
            .extend((0..60).map(|index| format!("game error {index}")));
        status.note_screenshot_failed("a.png", "disk full");
        assert_eq!(status.errors.len(), 50);
        assert!(!status.first_error_is_screenshot());
    }

    #[test]
    fn a_game_clearing_the_errors_never_makes_its_own_error_a_screenshot() {
        let mut status = DriverStatus::default();
        status.note_screenshot_failed("a.png", "disk full");
        status.errors.clear();
        status.errors.push("game error".to_owned());
        assert!(!status.first_error_is_screenshot());
    }

    #[test]
    fn the_report_file_is_written_with_its_folders() {
        let folder =
            std::env::temp_dir().join(format!("bevy_input_driver_report_{}", std::process::id()));
        let path = folder.join("nested").join("report.json");
        write_report_file(&path, &json!({"version": 1})).expect("report should write");
        let text = fs::read_to_string(&path).expect("report should exist");
        let _ = fs::remove_dir_all(&folder);
        assert_eq!(
            serde_json::from_str::<Value>(&text).expect("valid json"),
            json!({"version": 1})
        );
    }

    #[test]
    fn the_progress_file_sits_next_to_the_report_with_its_stem() {
        assert_eq!(
            progress_path_for(Path::new("out/report.json")),
            Path::new("out/report.progress.json")
        );
        assert_eq!(
            progress_path_for(Path::new("r")),
            Path::new("r.progress.json")
        );
    }

    fn origin(line: Option<usize>) -> CommandOrigin {
        CommandOrigin {
            id: 1,
            source: "demo.drive".to_owned(),
            line,
            text: "wait_until shop_open == true".to_owned(),
            always: false,
            is_wait: true,
        }
    }

    #[test]
    fn the_progress_content_names_script_line_and_command() {
        assert_eq!(
            progress_json(&origin(Some(12)), 12),
            json!({
                "script": "demo.drive",
                "line": 12,
                "command": "wait_until shop_open == true",
            })
        );
    }

    #[test]
    fn a_written_progress_file_is_removed_by_the_report() {
        let folder =
            std::env::temp_dir().join(format!("bevy_input_driver_progress_{}", std::process::id()));
        fs::create_dir_all(&folder).expect("folder");
        let report_path = folder.join("report.json");
        let report = RunReport::from_arguments(arguments(&[
            "--drive-report",
            &report_path.to_string_lossy(),
        ]));
        let progress = report.progress_path().expect("a progress path");
        assert_eq!(progress, folder.join("report.progress.json"));
        write_progress_file(&progress, &origin(Some(12)), 12).expect("write");
        let text = fs::read_to_string(&progress).expect("progress file");
        assert_eq!(
            serde_json::from_str::<Value>(&text).expect("valid json")["line"],
            12
        );
        report.remove_progress_file(true);
        let removed = !progress.exists();
        let _ = fs::remove_dir_all(&folder);
        assert!(removed);
    }

    #[test]
    fn a_run_that_wrote_no_progress_leaves_an_existing_file_alone() {
        let folder = std::env::temp_dir().join(format!(
            "bevy_input_driver_progress_kept_{}",
            std::process::id()
        ));
        fs::create_dir_all(&folder).expect("folder");
        let report_path = folder.join("report.json");
        let report = RunReport::from_arguments(arguments(&[
            "--drive-report",
            &report_path.to_string_lossy(),
        ]));
        let progress = folder.join("report.progress.json");
        fs::write(&progress, b"mine").expect("write");
        report.remove_progress_file(false);
        let kept = progress.exists();
        let _ = fs::remove_dir_all(&folder);
        assert!(kept);
    }
}
