//! `report.json` for the whole suite, written in the out folder.

use serde::Serialize;

use crate::paths;
use crate::result::{Kind, Outcome, ScriptResult, Tally};

/// The `version` field of the suite's `report.json`.
pub const SUITE_REPORT_VERSION: u32 = 1;

#[derive(Debug, Serialize)]
struct SuiteReport<'a> {
    version: u32,
    folder: &'a str,
    game: &'a str,
    passed: usize,
    failed: usize,
    not_run: usize,
    duration_seconds: f64,
    scripts: Vec<ScriptEntry<'a>>,
}

#[derive(Debug, Serialize)]
struct ScriptEntry<'a> {
    name: &'a str,
    seed: u64,
    outcome: Outcome,
    reason: Option<&'a str>,
    kind: Option<Kind>,
    duration_seconds: f64,
    report: Option<String>,
    log: Option<String>,
}

fn round_to_milliseconds(seconds: f64) -> f64 {
    (seconds * 1000.0).round() / 1000.0
}

/// The suite's `report.json` as pretty JSON text, with a final newline.
///
/// # Errors
///
/// Returns the serializer's message in the unlikely case that encoding fails.
pub fn render(
    folder: &str,
    game: &str,
    results: &[ScriptResult],
    total_seconds: f64,
) -> Result<String, String> {
    let tally = Tally::of(results);
    let report = SuiteReport {
        version: SUITE_REPORT_VERSION,
        folder,
        game,
        passed: tally.passed,
        failed: tally.failed,
        not_run: tally.not_run,
        duration_seconds: round_to_milliseconds(total_seconds),
        scripts: results
            .iter()
            .map(|result| ScriptEntry {
                name: &result.name,
                seed: result.seed,
                outcome: result.outcome,
                reason: result.reason.as_deref(),
                kind: result.kind,
                duration_seconds: round_to_milliseconds(result.duration_seconds),
                report: result.report.as_ref().map(|path| paths::show(path)),
                log: result.log.as_ref().map(|path| paths::show(path)),
            })
            .collect(),
    };
    let mut text = serde_json::to_string_pretty(&report).map_err(|problem| problem.to_string())?;
    text.push('\n');
    Ok(text)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn the_report_uses_the_documented_names() {
        let mut passed = ScriptResult::passed("01_a", 1);
        passed.duration_seconds = 1.23456;
        passed.report = Some(PathBuf::from("out/01_a/report.json"));
        passed.log = Some(PathBuf::from("out/01_a/game.log"));
        let failed = ScriptResult::failed(
            "02_b",
            2,
            Kind::TimedOut,
            "timed out after 60s".to_owned(),
            "timed out".to_owned(),
        );
        let skipped = ScriptResult::not_run("03_c", 3);
        let text = render(
            "tests/drive",
            "target/game",
            &[passed, failed, skipped],
            9.87654,
        )
        .expect("encodes");
        let json: serde_json::Value = serde_json::from_str(&text).expect("valid json");
        assert_eq!(json["version"], 1);
        assert_eq!(json["folder"], "tests/drive");
        assert_eq!(json["game"], "target/game");
        assert_eq!(json["passed"], 1);
        assert_eq!(json["failed"], 1);
        assert_eq!(json["not_run"], 1);
        assert_eq!(json["duration_seconds"], 9.877);
        let scripts = &json["scripts"];
        assert_eq!(scripts[0]["name"], "01_a");
        assert_eq!(scripts[0]["seed"], 1);
        assert_eq!(scripts[0]["outcome"], "pass");
        assert_eq!(scripts[0]["kind"], "pass");
        assert_eq!(scripts[0]["reason"], serde_json::Value::Null);
        assert_eq!(scripts[0]["duration_seconds"], 1.235);
        assert_eq!(scripts[0]["report"], "out/01_a/report.json");
        assert_eq!(scripts[0]["log"], "out/01_a/game.log");
        assert_eq!(scripts[1]["outcome"], "fail");
        assert_eq!(scripts[1]["kind"], "timed_out");
        assert_eq!(scripts[1]["reason"], "timed out after 60s");
        assert_eq!(scripts[1]["report"], serde_json::Value::Null);
        assert_eq!(scripts[2]["outcome"], "not_run");
        assert_eq!(scripts[2]["kind"], "not_run");
        assert!(text.ends_with("}\n"));
    }

    #[test]
    fn every_kind_has_a_snake_case_name() {
        let names: Vec<String> = [
            Kind::Pass,
            Kind::CheckFailed,
            Kind::ScriptError,
            Kind::Crashed,
            Kind::TimedOut,
            Kind::ExitedEarly,
            Kind::ScreenshotMismatch,
            Kind::MissingBaseline,
            Kind::NotRun,
        ]
        .iter()
        .map(|kind| serde_json::to_value(kind).expect("encodes").to_string())
        .collect();
        assert_eq!(
            names,
            [
                "\"pass\"",
                "\"check_failed\"",
                "\"script_error\"",
                "\"crashed\"",
                "\"timed_out\"",
                "\"exited_early\"",
                "\"screenshot_mismatch\"",
                "\"missing_baseline\"",
                "\"not_run\"",
            ]
        );
    }
}
