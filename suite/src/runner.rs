//! Running one script: start the game, wait for it, read its report, compare its screenshots.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use bevy_input_driver_client::{GameExit, GameProcess, Launch};
use image::RgbaImage;
use serde::Deserialize;

use crate::compare::{Comparison, Difference, compare, diff_image};
use crate::config::Window;
use crate::error::SuiteError;
use crate::game_report::{GameReport, ReportedScreenshot, Verdict};
use crate::paths;
use crate::result::{Kind, ScriptResult};

/// The game's report inside a script's out folder.
pub const REPORT_FILE_NAME: &str = "report.json";
/// The progress file the game writes next to the report: the report's file stem plus
/// `.progress.json`. The suite always names its report `report.json`.
pub const PROGRESS_FILE_NAME: &str = "report.progress.json";
/// The game's console output inside a script's out folder.
pub const LOG_FILE_NAME: &str = "game.log";
/// The ending of a diff image's file name.
const DIFF_SUFFIX: &str = ".diff.png";
/// How much of the end of the log is searched for a panic message.
const LOG_SEARCH_BYTES: u64 = 1024 * 1024;
/// How many lines of the log a crash message shows.
const LOG_LINES_SHOWN: usize = 8;

/// What every script run shares.
#[derive(Debug)]
pub struct RunSettings<'a> {
    /// The game's binary.
    pub game: &'a Path,
    /// The folder with the scripts and the baselines.
    pub folder: &'a Path,
    /// The folder for reports, logs, screenshots, and diff images.
    pub out: &'a Path,
    /// Whether the window is shown.
    pub window: Window,
    /// Seconds a script may run.
    pub timeout_seconds: u64,
    /// The fraction of pixels allowed to differ.
    pub tolerance: f64,
    /// How far a channel may differ and still count as equal.
    pub pixel_threshold: u8,
    /// The game window's logical width and height, or `None` to keep the game's own size.
    pub window_size: Option<(u32, u32)>,
    /// Replace missing and mismatching baselines instead of failing.
    pub update_baselines: bool,
    /// Arguments for every game run.
    pub extra_arguments: &'a [OsString],
}

/// Runs the script `name` (a file `<folder>/<name>.drive`) with `seed`.
///
/// # Errors
///
/// Returns an error only when the suite itself cannot go on: the out folder cannot be written,
/// the game cannot be started, or a baseline cannot be written. A script that fails is a normal
/// `Ok` result.
pub fn run_script(
    settings: &RunSettings<'_>,
    name: &str,
    seed: u64,
) -> Result<ScriptResult, SuiteError> {
    let started = Instant::now();
    let run = Run::new(settings, name, seed);
    run.prepare_out_folder()?;
    let mut game = run.start_game()?;
    let waited = game
        .wait_timeout(Duration::from_secs(settings.timeout_seconds))
        .map_err(|problem| {
            SuiteError::new(format!("cannot watch the game for \"{name}\": {problem}"))
        })?;
    let mut result = match waited {
        Some(exit) => run.finish(&game, exit)?,
        None => {
            game.kill().map_err(|problem| {
                SuiteError::new(format!(
                    "cannot stop the game that ran too long for \"{name}\": {problem}. End the \
                     game process by hand"
                ))
            })?;
            run.timed_out()
        }
    };
    result.log = Some(run.log_path.clone());
    result.duration_seconds = started.elapsed().as_secs_f64();
    Ok(result)
}

struct Run<'a> {
    settings: &'a RunSettings<'a>,
    name: &'a str,
    seed: u64,
    script_path: PathBuf,
    baseline_folder: PathBuf,
    out_folder: PathBuf,
    report_path: PathBuf,
    progress_path: PathBuf,
    log_path: PathBuf,
}

impl<'a> Run<'a> {
    fn new(settings: &'a RunSettings<'a>, name: &'a str, seed: u64) -> Self {
        let out_folder = settings.out.join(name);
        Self {
            settings,
            name,
            seed,
            script_path: settings.folder.join(format!("{name}.drive")),
            baseline_folder: settings.folder.join(name),
            report_path: out_folder.join(REPORT_FILE_NAME),
            progress_path: out_folder.join(PROGRESS_FILE_NAME),
            log_path: out_folder.join(LOG_FILE_NAME),
            out_folder,
        }
    }

