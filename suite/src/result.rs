//! What happened to one script.

use std::path::PathBuf;

use serde::Serialize;

/// Whether a script passed, failed, or was never started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The script ran and everything matched.
    Pass,
    /// The script ran and something went wrong.
    Fail,
    /// The script was skipped because an earlier one failed with `--fail-fast`.
    NotRun,
}

/// The reason a script failed, or `Pass`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Nothing went wrong.
    Pass,
    /// A command in the script failed, such as an `expect`.
    CheckFailed,
    /// The script could not be used (a syntax error or an unknown name).
    ScriptError,
    /// The game ended without writing its report, or wrote one the suite cannot use.
    Crashed,
    /// The game did not finish within the timeout and was killed.
    TimedOut,
    /// The game exited before the script finished.
    ExitedEarly,
    /// A screenshot differs from its baseline.
    ScreenshotMismatch,
    /// A screenshot has no baseline.
    MissingBaseline,
    /// The script was skipped because an earlier one failed with `--fail-fast`.
    NotRun,
}

/// Everything the console, `report.json`, and the JUnit file say about one script.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptResult {
    /// The script's file name without `.drive`.
    pub name: String,
    /// The seed the game ran with.
    pub seed: u64,
    /// Pass, fail, or not run.
    pub outcome: Outcome,
    /// Why it failed. `None` for a script that did not run.
    pub kind: Option<Kind>,
    /// The single most important reason, for a failure.
    pub reason: Option<String>,
    /// A few words for the final block, such as `screenshot mismatch (full.png)`.
    pub summary: String,
    /// Extra lines shown under the result line, without their indent.
    pub details: Vec<String>,
    /// How many `expect` commands ran.
    pub checks: u64,
    /// How many screenshots the script took.
    pub screenshots: u64,
    /// How long the script took, in seconds.
    pub duration_seconds: f64,
    /// The game's own report file, when it wrote one.
    pub report: Option<PathBuf>,
    /// The game's log file.
    pub log: Option<PathBuf>,
}

impl ScriptResult {
    /// A script that passed.
    pub fn passed(name: &str, seed: u64) -> Self {
        Self {
            name: name.to_owned(),
            seed,
            outcome: Outcome::Pass,
            kind: Some(Kind::Pass),
            reason: None,
            summary: String::new(),
            details: Vec::new(),
            checks: 0,
            screenshots: 0,
            duration_seconds: 0.0,
            report: None,
            log: None,
        }
    }

    /// A script that failed for `reason`; `summary` is the short form for the final block.
    pub fn failed(name: &str, seed: u64, kind: Kind, reason: String, summary: String) -> Self {
        Self {
            outcome: Outcome::Fail,
            kind: Some(kind),
            reason: Some(reason),
            summary,
            ..Self::passed(name, seed)
        }
    }

    /// A script that was skipped.
    pub fn not_run(name: &str, seed: u64) -> Self {
        Self {
            outcome: Outcome::NotRun,
            kind: Some(Kind::NotRun),
            summary: "not run (stopped after the first failure)".to_owned(),
            ..Self::passed(name, seed)
        }
    }
}

/// How many scripts ended each way.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tally {
    /// Scripts that passed.
    pub passed: usize,
    /// Scripts that failed.
    pub failed: usize,
    /// Scripts that did not run.
    pub not_run: usize,
}

impl Tally {
    /// Counts the outcomes in `results`.
    pub fn of(results: &[ScriptResult]) -> Self {
        let mut tally = Self::default();
        for result in results {
            match result.outcome {
                Outcome::Pass => tally.passed += 1,
                Outcome::Fail => tally.failed += 1,
                Outcome::NotRun => tally.not_run += 1,
            }
        }
        tally
    }
}
