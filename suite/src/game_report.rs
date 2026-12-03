//! The report file the game writes with `--drive-report`.
//!
//! The suite reads only the fields it needs and ignores the rest, so a game that adds a field
//! later still works.

use serde::Deserialize;

/// The report version this suite understands.
pub const SUPPORTED_VERSION: u64 = 1;

/// How the game says the script ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Every command ran and none failed.
    Pass,
    /// A command failed.
    Fail,
    /// The script could not be used, so nothing ran.
    NotRun,
    /// The game exited before the script finished.
    ExitedEarly,
}

/// The first command that went wrong.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Failure {
    /// What kind of problem it was: `check`, `command`, `screenshot`, `error`, `script`, or
    /// `exited`. Reports from older games have none.
    #[serde(default)]
    pub kind: Option<String>,
    /// The script line, when the problem came from one.
    #[serde(default)]
    pub line: Option<u64>,
    /// The text of the command.
    #[serde(default)]
    pub text: Option<String>,
    /// What went wrong.
    #[serde(default)]
    pub message: String,
}

/// How many things the script did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Counts {
    /// The number of `expect` commands that ran.
    pub checks: u64,
    /// The number of screenshots written.
    pub screenshots: u64,
}

/// One screenshot the script took.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ReportedScreenshot {
    /// The path as the script wrote it. The baseline has the same relative path.
    pub path: String,
    /// The file the game wrote.
    pub file: String,
}

/// The parts of the game's report that the suite uses.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GameReport {
    /// How the script ended.
    pub verdict: Verdict,
    /// The first problem, when there was one.
    #[serde(default)]
    pub failure: Option<Failure>,
    /// What the script did.
    #[serde(default)]
    pub counts: Counts,
    /// The screenshots the script took, in order.
    #[serde(default)]
    pub screenshots: Vec<ReportedScreenshot>,
}

impl GameReport {
    /// Parses the text of a report file.
    ///
    /// # Errors
    ///
    /// Returns a plain message when the text is not JSON, has no usable version, has a version
    /// other than 1, or does not have the expected fields.
    pub fn parse(text: &str) -> Result<Self, String> {
        let value: serde_json::Value = serde_json::from_str(text)
            .map_err(|problem| format!("the game's report is not valid JSON: {problem}"))?;
        match value.get("version").and_then(serde_json::Value::as_u64) {
            Some(SUPPORTED_VERSION) => {}
            Some(other) => {
                return Err(format!(
                    "the game's report has version {other}, but this drive-suite reads version \
                     {SUPPORTED_VERSION} only; use a drive-suite and a bevy_input_driver from \
                     the same release"
                ));
            }
            None => {
                return Err(format!(
                    "the game's report has no version number; this drive-suite reads version \
                     {SUPPORTED_VERSION} only. Use a drive-suite and a bevy_input_driver from the \
                     same release"
                ));
            }
        }
        serde_json::from_value(value)
            .map_err(|problem| format!("the game's report is not in the expected shape: {problem}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report_text(verdict: &str, extra: &str) -> String {
        format!(
            r#"{{"version":1,"script":"a.drive","verdict":"{verdict}","exit_code":0,"seed":1,
            "failure":null,"counts":{{"commands":3,"passed":3,"failed":0,"skipped":0,
            "checks":2,"screenshots":1}},
            "screenshots":[{{"path":"open.png","file":"out/open.png","line":7}}],
            "duration_seconds":1.5{extra}}}"#
        )
    }

    #[test]
    fn a_passing_report_is_read() {
        let report = GameReport::parse(&report_text("pass", "")).expect("valid report");
        assert_eq!(report.verdict, Verdict::Pass);
        assert_eq!(report.failure, None);
        assert_eq!(report.counts.checks, 2);
        assert_eq!(report.counts.screenshots, 1);
        assert_eq!(
            report.screenshots,
            [ReportedScreenshot {
                path: "open.png".to_owned(),
                file: "out/open.png".to_owned(),
            }]
        );
    }

    #[test]
    fn every_verdict_is_read() {
        for (word, verdict) in [
            ("pass", Verdict::Pass),
            ("fail", Verdict::Fail),
            ("not_run", Verdict::NotRun),
            ("exited_early", Verdict::ExitedEarly),
        ] {
            let report = GameReport::parse(&report_text(word, "")).expect("valid report");
            assert_eq!(report.verdict, verdict);
        }
    }

    #[test]
    fn a_failure_keeps_its_line_text_and_message() {
        let text = r#"{"version":1,"verdict":"fail",
            "failure":{"line":5,"text":"expect hp == 80","message":"got 100"}}"#;
        let report = GameReport::parse(text).expect("valid report");
        assert_eq!(
            report.failure,
            Some(Failure {
                kind: None,
                line: Some(5),
                text: Some("expect hp == 80".to_owned()),
                message: "got 100".to_owned(),
            })
        );
    }

    #[test]
    fn a_failure_keeps_its_kind_when_the_game_wrote_one() {
        let text = r#"{"version":1,"verdict":"fail",
            "failure":{"kind":"check","line":5,"text":"expect hp == 80","message":"got 100"}}"#;
        let report = GameReport::parse(text).expect("valid report");
        assert_eq!(
            report.failure.expect("a failure").kind.as_deref(),
            Some("check")
        );
    }

    #[test]
    fn a_failure_may_have_a_null_line() {
        let text = r#"{"version":1,"verdict":"not_run",
            "failure":{"line":null,"text":null,"message":"no such file"}}"#;
        let report = GameReport::parse(text).expect("valid report");
        assert_eq!(report.failure.expect("a failure").line, None);
    }

    #[test]
    fn an_unknown_field_is_ignored() {
        let report = GameReport::parse(&report_text("pass", r#","new_field":{"a":1}"#));
        assert!(report.is_ok(), "{report:?}");
    }

    #[test]
    fn another_version_is_refused_plainly() {
        let problem =
            GameReport::parse(r#"{"version":2,"verdict":"pass"}"#).expect_err("version 2");
        assert!(problem.contains("version 2"), "{problem}");
        assert!(problem.contains("version 1 only"), "{problem}");
        let problem = GameReport::parse(r#"{"verdict":"pass"}"#).expect_err("no version");
        assert!(problem.contains("no version"), "{problem}");
    }

    #[test]
    fn text_that_is_not_json_is_refused() {
        assert!(GameReport::parse("not json").is_err());
    }
}