    fn prepare_out_folder(&self) -> Result<(), SuiteError> {
        fs::create_dir_all(&self.out_folder).map_err(|problem| {
            SuiteError::new(format!(
                "cannot create the folder {}: {problem}. Pick another folder with --out",
                paths::show(&self.out_folder)
            ))
        })?;
        remove_stale_files(&self.out_folder, true).map_err(|problem| {
            SuiteError::new(format!(
                "cannot clear old results in {}: {problem}. Close any program that holds the \
                 files, or delete the folder",
                paths::show(&self.out_folder)
            ))
        })
    }

    fn start_game(&self) -> Result<GameProcess, SuiteError> {
        let launch = Launch::binary(self.settings.game)
            .arg("--drive-script")
            // Forward slashes only, so the script path the game reports has no mixed slashes.
            // Windows accepts them.
            .arg(paths::show(&self.script_path))
            .seed(self.seed)
            .without_remote();
        let launch = match self.settings.window {
            Window::Offscreen => launch.offscreen(),
            Window::Onscreen => launch.onscreen(),
        };
        let launch = match self.settings.window_size {
            Some((width, height)) => launch.window_size(width, height),
            None => launch,
        };
        let launch = launch
            .arg("--drive-report")
            .arg(&self.report_path)
            .arg("--drive-screenshot-dir")
            .arg(&self.out_folder)
            .args(self.settings.extra_arguments)
            .log_file(&self.log_path);
        GameProcess::spawn(&launch).map_err(|problem| {
            SuiteError::new(format!(
                "cannot start the game for \"{}\": {problem}",
                self.name
            ))
        })
    }

    fn failed(&self, kind: Kind, reason: String, summary: String) -> ScriptResult {
        ScriptResult::failed(self.name, self.seed, kind, reason, summary)
    }

    fn timed_out(&self) -> ScriptResult {
        let mut result = self.failed(
            Kind::TimedOut,
            timed_out_reason(self.settings.timeout_seconds, self.read_progress().as_ref()),
            "timed out".to_owned(),
        );
        result.details = vec![format!("log: {}", paths::show(&self.log_path))];
        result
    }

    /// The line the game last started, when it wrote a progress file. A missing or unreadable
    /// file is normal (no script command ran, or the game was killed mid-write).
    fn read_progress(&self) -> Option<Progress> {
        fs::read_to_string(&self.progress_path)
            .ok()
            .and_then(|text| Progress::parse(&text))
    }

