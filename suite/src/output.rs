//! The lines the suite prints to the console.

use crate::result::{Outcome, ScriptResult, Tally};

/// The spaces in front of every line under a result line.
const DETAIL_INDENT: &str = "      ";

/// Column widths, so every result line lines up.
#[derive(Debug, Clone, Copy)]
pub struct Layout {
    name_width: usize,
    seed_width: usize,
}

impl Layout {
    /// Measures the widest name and seed in `entries` (name and seed pairs).
    pub fn new(entries: &[(String, u64)]) -> Self {
        Self {
            name_width: entries
                .iter()
                .map(|(name, _)| name.chars().count())
                .max()
                .unwrap_or(0),
            seed_width: entries
                .iter()
                .map(|(_, seed)| seed_text(*seed).chars().count())
                .max()
                .unwrap_or(0),
        }
    }
}

fn seed_text(seed: u64) -> String {
    format!("seed={seed}")
}

/// `1 check` or `2 checks`.
pub fn plural(count: u64, word: &str) -> String {
    if count == 1 {
        format!("{count} {word}")
    } else {
        format!("{count} {word}s")
    }
}

/// Seconds with one decimal, such as `1.8s`.
pub fn format_seconds(seconds: f64) -> String {
    format!("{seconds:.1}s")
}

/// The first line of the output.
pub fn header(count: usize, folder: &str, window_word: &str) -> String {
    let scripts = if count == 1 { "script" } else { "scripts" };
    format!("drive-suite: {count} {scripts} in {folder}, running one at a time, {window_word}")
}

/// The lines for one finished script. `rerun` is the command that runs only this script. A
/// script that did not run prints nothing here.
pub fn result_lines(result: &ScriptResult, layout: &Layout, rerun: &str) -> Vec<String> {
    let name = &result.name;
    let seed = seed_text(result.seed);
    let name_width = layout.name_width;
    let seed_width = layout.seed_width;
    let mut lines = Vec::new();
    match result.outcome {
        Outcome::NotRun => return lines,
        Outcome::Pass => lines.push(format!(
            "PASS  {name:<name_width$}  {seed:<seed_width$}  {}, {}    {}",
            plural(result.checks, "check"),
            plural(result.screenshots, "screenshot"),
            format_seconds(result.duration_seconds),
        )),
        Outcome::Fail => lines.push(format!(
            "FAIL  {name:<name_width$}  {seed:<seed_width$}  {}",
            result.reason.as_deref().unwrap_or("failed")
        )),
    }
    for detail in &result.details {
        lines.push(format!("{DETAIL_INDENT}{detail}"));
    }
    if result.outcome == Outcome::Fail {
        lines.push(format!("{DETAIL_INDENT}rerun: {rerun}"));
    }
    lines
}

/// The closing lines: the totals, then every failure again so a long log still ends with the
/// answer, then every script that did not run.
pub fn summary_lines(results: &[ScriptResult], layout: &Layout, total_seconds: f64) -> Vec<String> {
    let tally = Tally::of(results);
    let mut totals = format!("{} passed, {} failed", tally.passed, tally.failed);
    if tally.not_run > 0 {
        totals.push_str(&format!(", {} not run", tally.not_run));
    }
    let mut lines = vec![format!(
        "drive-suite: {totals} ({})",
        format_seconds(total_seconds)
    )];
    let name_width = layout.name_width;
    for result in results {
        if result.outcome != Outcome::Pass {
            lines.push(format!(
                "  {:<name_width$}  {}",
                result.name, result.summary
            ));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::result::Kind;

    fn layout() -> Layout {
        Layout::new(&[
            ("01_main_menu".to_owned(), 1),
            ("02_inventory".to_owned(), 42),
            ("03_save".to_owned(), 7),
        ])
    }

    fn failure(name: &str, seed: u64, reason: &str) -> ScriptResult {
        ScriptResult::failed(
            name,
            seed,
            Kind::CheckFailed,
            reason.to_owned(),
            "check failed (line 5)".to_owned(),
        )
    }

    #[test]
    fn plurals_follow_the_count() {
        assert_eq!(plural(0, "check"), "0 checks");
        assert_eq!(plural(1, "check"), "1 check");
        assert_eq!(plural(2, "screenshot"), "2 screenshots");
    }

    #[test]
    fn durations_have_one_decimal() {
        assert_eq!(format_seconds(1.84), "1.8s");
        assert_eq!(format_seconds(0.0), "0.0s");
        assert_eq!(format_seconds(12.0), "12.0s");
    }

    #[test]
    fn the_header_pluralizes_scripts() {
        assert_eq!(
            header(3, "tests/drive", "offscreen"),
            "drive-suite: 3 scripts in tests/drive, running one at a time, offscreen"
        );
        assert!(header(1, "d", "onscreen").contains("1 script in d"));
    }

    #[test]
    fn a_pass_line_has_counts_and_time() {
        let mut result = ScriptResult::passed("01_main_menu", 1);
        result.checks = 2;
        result.screenshots = 1;
        result.duration_seconds = 1.8;
        assert_eq!(
            result_lines(&result, &layout(), "unused"),
            ["PASS  01_main_menu  seed=1   2 checks, 1 screenshot    1.8s"]
        );
    }

    #[test]
    fn a_pass_line_with_nothing_counted_uses_plurals() {
        let result = ScriptResult::passed("01_main_menu", 1);
        let lines = result_lines(&result, &layout(), "unused");
        assert!(lines[0].contains("0 checks, 0 screenshots"), "{lines:?}");
    }

    #[test]
    fn names_and_seeds_are_padded() {
        let lines = result_lines(&failure("03_save", 7, "boom"), &layout(), "rerun it");
        assert_eq!(lines[0], "FAIL  03_save       seed=7   boom");
    }

    #[test]
    fn a_failure_shows_details_and_the_rerun_command() {
        let mut result = failure("02_inventory", 42, "line 5: check failed: got 100");
        result.details = vec!["log: out/02_inventory/game.log".to_owned()];
        assert_eq!(
            result_lines(
                &result,
                &layout(),
                "drive-suite d --game g --only 02_inventory"
            ),
            [
                "FAIL  02_inventory  seed=42  line 5: check failed: got 100",
                "      log: out/02_inventory/game.log",
                "      rerun: drive-suite d --game g --only 02_inventory",
            ]
        );
    }

    #[test]
    fn a_script_that_did_not_run_prints_no_result_line() {
        let result = ScriptResult::not_run("03_save", 7);
        assert!(result_lines(&result, &layout(), "x").is_empty());
    }

    #[test]
    fn the_summary_repeats_failures_and_not_run_scripts() {
        let results = vec![
            ScriptResult::passed("01_main_menu", 1),
            failure("02_inventory", 42, "x"),
            ScriptResult::not_run("03_save", 7),
        ];
        assert_eq!(
            summary_lines(&results, &layout(), 7.94),
            [
                "drive-suite: 1 passed, 1 failed, 1 not run (7.9s)",
                "  02_inventory  check failed (line 5)",
                "  03_save       not run (stopped after the first failure)",
            ]
        );
    }

    #[test]
    fn an_all_pass_summary_is_one_line() {
        let results = vec![ScriptResult::passed("01_main_menu", 1)];
        assert_eq!(
            summary_lines(&results, &layout(), 1.0),
            ["drive-suite: 1 passed, 0 failed (1.0s)"]
        );
    }
}
