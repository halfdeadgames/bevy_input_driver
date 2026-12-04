//! The plain lines a script run prints to stdout, so a test runner can read them.
//!
//! The functions return text and print nothing, so tests can check the exact lines. Only
//! [`print_line`] writes to stdout.

use std::{path::Path, time::Duration};

use crate::{
    checks::truncate_message, remote_call::escape_control_characters, status::CommandOutcome,
};

const PREFIX: &str = "[drive]";

// A detail line lines up under the command text: the prefix and a space, then the width of
// `{id:>2} {word:<5} `.
const DETAIL_INDENT: usize = 9;

const MAXIMUM_READ_CHARACTERS: usize = 100;

/// Prints one line to stdout. The one place the driver prints.
pub(crate) fn print_line(text: &str) {
    println!("{text}");
}

/// The last part of a script path, or the whole text when it has no file name.
pub(crate) fn file_name(path: &str) -> String {
    Path::new(path).file_name().map_or_else(
        || path.to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// The line printed once when a script is loaded.
pub(crate) fn header(file_name: &str, command_count: usize) -> String {
    format!("{PREFIX} {file_name}: {command_count} commands")
}

/// The line for one command result. `read` is what a `read` command read (compact JSON, or
/// `error: <problem>`), shown after the text as ` = <read>` and cut at 100 characters. `elapsed`
/// is shown after that, in seconds with one decimal.
pub(crate) fn result_line(
    id: u64,
    outcome: CommandOutcome,
    text: &str,
    read: Option<&str>,
    elapsed: Option<Duration>,
) -> String {
    let word = match outcome {
        CommandOutcome::Ok => "ok",
        CommandOutcome::Failed => "FAIL",
        CommandOutcome::Skipped => "skip",
    };
    let duration = elapsed.map_or_else(String::new, |elapsed| {
        format!(" ({:.1}s)", elapsed.as_secs_f64())
    });
    let read = read.map_or_else(String::new, |read| {
        format!(" = {}", shortened(&escape_control_characters(read)))
    });
    // Not cut again here: the queue already capped the text and ended it with a cut count.
    let text = escape_control_characters(text);
    format!("{PREFIX} {id:>2} {word:<5} {text}{read}{duration}")
}

// Cuts at a character count so a multi-byte character is never split.
fn shortened(read: &str) -> String {
    match read.char_indices().nth(MAXIMUM_READ_CHARACTERS) {
        Some((cut, _)) => format!("{}...", &read[..cut]),
        None => read.to_owned(),
    }
}

/// The line under a failed command, with the failure message starting under the command text.
pub(crate) fn detail_line(message: &str) -> String {
    let single_line = truncate_message(&escape_control_characters(message));
    format!("{PREFIX} {:DETAIL_INDENT$}{single_line}", "")
}

/// The verdict of a `quit`: `PASS` when the exit is a success, else `FAIL` with the line of the
/// first failed script command, if a script line failed.
pub(crate) fn quit_verdict(
    success: bool,
    file_name: Option<&str>,
    failed_line: Option<usize>,
) -> String {
    let word = if success { "PASS" } else { "FAIL" };
    let mut text = verdict_start(word, file_name);
    if !success && let Some(line) = failed_line {
        text.push_str(&format!(" (line {line})"));
    }
    text
}

/// The line for one problem that kept a script from running.
pub(crate) fn problem_line(problem: &str) -> String {
    format!("{PREFIX} {problem}")
}

/// The verdict when a script could not be used (exit code 2).
pub(crate) fn not_run_verdict(file_name: Option<&str>) -> String {
    format!("{}: script not run", verdict_start("FAIL", file_name))
}

/// The verdict when the game exited before the script finished (exit code 3), with the line that
/// was running or next, if known.
pub(crate) fn game_exited_verdict(file_name: Option<&str>, line: Option<usize>) -> String {
    let mut text = format!(
        "{}: the game exited before the script finished",
        verdict_start("FAIL", file_name)
    );
    if let Some(line) = line {
        text.push_str(&format!(" (line {line})"));
    }
    text
}

fn verdict_start(word: &str, file_name: Option<&str>) -> String {
    match file_name {
        Some(name) => format!("{PREFIX} {word} {name}"),
        None => format!("{PREFIX} {word}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_header_names_the_file_and_counts_commands() {
        assert_eq!(
            header("menu_flow.drive", 9),
            "[drive] menu_flow.drive: 9 commands"
        );
    }

    #[test]
    fn file_names_drop_the_directory() {
        assert_eq!(file_name("tests/menu_flow.drive"), "menu_flow.drive");
        assert_eq!(file_name("menu_flow.drive"), "menu_flow.drive");
    }

    #[test]
    fn an_ok_line_may_end_with_a_duration() {
        assert_eq!(
            result_line(
                1,
                CommandOutcome::Ok,
                "wait_until_drawn",
                None,
                Some(Duration::from_millis(800))
            ),
            "[drive]  1 ok    wait_until_drawn (0.8s)"
        );
        assert_eq!(
            result_line(2, CommandOutcome::Ok, "click \"New Game\"", None, None),
            "[drive]  2 ok    click \"New Game\""
        );
    }

    #[test]
    fn a_failed_line_has_a_detail_line_under_the_text() {
        assert_eq!(
            result_line(
                6,
                CommandOutcome::Failed,
                "wait_until state == \"Playing\"",
                None,
                None
            ),
            "[drive]  6 FAIL  wait_until state == \"Playing\""
        );
        assert_eq!(
            detail_line("timed out after 5s; last value \"NameEntry\""),
            "[drive]          timed out after 5s; last value \"NameEntry\""
        );
    }

    #[test]
    fn a_multi_line_detail_prints_as_one_escaped_line() {
        let line = detail_line("first\n[drive] PASS fake.drive");
        assert_eq!(line, "[drive]          first\\n[drive] PASS fake.drive");
        assert!(!line.contains('\n'));
    }

    #[test]
    fn command_text_is_escaped_on_the_console() {
        let line = result_line(1, CommandOutcome::Ok, "a\u{85}b\u{2028}c\nd", None, None);
        assert_eq!(line, "[drive]  1 ok    a\\u{85}b\\u{2028}c\\nd");
    }

    #[test]
    fn a_capped_command_keeps_its_cut_count_on_the_console() {
        let capped = format!("{}… (500 more characters cut)", "x".repeat(1000));
        let line = result_line(1, CommandOutcome::Ok, &capped, None, None);
        assert!(line.ends_with("… (500 more characters cut)"), "{line}");
    }

    #[test]
    fn a_failed_wait_shows_its_duration() {
        assert_eq!(
            result_line(
                6,
                CommandOutcome::Failed,
                "wait_seconds 5",
                None,
                Some(Duration::from_millis(5040))
            ),
            "[drive]  6 FAIL  wait_seconds 5 (5.0s)"
        );
    }

    #[test]
    fn a_skipped_line_reads_skip() {
        assert_eq!(
            result_line(
                7,
                CommandOutcome::Skipped,
                "expect hero_name == \"Aria\"",
                None,
                None
            ),
            "[drive]  7 skip  expect hero_name == \"Aria\""
        );
    }

    #[test]
    fn a_read_line_ends_with_the_value() {
        assert_eq!(
            result_line(
                2,
                CommandOutcome::Ok,
                "read hero_name",
                Some("\"Aria\""),
                None
            ),
            "[drive]  2 ok    read hero_name = \"Aria\""
        );
        assert_eq!(
            result_line(
                3,
                CommandOutcome::Ok,
                "read button_is_green",
                Some("false"),
                None
            ),
            "[drive]  3 ok    read button_is_green = false"
        );
    }

    #[test]
    fn a_read_error_shows_the_problem() {
        assert_eq!(
            result_line(
                5,
                CommandOutcome::Ok,
                "read boss_hp",
                Some("error: boss not spawned yet"),
                None
            ),
            "[drive]  5 ok    read boss_hp = error: boss not spawned yet"
        );
    }

    #[test]
    fn a_long_read_value_is_cut_at_one_hundred_characters() {
        let exact = "a".repeat(100);
        assert_eq!(
            result_line(1, CommandOutcome::Ok, "read x", Some(&exact), None),
            format!("[drive]  1 ok    read x = {exact}")
        );
        let long = "a".repeat(101);
        assert_eq!(
            result_line(1, CommandOutcome::Ok, "read x", Some(&long), None),
            format!("[drive]  1 ok    read x = {exact}...")
        );
    }

    #[test]
    fn a_read_cut_never_splits_a_multi_byte_character() {
        let value = format!("{}é{}", "a".repeat(99), "b".repeat(5));
        let kept = format!("{}é", "a".repeat(99));
        assert_eq!(
            result_line(1, CommandOutcome::Ok, "read x", Some(&value), None),
            format!("[drive]  1 ok    read x = {kept}...")
        );
    }

    #[test]
    fn a_quit_verdict_passes_or_fails_with_the_first_failed_line() {
        assert_eq!(
            quit_verdict(true, Some("menu_flow.drive"), None),
            "[drive] PASS menu_flow.drive"
        );
        assert_eq!(
            quit_verdict(false, Some("menu_flow.drive"), Some(15)),
            "[drive] FAIL menu_flow.drive (line 15)"
        );
        assert_eq!(
            quit_verdict(false, Some("menu_flow.drive"), None),
            "[drive] FAIL menu_flow.drive"
        );
    }

    #[test]
    fn a_quit_verdict_without_a_script_has_no_file_name() {
        assert_eq!(quit_verdict(true, None, None), "[drive] PASS");
        assert_eq!(quit_verdict(false, None, None), "[drive] FAIL");
    }

    #[test]
    fn the_exit_two_lines_name_each_problem_then_the_verdict() {
        assert_eq!(
            problem_line("script a.drive line 2: unknown check \"hp\""),
            "[drive] script a.drive line 2: unknown check \"hp\""
        );
        assert_eq!(
            not_run_verdict(Some("a.drive")),
            "[drive] FAIL a.drive: script not run"
        );
        assert_eq!(not_run_verdict(None), "[drive] FAIL: script not run");
    }

    #[test]
    fn the_exit_three_verdict_names_the_line() {
        assert_eq!(
            game_exited_verdict(Some("a.drive"), Some(4)),
            "[drive] FAIL a.drive: the game exited before the script finished (line 4)"
        );
        assert_eq!(
            game_exited_verdict(Some("a.drive"), None),
            "[drive] FAIL a.drive: the game exited before the script finished"
        );
    }
}