    /// The panic message in the last 1 MiB of the game's log. The panic may be far from the end,
    /// so the few lines of the tail are not enough, but a huge log is not read whole.
    fn read_panic_message(&self) -> Option<String> {
        let mut file = fs::File::open(&self.log_path).ok()?;
        let length = file.metadata().ok()?.len();
        file.seek(SeekFrom::Start(length.saturating_sub(LOG_SEARCH_BYTES)))
            .ok()?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).ok()?;
        panic_message(&String::from_utf8_lossy(&bytes))
    }

    fn log_details(&self, game: &GameProcess, with_tail: bool) -> Vec<String> {
        let mut details = vec![format!("log: {}", paths::show(&self.log_path))];
        if with_tail {
            let tail = game.log_tail_lines(LOG_LINES_SHOWN);
            details.extend(tail.lines().map(|line| format!("  {}", line.trim_end())));
        }
        details
    }

    fn crashed(&self, game: &GameProcess, reason: String) -> ScriptResult {
        let mut result = self.failed(Kind::Crashed, reason, "crashed".to_owned());
        result.details = self.log_details(game, true);
        result
    }

    fn finish(&self, game: &GameProcess, exit: GameExit) -> Result<ScriptResult, SuiteError> {
        let text = match fs::read_to_string(&self.report_path) {
            Ok(text) => text,
            Err(problem) if problem.kind() == io::ErrorKind::NotFound => {
                let progress = self.read_progress();
                let mut result = self.crashed(game, missing_report_reason(exit, progress.as_ref()));
                if exit.code() == Some(PANIC_EXIT_CODE)
                    && let Some(message) = self.read_panic_message()
                {
                    result.details.insert(0, format!("panic: {message}"));
                }
                return Ok(result);
            }
            Err(problem) => {
                return Ok(self.crashed(
                    game,
                    format!(
                        "cannot read the game's report {}: {problem}",
                        paths::show(&self.report_path)
                    ),
                ));
            }
        };
        let report = match GameReport::parse(&text) {
            Ok(report) => report,
            Err(problem) => return Ok(self.crashed(game, problem)),
        };
        let mut result = match report.verdict {
            Verdict::Pass => match pass_exit_reason(exit.success(), exit) {
                Some(reason) => self.crashed(game, reason),
                None => self.compare_screenshots(&report)?,
            },
            Verdict::Fail => self.game_failure(game, &report),
            Verdict::NotRun => self.script_error(game, &report),
            Verdict::ExitedEarly => self.exited_early(game, &report),
        };
        result.checks = report.counts.checks;
        result.screenshots = report.counts.screenshots;
        result.report = Some(self.report_path.clone());
        Ok(result)
    }

    fn written_files(report: &GameReport) -> Vec<String> {
        report
            .screenshots
            .iter()
            .map(|screenshot| {
                format!(
                    "screenshot written: {}",
                    paths::with_forward_slashes(&screenshot.file)
                )
            })
            .collect()
    }

    fn game_failure(&self, game: &GameProcess, report: &GameReport) -> ScriptResult {
        let failure = report.failure.as_ref();
        let message = failure
            .map(|failure| failure.message.trim())
            .filter(|message| !message.is_empty())
            .unwrap_or("the game reported a failure without a message");
        let line = failure.and_then(|failure| failure.line);
        let label = failure_label(
            failure.and_then(|failure| failure.kind.as_deref()),
            failure.and_then(|failure| failure.text.as_deref()),
        );
        let text = failure
            .and_then(|failure| failure.text.as_deref())
            .map(str::trim)
            .filter(|text| !text.is_empty());
        let (reason, summary) = match (line, text) {
            (Some(line), Some(text)) => (
                format!("line {line}: {text}: {message}"),
                format!("{label} (line {line})"),
            ),
            (Some(line), None) => (
                format!("line {line}: {message}"),
                format!("{label} (line {line})"),
            ),
            (None, _) => (message.to_owned(), label.to_owned()),
        };
        let mut result = self.failed(Kind::CheckFailed, reason, summary);
        result.details = self.log_details(game, false);
        result.details.extend(Self::written_files(report));
        result
    }

    fn script_error(&self, game: &GameProcess, report: &GameReport) -> ScriptResult {
        let failure = report.failure.as_ref();
        let message = failure
            .map(|failure| failure.message.trim())
            .filter(|message| !message.is_empty())
            .unwrap_or("the game did not say what is wrong; read the log");
        let line = failure.and_then(|failure| failure.line);
        let (reason, summary) = if let Some((line, column, rest)) = strip_script_prefix(message) {
            let place = match column {
                Some(column) => format!("line {line}, column {column}"),
                None => format!("line {line}"),
            };
            (
                format!("script error at {place}: {rest}"),
                format!("script error (line {line})"),
            )
        } else {
            match line {
                Some(line) => (
                    format!("script error at line {line}: {message}"),
                    format!("script error (line {line})"),
                ),
                None => (
                    format!("script error: {message}"),
                    "script error".to_owned(),
                ),
            }
        };
        let mut result = self.failed(Kind::ScriptError, reason, summary);
        result.details = self.log_details(game, false);
        result
    }

    fn exited_early(&self, game: &GameProcess, report: &GameReport) -> ScriptResult {
        let mut result = self.failed(
            Kind::ExitedEarly,
            "game exited before the script finished".to_owned(),
            "game exited early".to_owned(),
        );
        result.details = self.log_details(game, true);
        if let Some(failure) = &report.failure {
            let message = failure.message.trim();
            if !message.is_empty() && !message.contains("exited before the script finished") {
                result.details.push(format!("game said: {message}"));
            }
            if let (Some(line), Some(text)) = (failure.line, &failure.text) {
                result.details.push(format!("running: line {line}: {text}"));
            }
        }
        result.details.extend(Self::written_files(report));
        result
    }

    fn compare_screenshots(&self, report: &GameReport) -> Result<ScriptResult, SuiteError> {
        let mut findings = Vec::new();
        let mut updated = Vec::new();
        for screenshot in &report.screenshots {
            self.check_screenshot(screenshot, &mut findings, &mut updated)?;
        }
        let mut result = match findings.first() {
            None => ScriptResult::passed(self.name, self.seed),
            Some(first) => {
                let mut summary = first.summary.clone();
                if findings.len() > 1 {
                    summary.push_str(&format!(" and {} more", findings.len() - 1));
                }
                let mut result = self.failed(first.kind, first.reason.clone(), summary);
                if findings.len() == 1 {
                    result.details = first.paths.clone();
                } else {
                    for finding in &findings {
                        result.details.push(format!("- {}", finding.reason));
                        result
                            .details
                            .extend(finding.paths.iter().map(|path| format!("    {path}")));
                    }
                }
                result
            }
        };
        result.details.extend(updated);
        Ok(result)
    }

    fn check_screenshot(
        &self,
        screenshot: &ReportedScreenshot,
        findings: &mut Vec<Finding>,
        updated: &mut Vec<String>,
    ) -> Result<(), SuiteError> {
        let path = screenshot.path.as_str();
        if !stays_inside(Path::new(path)) {
            findings.push(Finding {
                kind: Kind::ScriptError,
                reason: format!(
                    "screenshot path \"{path}\" must be relative and stay inside its folder; the \
                     suite keeps baselines under {}",
                    paths::show(&self.baseline_folder)
                ),
                summary: format!("bad screenshot path ({path})"),
                paths: Vec::new(),
            });
            return Ok(());
        }
        let baseline_path = self.baseline_folder.join(path);
        let actual_path = PathBuf::from(&screenshot.file);
        let place = |diff: Option<&Path>| {
            let mut paths = vec![
                format!("baseline: {}", paths::show(&baseline_path)),
                format!("actual:   {}", paths::show(&actual_path)),
            ];
            if let Some(diff) = diff {
                paths.push(format!("diff:     {}", paths::show(diff)));
            }
            paths
        };
        let actual = match load_image(&actual_path) {
            Ok(image) => image,
            Err(problem) => {
                findings.push(Finding {
                    kind: Kind::ScreenshotMismatch,
                    reason: format!("screenshot \"{path}\" could not be read: {problem}"),
                    summary: format!("screenshot unreadable ({path})"),
                    paths: place(None),
                });
                return Ok(());
            }
        };
        let update = self.settings.update_baselines;
        if !baseline_path.is_file() {
            if update {
                copy_baseline(&actual_path, &baseline_path)?;
                updated.push(format!("created baseline: {}", paths::show(&baseline_path)));
            } else {
                findings.push(Finding {
                    kind: Kind::MissingBaseline,
                    reason: format!(
                        "no baseline for screenshot \"{path}\" (run with --update-baselines)"
                    ),
                    summary: format!("missing baseline ({path})"),
                    paths: place(None),
                });
            }
            return Ok(());
        }
        let baseline = match load_image(&baseline_path) {
            Ok(image) => image,
            Err(problem) => {
                if update {
                    copy_baseline(&actual_path, &baseline_path)?;
                    updated.push(format!("updated baseline: {}", paths::show(&baseline_path)));
                } else {
                    findings.push(Finding {
                        kind: Kind::ScreenshotMismatch,
                        reason: format!(
                            "baseline for screenshot \"{path}\" could not be read: {problem}"
                        ),
                        summary: format!("baseline unreadable ({path})"),
                        paths: place(None),
                    });
                }
                return Ok(());
            }
        };
        let threshold = self.settings.pixel_threshold;
        match compare(&baseline, &actual, threshold) {
            Comparison::Compared(difference) if self.within_tolerance(difference) => {}
            _ if update => {
                copy_baseline(&actual_path, &baseline_path)?;
                updated.push(format!("updated baseline: {}", paths::show(&baseline_path)));
            }
            Comparison::SizeMismatch {
                baseline: before,
                actual: after,
            } => findings.push(Finding {
                kind: Kind::ScreenshotMismatch,
                reason: format!(
                    "screenshot \"{path}\" is {}x{} but its baseline is {}x{}",
                    after.0, after.1, before.0, before.1
                ),
                summary: format!("screenshot size mismatch ({path})"),
                paths: place(None),
            }),
            Comparison::Compared(difference) => {
                let diff_path = self.diff_path(path);
                let mut paths = place(Some(diff_path.as_path()));
                if let Err(problem) = write_diff(&baseline, &actual, threshold, &diff_path) {
                    paths.push(format!("the diff image could not be written: {problem}"));
                }
                findings.push(Finding {
                    kind: Kind::ScreenshotMismatch,
                    reason: format!(
                        "screenshot \"{path}\" differs from baseline: {:.2}% of pixels (limit \
                         {:.2}%)",
                        difference.fraction() * 100.0,
                        self.settings.tolerance * 100.0
                    ),
                    summary: format!("screenshot mismatch ({path})"),
                    paths,
                });
            }
        }
        Ok(())
    }

    fn within_tolerance(&self, difference: Difference) -> bool {
        difference.fraction() <= self.settings.tolerance
    }

    fn diff_path(&self, path: &str) -> PathBuf {
        let stem = path.strip_suffix(".png").unwrap_or(path);
        self.out_folder.join(format!("{stem}{DIFF_SUFFIX}"))
    }
}

/// One screenshot problem.
struct Finding {
    kind: Kind,
    reason: String,
    summary: String,
    paths: Vec<String>,
}

/// Splits the game's script-error message `script <path> line N: <rest>` or
/// `script <path> line N column M: <rest>` into the line, the column, and the rest. Returns
/// `None` for any other message. The path may hold spaces, so every ` line ` is tried.
fn strip_script_prefix(message: &str) -> Option<(u64, Option<u64>, &str)> {
    let rest = message.strip_prefix("script ")?;
    rest.match_indices(" line ")
        .find_map(|(index, marker)| parse_position(&rest[index + marker.len()..]))
}

/// Reads `N: <rest>` or `N column M: <rest>`.
fn parse_position(text: &str) -> Option<(u64, Option<u64>, &str)> {
    let (line, after_line) = take_number(text)?;
    if let Some(rest) = after_line.strip_prefix(": ") {
        return Some((line, None, rest));
    }
    let after_word = after_line.strip_prefix(" column ")?;
    let (column, after_column) = take_number(after_word)?;
    let rest = after_column.strip_prefix(": ")?;
    Some((line, Some(column), rest))
}

/// A number at the start of `text`, and what follows it.
fn take_number(text: &str) -> Option<(u64, &str)> {
    let end = text
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(text.len());
    if end == 0 {
        return None;
    }
    Some((text[..end].parse().ok()?, &text[end..]))
}

/// True for the text of an `expect` command, with or without `always` in front.
fn is_check_text(text: &str) -> bool {
    let mut words = text.split_whitespace();
    match words.next() {
        Some("always") => words.next() == Some("expect"),
        first => first == Some("expect"),
    }
}

/// The short label for a failed run. The report's `kind` decides when the game wrote one; an
/// older report with no kind (or one this suite does not know) is judged by the command text.
fn failure_label(kind: Option<&str>, text: Option<&str>) -> &'static str {
    match kind {
        Some("check") => "check failed",
        Some("screenshot") => "screenshot not saved",
        Some("command" | "error") => "command failed",
        _ if text.is_some_and(is_check_text) => "check failed",
        _ => "command failed",
    }
}

/// The exit code Rust gives a process that ended in a panic.
const PANIC_EXIT_CODE: i32 = 101;

/// The line the game was running when it last wrote its progress file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Progress {
    line: u64,
    command: String,
}

impl Progress {
    /// Reads the progress file's text, or none when it is not the object the game writes.
    fn parse(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok()
    }

    /// The ending of a reason: " at line 12: wait_until shop_open == true".
    fn place(&self) -> String {
        format!(" at line {}: {}", self.line, self.command)
    }
}

/// The message for a game that left no report.
fn missing_report_reason(exit: GameExit, progress: Option<&Progress>) -> String {
    missing_report_reason_for(exit.code(), exit.signal(), progress)
}

/// A signal is named as a kill. On Windows a crash code is a large number, so it is shown as it
/// is. Exit code 101 is how Rust ends a panic. With a progress file the reason names the line
/// that was running, else it says the game left no report.
fn missing_report_reason_for(
    code: Option<i32>,
    signal: Option<i32>,
    progress: Option<&Progress>,
) -> String {
    let (what, cause) = match (signal, code) {
        (Some(signal), _) => (format!("game was killed by signal {signal}"), "crash?"),
        (None, Some(PANIC_EXIT_CODE)) => {
            (format!("game exited with code {PANIC_EXIT_CODE}"), "panic")
        }
        (None, Some(code)) => (format!("game exited with code {code}"), "crash?"),
        (None, None) => ("game exited without an exit code".to_owned(), "crash?"),
    };
    match (progress, cause) {
        (Some(progress), _) => format!("{what} ({cause}){}", progress.place()),
        // Only a panic names its cause up front; a crash keeps today's wording.
        (None, "panic") => format!("{what} (panic) before writing its report"),
        (None, _) => format!("{what} before writing its report ({cause})"),
    }
}

/// The reason for a game that ran past its time.
fn timed_out_reason(timeout_seconds: u64, progress: Option<&Progress>) -> String {
    let place = progress.map(Progress::place).unwrap_or_default();
    format!("timed out after {timeout_seconds}s{place}")
}

/// The message under the first Rust panic header in `log`: the first non-empty line after
/// `thread '<name>' panicked at <file>:<line>:<column>:`. Other log lines around it are ignored.
fn panic_message(log: &str) -> Option<String> {
    let mut lines = log.lines();
    // Newer Rust puts a thread id between the name and "panicked", so only the pieces are matched.
    lines.find(|line| {
        line.contains("thread '")
            && line.contains(" panicked at ")
            && line.trim_end().ends_with(':')
    })?;
    lines
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

/// True when `path` is relative and never leaves its folder.
fn stays_inside(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
}

fn load_image(path: &Path) -> Result<RgbaImage, String> {
    image::open(path)
        .map(|image| image.to_rgba8())
        .map_err(|problem| format!("{}: {problem}", paths::show(path)))
}

fn copy_baseline(actual: &Path, baseline: &Path) -> Result<(), SuiteError> {
    // Copying a file onto itself would empty it.
    if matches!(
        (fs::canonicalize(actual), fs::canonicalize(baseline)),
        (Ok(first), Ok(second)) if first == second
    ) {
        return Ok(());
    }
    if let Some(parent) = baseline.parent() {
        fs::create_dir_all(parent).map_err(|problem| {
            SuiteError::new(format!(
                "cannot create the baseline folder {}: {problem}",
                paths::show(parent)
            ))
        })?;
    }
    fs::copy(actual, baseline).map(|_| ()).map_err(|problem| {
        SuiteError::new(format!(
            "cannot write the baseline {}: {problem}. Check the folder's permissions",
            paths::show(baseline)
        ))
    })
}

fn write_diff(
    baseline: &RgbaImage,
    actual: &RgbaImage,
    threshold: u8,
    diff_path: &Path,
) -> Result<(), String> {
    if let Some(parent) = diff_path.parent() {
        fs::create_dir_all(parent).map_err(|problem| problem.to_string())?;
    }
    diff_image(baseline, actual, threshold)
        .save(diff_path)
        .map_err(|problem| problem.to_string())
}

/// Deletes what an earlier run left that a new run must not mistake for its own: the game's
/// report and log (top level only) and every diff image `X.diff.png` that sits next to its
/// screenshot `X.png`. A diff without a screenshot beside it is not the suite's and stays.
fn remove_stale_files(folder: &Path, top_level: bool) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            remove_stale_files(&path, false)?;
            continue;
        }
        let file_name = entry.file_name().to_string_lossy().into_owned();
        let own_file = top_level
            && (file_name == REPORT_FILE_NAME
                || file_name == PROGRESS_FILE_NAME
                || file_name == LOG_FILE_NAME);
        if own_file || is_diff_beside_screenshot(folder, &file_name) {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

/// True when `file_name` is `X.diff.png` and `X.png` or `X` (a screenshot saved without the
/// `.png` ending) exists in `folder`.
fn is_diff_beside_screenshot(folder: &Path, file_name: &str) -> bool {
    file_name.strip_suffix(DIFF_SUFFIX).is_some_and(|stem| {
        folder.join(format!("{stem}.png")).is_file() || folder.join(stem).is_file()
    })
}

/// Why a script whose report says pass is still a crash: the game did not exit cleanly after it.
fn pass_exit_reason(clean_exit: bool, exit: impl std::fmt::Display) -> Option<String> {
    (!clean_exit).then(|| format!("the game reported a pass but {exit}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_text_is_found_with_and_without_always() {
        assert!(is_check_text("expect hp == 3"));
        assert!(is_check_text("always expect hp"));
        assert!(!is_check_text("click Start"));
        assert!(!is_check_text("expected_thing"));
    }

    #[test]
    fn the_report_kind_decides_the_failure_label() {
        assert_eq!(
            failure_label(Some("check"), Some("click Start")),
            "check failed"
        );
        assert_eq!(
            failure_label(Some("check"), Some(r#"{"command":"expect","check":"hp"}"#)),
            "check failed"
        );
        assert_eq!(
            failure_label(Some("command"), Some("expect hp == 3")),
            "command failed"
        );
        assert_eq!(failure_label(Some("error"), None), "command failed");
        assert_eq!(
            failure_label(Some("screenshot"), None),
            "screenshot not saved"
        );
    }

    #[test]
    fn a_report_without_a_kind_is_judged_by_the_text() {
        assert_eq!(failure_label(None, Some("expect hp == 3")), "check failed");
        assert_eq!(failure_label(None, Some("click Start")), "command failed");
        assert_eq!(failure_label(None, None), "command failed");
        assert_eq!(
            failure_label(Some("something_new"), Some("expect hp")),
            "check failed"
        );
    }

    #[test]
    fn copying_a_baseline_onto_itself_keeps_the_file() {
        let folder = std::env::temp_dir().join(format!("drive_suite_copy_{}", std::process::id()));
        fs::create_dir_all(&folder).expect("create folder");
        let file = folder.join("a.png");
        fs::write(&file, b"image bytes").expect("write file");
        let result = copy_baseline(&file, &file);
        let kept = fs::read(&file).expect("read file");
        let _ = fs::remove_dir_all(&folder);
        assert!(result.is_ok());
        assert_eq!(kept, b"image bytes");
    }

    #[test]
    fn a_script_prefix_with_a_column_is_split() {
        assert_eq!(
            strip_script_prefix(
                "script tests/menu.drive line 2 column 1: unknown command \"key_tapp\""
            ),
            Some((2, Some(1), "unknown command \"key_tapp\""))
        );
    }

    #[test]
    fn a_script_prefix_without_a_column_is_split() {
        assert_eq!(
            strip_script_prefix("script t.jsonl line 3: unknown target \"cell\""),
            Some((3, None, "unknown target \"cell\""))
        );
    }

    #[test]
    fn a_path_with_spaces_or_the_word_line_is_still_split() {
        assert_eq!(
            strip_script_prefix("script my tests/a line b.drive line 12 column 4: bad"),
            Some((12, Some(4), "bad"))
        );
    }

    #[test]
    fn other_messages_are_not_split() {
        assert_eq!(
            strip_script_prefix("cannot read a.drive: no such file"),
            None
        );
        assert_eq!(strip_script_prefix("script a.drive line x: bad"), None);
        assert_eq!(strip_script_prefix("script a.drive line 3 bad"), None);
        assert_eq!(strip_script_prefix("script a.drive"), None);
    }

    fn shop_progress() -> Progress {
        Progress {
            line: 12,
            command: "wait_until shop_open == true".to_owned(),
        }
    }

    #[test]
    fn code_101_is_a_panic_with_or_without_progress() {
        assert_eq!(
            missing_report_reason_for(Some(101), None, None),
            "game exited with code 101 (panic) before writing its report"
        );
        assert_eq!(
            missing_report_reason_for(Some(101), None, Some(&shop_progress())),
            "game exited with code 101 (panic) at line 12: wait_until shop_open == true"
        );
    }

    #[test]
    fn another_code_is_a_crash_with_or_without_progress() {
        assert_eq!(
            missing_report_reason_for(Some(3), None, None),
            "game exited with code 3 before writing its report (crash?)"
        );
        assert_eq!(
            missing_report_reason_for(Some(3), None, Some(&shop_progress())),
            "game exited with code 3 (crash?) at line 12: wait_until shop_open == true"
        );
    }

    #[test]
    fn a_signal_is_named_as_a_kill() {
        assert_eq!(
            missing_report_reason_for(None, Some(9), None),
            "game was killed by signal 9 before writing its report (crash?)"
        );
        assert_eq!(
            missing_report_reason_for(None, Some(9), Some(&shop_progress())),
            "game was killed by signal 9 (crash?) at line 12: wait_until shop_open == true"
        );
    }

    #[test]
    fn a_timeout_names_the_line_when_there_is_progress() {
        assert_eq!(timed_out_reason(60, None), "timed out after 60s");
        assert_eq!(
            timed_out_reason(60, Some(&shop_progress())),
            "timed out after 60s at line 12: wait_until shop_open == true"
        );
    }

    #[test]
    fn the_progress_file_text_is_read_and_junk_is_not() {
        assert_eq!(
            Progress::parse(
                r#"{"script":"a.drive","line":12,"command":"wait_until shop_open == true"}"#
            ),
            Some(shop_progress())
        );
        assert_eq!(Progress::parse(""), None);
        assert_eq!(Progress::parse(r#"{"line":12"#), None);
    }

    #[test]
    fn the_panic_message_is_the_line_after_the_header() {
        let log = "2026-12-03T10:00:00Z  INFO game: started\n\
                   thread 'main' panicked at examples/driver_demo.rs:90:5:\n\
                   \n\
                   demo/panic was called  \n\
                   note: run with `RUST_BACKTRACE=1`\n\
                   2026-12-03T10:00:01Z  WARN game: bye\n";
        assert_eq!(panic_message(log), Some("demo/panic was called".to_owned()));
    }

    #[test]
    fn the_panic_message_is_found_with_a_thread_id_in_the_header() {
        let log = "thread 'Compute Task Pool (1)' (4242) panicked at src/a.rs:1:2:\nboom\n";
        assert_eq!(panic_message(log), Some("boom".to_owned()));
    }

    #[test]
    fn no_panic_header_or_no_message_gives_nothing() {
        assert_eq!(panic_message(""), None);
        assert_eq!(panic_message("INFO nothing here\n"), None);
        assert_eq!(
            panic_message("thread 'main' panicked at src/a.rs:1:2:\n"),
            None
        );
    }

    #[test]
    fn a_leftover_progress_file_is_removed_before_a_launch() {
        let folder =
            std::env::temp_dir().join(format!("drive_suite_progress_{}", std::process::id()));
        fs::create_dir_all(&folder).expect("create folder");
        fs::write(folder.join(PROGRESS_FILE_NAME), b"{}").expect("write file");
        remove_stale_files(&folder, true).expect("clean");
        let left = folder.join(PROGRESS_FILE_NAME).exists();
        let _ = fs::remove_dir_all(&folder);
        assert!(!left);
    }

    #[test]
    fn screenshot_paths_must_stay_inside_their_folder() {
        assert!(stays_inside(Path::new("open.png")));
        assert!(stays_inside(Path::new("menu/open.png")));
        assert!(!stays_inside(Path::new("../open.png")));
        assert!(!stays_inside(Path::new("")));
        let absolute = std::env::temp_dir().join("open.png");
        assert!(!stays_inside(&absolute));
    }

    #[test]
    fn stale_files_go_but_other_files_stay() {
        let folder = std::env::temp_dir().join(format!("drive_suite_stale_{}", std::process::id()));
        let nested = folder.join("menu");
        fs::create_dir_all(&nested).expect("create folders");
        for name in [
            "report.json",
            "game.log",
            "a.diff.png",
            "a.png",
            "keep.png",
            "notes.diff.png",
            "menu/b.diff.png",
            "menu/b.png",
            "shot",
            "shot.diff.png",
        ] {
            fs::write(folder.join(name), b"x").expect("write file");
        }
        fs::write(nested.join("report.json"), b"x").expect("write nested file");
        remove_stale_files(&folder, true).expect("clean");
        let exists = |name: &str| folder.join(name).exists();
        assert!(!exists("report.json"));
        assert!(!exists("game.log"));
        assert!(!exists("a.diff.png"));
        assert!(!exists("menu/b.diff.png"));
        assert!(exists("keep.png"));
        assert!(exists("a.png"));
        assert!(exists("menu/b.png"));
        assert!(exists("notes.diff.png"));
        assert!(exists("shot"));
        assert!(!exists("shot.diff.png"));
        assert!(exists("menu/report.json"));
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_pass_report_needs_a_clean_exit() {
        assert_eq!(pass_exit_reason(true, "exited with code 0"), None);
        assert_eq!(
            pass_exit_reason(false, "exited with code 101").as_deref(),
            Some("the game reported a pass but exited with code 101")
        );
    }

    #[test]
    fn the_diff_file_is_named_after_the_screenshot_path() {
        let settings = RunSettings {
            game: Path::new("g"),
            folder: Path::new("d"),
            out: Path::new("o"),
            window: Window::Offscreen,
            timeout_seconds: 1,
            tolerance: 0.0,
            pixel_threshold: 0,
            window_size: None,
            update_baselines: false,
            extra_arguments: &[],
        };
        let run = Run::new(&settings, "02_inventory", 1);
        assert_eq!(
            run.diff_path("menu/full.png"),
            Path::new("o")
                .join("02_inventory")
                .join("menu/full.diff.png")
        );
        assert_eq!(
            run.diff_path("full"),
            Path::new("o").join("02_inventory").join("full.diff.png")
        );
    }
}
