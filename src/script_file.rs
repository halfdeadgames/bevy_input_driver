//! Loading a command script named at launch: JSON Lines, or the `.drive` text format for a path
//! ending in `.drive`.

use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
};

use bevy::{app::AppExit, log::info, prelude::*};

use crate::{
    checks::DriverChecks,
    commands::{CommandParseError, DriverCommand, parse_marked_command_text},
    console,
    plugin::{DriverSettings, DriverWithoutRemote},
    real_input::RealInputBlocking,
    report::{RunEnd, flag_value_problems, queue_run_report},
    status::DriverStatus,
    steps::{DriverQueue, SourcedCommand},
    targets::DriverTargets,
    text_script::{
        TextParseError, closest, did_you_mean, is_invisible_character,
        make_invisible_characters_visible, parse_marked_text_line, strip_text_comment,
    },
};

const SCRIPT_ARGUMENT: &str = "--drive-script";
const OLD_SCRIPT_ARGUMENT: &str = "--input-script";
const SCRIPT_ARGUMENT_WITH_EQUALS: &str = "--drive-script=";
const OLD_SCRIPT_ARGUMENT_WITH_EQUALS: &str = "--input-script=";

/// Exit code when a launch script cannot be used, so the run ends instead of idling: the file is
/// missing or has a bad line, or a command names a check or target that nothing is registered
/// under. It differs from code 1 (a failed command) so a caller can tell "never started" from
/// "failed".
pub const SCRIPT_NOT_RUN_EXIT_CODE: u8 = 2;

/// Exit code when the game exited on its own (or its window closed) before the launch script
/// reached its `quit`. A panic is not covered and keeps Rust's code 101.
pub const GAME_EXITED_EARLY_EXIT_CODE: u8 = 3;

/// Why a launch script could not be used.
#[derive(Debug)]
pub enum ScriptFileError {
    /// `--drive-script` was the last argument, with no path after it.
    MissingPathArgument,
    /// The file could not be read.
    Read {
        /// Script path.
        path: PathBuf,
        /// IO failure.
        source: io::Error,
    },
    /// A line is not a valid command.
    Line {
        /// Script path.
        path: PathBuf,
        /// One-based line number.
        line: usize,
        /// Parse failure.
        source: CommandParseError,
    },
    /// A line of a `.drive` text script is not a valid command.
    TextLine {
        /// Script path.
        path: PathBuf,
        /// One-based line number.
        line: usize,
        /// Parse failure, with the column.
        source: TextParseError,
    },
    /// A command names a check or target that nothing is registered under.
    UnknownName {
        /// Script path.
        path: PathBuf,
        /// One-based line number.
        line: usize,
        /// What the name is for: `check` or `target`.
        kind: &'static str,
        /// The name the script used.
        name: String,
        /// Every name registered for that kind, sorted.
        registered: Vec<String>,
    },
}

impl fmt::Display for ScriptFileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingPathArgument => {
                write!(formatter, "{SCRIPT_ARGUMENT} needs a file path after it")
            }
            Self::Read { path, source } => {
                write!(
                    formatter,
                    "script {}: cannot read file: {source}",
                    path.display()
                )
            }
            Self::Line { path, line, source } => {
                write!(formatter, "script {} line {line}: {source}", path.display())
            }
            Self::TextLine { path, line, source } => match source.column {
                Some(column) => write!(
                    formatter,
                    "script {} line {line} column {column}: {}",
                    path.display(),
                    source.message
                ),
                None => write!(
                    formatter,
                    "script {} line {line}: {}",
                    path.display(),
                    source.message
                ),
            },
            Self::UnknownName {
                path,
                line,
                kind,
                name,
                registered,
            } => {
                let suggestion = closest(name, registered.iter().map(String::as_str));
                let hint = match suggestion {
                    Some(_) => did_you_mean(suggestion),
                    None if registered.is_empty() => format!("; no {kind}s are registered"),
                    None => format!("; registered {kind}s: {}", registered.join(", ")),
                };
                write!(
                    formatter,
                    "script {} line {line}: unknown {kind} \"{name}\"{hint}",
                    path.display()
                )
            }
        }
    }
}

impl std::error::Error for ScriptFileError {}

impl ScriptFileError {
    /// The script line the problem is on, when it has one.
    fn line(&self) -> Option<usize> {
        match self {
            Self::MissingPathArgument | Self::Read { .. } => None,
            Self::Line { line, .. }
            | Self::TextLine { line, .. }
            | Self::UnknownName { line, .. } => Some(*line),
        }
    }
}

/// Finds the script path in process arguments, as `--drive-script <path>` or
/// `--drive-script=<path>`. The older spelling `--input-script` still works in both forms. The
/// first argument is the program name and is ignored by callers.
///
/// # Errors
///
/// Returns [`ScriptFileError::MissingPathArgument`] when the flag has no value.
pub fn script_path_from_arguments(
    arguments: impl IntoIterator<Item = String>,
) -> Result<Option<PathBuf>, ScriptFileError> {
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        if argument == SCRIPT_ARGUMENT || argument == OLD_SCRIPT_ARGUMENT {
            return arguments
                .next()
                .map(|path| Some(PathBuf::from(path)))
                .ok_or(ScriptFileError::MissingPathArgument);
        }
        if let Some(path) = argument
            .strip_prefix(SCRIPT_ARGUMENT_WITH_EQUALS)
            .or_else(|| argument.strip_prefix(OLD_SCRIPT_ARGUMENT_WITH_EQUALS))
        {
            return Ok(Some(PathBuf::from(path)));
        }
    }
    Ok(None)
}

/// One command of a loaded script, with where it came from.
///
/// The line number and text let a later report point at the script line that failed.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptCommand {
    /// One-based line number in the script file.
    pub line: usize,
    /// The command as written: the line without surrounding blanks and, in a `.drive` file,
    /// without a trailing comment.
    pub text: String,
    /// True when the line is marked `always`, so it still runs after a failure that stops the
    /// queue.
    pub always: bool,
    /// The parsed command.
    pub command: DriverCommand,
}

/// True when the path names a `.drive` text script, which uses the text format instead of JSON
/// Lines.
#[must_use]
pub fn is_text_script(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("drive"))
}

/// Parses script text. A path ending in `.drive` holds the text format (one command per line,
/// `#` comments); any other path holds JSON Lines (one JSON command per line, with `//` and `#`
/// comment lines). Blank lines are skipped in both. Parses everything before returning anything.
///
/// # Errors
///
/// Returns [`ScriptFileError::Line`] (JSON Lines) or [`ScriptFileError::TextLine`] (text) naming
/// the first bad line.
pub fn parse_script_text(path: &Path, text: &str) -> Result<Vec<ScriptCommand>, ScriptFileError> {
    // Some editors save a UTF-8 byte order mark; it is not part of the first line.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if is_text_script(path) {
        parse_text_script(path, text)
    } else {
        parse_json_lines_script(path, text)
    }
}

fn parse_text_script(path: &Path, text: &str) -> Result<Vec<ScriptCommand>, ScriptFileError> {
    let mut commands = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let parsed = parse_marked_text_line(line).map_err(|source| ScriptFileError::TextLine {
            path: path.to_path_buf(),
            line: index + 1,
            source,
        })?;
        if let Some(parsed) = parsed {
            commands.push(ScriptCommand {
                line: index + 1,
                text: strip_text_comment(line).trim().to_owned(),
                always: parsed.always,
                command: parsed.command,
            });
        }
    }
    Ok(commands)
}

fn parse_json_lines_script(path: &Path, text: &str) -> Result<Vec<ScriptCommand>, ScriptFileError> {
    let mut commands = Vec::new();
    for (index, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("//") || line.starts_with('#') {
            continue;
        }
        let parsed = parse_marked_command_text(line).map_err(|source| ScriptFileError::Line {
            path: path.to_path_buf(),
            line: index + 1,
            source: explain_json_line_problem(line, source),
        })?;
        commands.push(ScriptCommand {
            line: index + 1,
            text: line.to_owned(),
            always: parsed.always,
            command: parsed.command,
        });
    }
    Ok(commands)
}

/// Replaces serde's bare JSON errors with plainer ones for two mistakes: a comment after the JSON
/// on the same line, and invisible characters that serde does not show.
fn explain_json_line_problem(line: &str, source: CommandParseError) -> CommandParseError {
    let CommandParseError::Json(json_error) = &source else {
        return source;
    };
    let mut values = serde_json::Deserializer::from_str(line).into_iter::<serde_json::Value>();
    if let Some(Ok(_)) = values.next() {
        let end = values.byte_offset();
        let rest = line[end..].trim_start();
        if rest.starts_with("//") || rest.starts_with('#') {
            let hint = format!(
                "a comment must be on its own line in a JSON Lines file; move \"{rest}\" to the \
                 line above"
            );
            // The JSON before the comment can have its own mistake; name that one first, so
            // moving the comment is not the only fix the writer hears about.
            return match parse_marked_command_text(&line[..end]) {
                Ok(_) => CommandParseError::Invalid(hint),
                Err(error) => CommandParseError::Invalid(format!("{error}; also, {hint}")),
            };
        }
    }
    // A tab is ordinary JSON whitespace, so it alone must not turn a plain error into this one.
    if line
        .chars()
        .any(|character| character != '\t' && is_invisible_character(character))
    {
        return CommandParseError::Invalid(format!(
            "{json_error}; the line reads {}",
            make_invisible_characters_visible(line)
        ));
    }
    source
}

fn load_script_commands(path: &Path) -> Result<Vec<ScriptCommand>, ScriptFileError> {
    let read_error = |source| ScriptFileError::Read {
        path: path.to_path_buf(),
        source,
    };
    if path.is_dir() {
        return Err(read_error(io::Error::other(
            "this is a folder, not a script file",
        )));
    }
    let bytes = fs::read(path).map_err(read_error)?;
    let text = script_text_from_bytes(bytes).map_err(read_error)?;
    parse_script_text(path, &text)
}

fn script_text_from_bytes(bytes: Vec<u8>) -> Result<String, io::Error> {
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the file is UTF-16 text; save it as UTF-8 (in PowerShell use `Out-File -Encoding utf8`)",
        ));
    }
    String::from_utf8(bytes).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "the file must be UTF-8 text; it has invalid UTF-8 at byte offset {}",
                error.utf8_error().valid_up_to()
            ),
        )
    })
}

/// The text of the `quit` the driver adds when a script does not end with one.
const END_OF_SCRIPT_QUIT_TEXT: &str = "quit (end of script)";

/// Queues the script's commands in order. A script whose last command is not `quit` gets one more
/// `quit`, so reaching the end of a script exits the same way `quit` does.
///
/// The added `quit` has no line and is marked `always`, so a failure that drops the rest of the
/// script still ends the run through it.
fn sourced_script_commands(source: &str, commands: Vec<ScriptCommand>) -> Vec<SourcedCommand> {
    let ends_with_quit = commands
        .last()
        .is_some_and(|last| last.command == DriverCommand::Quit {});
    let mut sourced: Vec<SourcedCommand> = commands
        .into_iter()
        .map(|script_command| SourcedCommand {
            source: source.to_owned(),
            line: Some(script_command.line),
            text: script_command.text,
            always: script_command.always,
            command: script_command.command,
        })
        .collect();
    if !ends_with_quit {
        sourced.push(SourcedCommand {
            source: source.to_owned(),
            line: None,
            text: END_OF_SCRIPT_QUIT_TEXT.to_owned(),
            always: true,
            command: DriverCommand::Quit {},
        });
    }
    sourced
}

/// Finds every check or target name in the script that nothing is registered under, in script
/// order. Entity `Name` lookups are not checked here: those entities do not exist yet.
fn unknown_name_errors(
    path: &Path,
    commands: &[ScriptCommand],
    checks: &DriverChecks,
    targets: &DriverTargets,
) -> Vec<ScriptFileError> {
    let registered_checks = checks.names();
    let registered_targets = targets.names();
    let mut problems = Vec::new();
    for script_command in commands {
        let names = script_command.command.referenced_names();
        let unknown = [
            ("check", names.checks, &registered_checks),
            ("target", names.targets, &registered_targets),
        ];
        for (kind, used, registered) in unknown {
            for name in used.into_iter().filter(|name| !registered.contains(name)) {
                problems.push(ScriptFileError::UnknownName {
                    path: path.to_path_buf(),
                    line: script_command.line,
                    kind,
                    name,
                    registered: registered.clone(),
                });
            }
        }
    }
    problems
}

/// Startup system: loads the launch script, if one is named, and queues its commands.
///
/// The `--drive-script` process argument overrides the path set on the plugin. A script that does
/// not end with `quit` gets one, so the run ends after its last command. On any error nothing is
/// queued, every error is recorded in [`DriverStatus::errors`], and the app exits with
/// [`SCRIPT_NOT_RUN_EXIT_CODE`]. A check or target name that nothing is registered under is such
/// an error. A loaded script also starts blocking real input. When the run does not start, the
/// `--drive-report` file is written with the verdict `not_run`.
#[expect(
    clippy::too_many_arguments,
    reason = "a Bevy system takes one parameter per resource it reads"
)]
pub fn load_script_file(
    settings: Res<DriverSettings>,
    mut queue: ResMut<DriverQueue>,
    mut status: ResMut<DriverStatus>,
    mut blocking: ResMut<RealInputBlocking>,
    mut exits: MessageWriter<AppExit>,
    checks: Res<DriverChecks>,
    targets: Res<DriverTargets>,
    mut ecs: Commands,
) {
    let flag_problems = flag_value_problems(std::env::args().skip(1));
    if !flag_problems.is_empty() {
        let path = script_path_from_arguments(std::env::args().skip(1))
            .ok()
            .flatten()
            .or_else(|| settings.script_path.clone());
        fail_script_run(
            &flag_problems,
            None,
            path.as_deref(),
            &mut status,
            &mut exits,
            &mut ecs,
        );
        return;
    }
    let from_arguments = match script_path_from_arguments(std::env::args().skip(1)) {
        Ok(path) => path,
        Err(problem) => {
            let messages = [problem.to_string()];
            fail_script_run(&messages, None, None, &mut status, &mut exits, &mut ecs);
            return;
        }
    };
    let Some(path) = from_arguments.or_else(|| settings.script_path.clone()) else {
        return;
    };
    let commands = match load_script_commands(&path) {
        Ok(commands) => commands,
        Err(problem) => {
            let messages = [problem.to_string()];
            fail_script_run(
                &messages,
                problem.line(),
                Some(&path),
                &mut status,
                &mut exits,
                &mut ecs,
            );
            return;
        }
    };
    let problems = unknown_name_errors(&path, &commands, &checks, &targets);
    if !problems.is_empty() {
        let messages: Vec<String> = problems.iter().map(ToString::to_string).collect();
        fail_script_run(
            &messages,
            problems[0].line(),
            Some(&path),
            &mut status,
            &mut exits,
            &mut ecs,
        );
        return;
    }
    let source = path.display().to_string();
    console::print_line(&console::header(
        &console::file_name(&source),
        commands.len(),
    ));
    queue.enqueue_sourced_commands(sourced_script_commands(&source, commands));
    blocking.block_for_first_command();
    status.script_loaded = Some(source);
}

/// Ends the run before any command: prints and records every problem message, writes the
/// `not_run` report (naming `first_line`, the script line of the first problem, when it has one),
/// and exits with [`SCRIPT_NOT_RUN_EXIT_CODE`].
fn fail_script_run(
    problems: &[String],
    first_line: Option<usize>,
    path: Option<&Path>,
    status: &mut DriverStatus,
    exits: &mut MessageWriter<AppExit>,
    commands: &mut Commands,
) {
    for problem in problems {
        console::print_line(&console::problem_line(problem));
    }
    if let Some(first) = problems.first() {
        queue_run_report(
            commands,
            RunEnd::NotRun {
                script: path.map(|path| path.display().to_string()),
                line: first_line,
                message: first.clone(),
            },
        );
    }
    let file_name = path.map(|path| console::file_name(&path.display().to_string()));
    console::print_line(&console::not_run_verdict(file_name.as_deref()));
    for problem in problems {
        status.record_error(format!(
            "{problem} (exiting with code {SCRIPT_NOT_RUN_EXIT_CODE})"
        ));
    }
    status.driver_exit_written = true;
    exits.write(AppExit::from_code(SCRIPT_NOT_RUN_EXIT_CODE));
}

/// Startup system: logs the listening address and whether a script was loaded.
pub fn log_driver_startup(settings: Res<DriverSettings>, status: Res<DriverStatus>) {
    info!("{}", startup_line(&settings, &status, false));
}

/// The startup system the plugin adds: also says when the run has no remote-control port.
pub(crate) fn log_driver_startup_with_remote(
    settings: Res<DriverSettings>,
    status: Res<DriverStatus>,
    without_remote: Option<Res<DriverWithoutRemote>>,
) {
    info!(
        "{}",
        startup_line(&settings, &status, without_remote.is_some())
    );
}

fn startup_line(settings: &DriverSettings, status: &DriverStatus, without_remote: bool) -> String {
    let listening = if without_remote {
        "without a remote-control port (--drive-port off)".to_owned()
    } else {
        settings.port.map_or_else(
            || "using the game's own RemotePlugin".to_owned(),
            |port| format!("listening on 127.0.0.1:{port}"),
        )
    };
    let script = status.script_loaded.as_deref().map_or_else(
        || "no script loaded".to_owned(),
        |path| format!("script loaded: {path}"),
    );
    format!("input driver {listening}, {script}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn run_loader_with_plugin_script(script_path: PathBuf) -> World {
        let mut world = World::new();
        world.insert_resource(DriverSettings {
            port: None,
            script_path: Some(script_path),
            update_window_cursor_position: false,
            off_screen_for_scripts: false,
            allow_failed_pipelines: false,
        });
        world.init_resource::<DriverQueue>();
        world.init_resource::<DriverStatus>();
        world.init_resource::<DriverChecks>();
        world.init_resource::<DriverTargets>();
        world.init_resource::<RealInputBlocking>();
        world.init_resource::<Messages<AppExit>>();
        world
            .run_system_cached(load_script_file)
            .expect("loader system should run");
        world
    }

    fn written_exits(world: &World) -> Vec<AppExit> {
        let messages = world.resource::<Messages<AppExit>>();
        messages.get_cursor().read(messages).cloned().collect()
    }

    #[test]
    fn missing_script_file_exits_with_the_script_not_run_code() {
        let world = run_loader_with_plugin_script(PathBuf::from("no_such_directory/missing.jsonl"));
        assert_eq!(
            written_exits(&world),
            vec![AppExit::from_code(SCRIPT_NOT_RUN_EXIT_CODE)]
        );
        let status = world.resource::<DriverStatus>();
        assert!(status.script_loaded.is_none());
        assert!(
            status
                .errors
                .iter()
                .any(|message| message.contains("cannot read file")),
            "{:?}",
            status.errors
        );
        assert_eq!(world.resource::<DriverQueue>().step_count(), 0);
    }

    #[test]
    fn script_with_a_bad_line_exits_with_the_script_not_run_code() {
        let script_path = std::env::temp_dir().join(format!(
            "bevy_input_driver_bad_line_{}.jsonl",
            std::process::id()
        ));
        fs::write(
            &script_path,
            "{\"command\":\"bogus\"}
",
        )
        .expect("temp script should write");
        let world = run_loader_with_plugin_script(script_path.clone());
        let _ = fs::remove_file(&script_path);
        assert_eq!(
            written_exits(&world),
            vec![AppExit::from_code(SCRIPT_NOT_RUN_EXIT_CODE)]
        );
    }

    fn read_error_text(path: &Path) -> String {
        load_script_commands(path)
            .expect_err("the file should not load")
            .to_string()
    }

    #[test]
    fn utf16_script_file_says_to_save_it_as_utf8() {
        let script_path = std::env::temp_dir().join(format!(
            "bevy_input_driver_utf16_{}.drive",
            std::process::id()
        ));
        let mut bytes = vec![0xFF, 0xFE];
        for unit in "quit\n".encode_utf16() {
            bytes.extend(unit.to_le_bytes());
        }
        fs::write(&script_path, bytes).expect("temp script should write");
        let message = read_error_text(&script_path);
        let _ = fs::remove_file(&script_path);
        assert!(message.contains("cannot read file"), "{message}");
        assert!(message.contains("UTF-16"), "{message}");
        assert!(message.contains("save it as UTF-8"), "{message}");
    }

    #[test]
    fn invalid_utf8_script_file_gives_the_byte_offset() {
        let message = script_text_from_bytes(vec![b'a', b'b', 0xC3, 0x28])
            .expect_err("invalid UTF-8 should fail")
            .to_string();
        assert!(message.contains("must be UTF-8 text"), "{message}");
        assert!(message.contains("byte offset 2"), "{message}");
    }

    #[test]
    fn directory_script_path_says_it_is_a_folder() {
        let message = read_error_text(&std::env::temp_dir());
        assert!(message.contains("cannot read file"), "{message}");
        assert!(message.contains("folder, not a script file"), "{message}");
    }

    fn returns_five() -> u32 {
        5
    }

    fn script_command(line: usize, command: DriverCommand) -> ScriptCommand {
        ScriptCommand {
            line,
            text: command.name().to_owned(),
            always: false,
            command,
        }
    }

    #[test]
    fn a_script_without_a_final_quit_gets_one() {
        let commands = vec![script_command(3, DriverCommand::WaitFrames { frames: 1 })];
        let sourced = sourced_script_commands("t.drive", commands);
        assert_eq!(sourced.len(), 2);
        assert_eq!(sourced[0].line, Some(3));
        assert_eq!(sourced[1].command, DriverCommand::Quit {});
        assert_eq!(sourced[1].line, None);
        assert_eq!(sourced[1].source, "t.drive");
        assert!(sourced[1].always);
    }

    #[test]
    fn a_script_ending_with_quit_gets_no_second_one() {
        let commands = vec![
            script_command(1, DriverCommand::WaitFrames { frames: 1 }),
            script_command(2, DriverCommand::Quit {}),
        ];
        assert_eq!(sourced_script_commands("t.drive", commands).len(), 2);
    }

    #[test]
    fn an_empty_script_is_just_the_quit() {
        let sourced = sourced_script_commands("t.drive", Vec::new());
        assert_eq!(sourced.len(), 1);
        assert_eq!(sourced[0].command, DriverCommand::Quit {});
    }

    #[test]
    fn a_loaded_script_without_quit_queues_the_added_quit() {
        let script_path = std::env::temp_dir().join(format!(
            "bevy_input_driver_no_quit_{}.drive",
            std::process::id()
        ));
        fs::write(&script_path, "wait_frames 1\n").expect("temp script should write");
        let mut world = run_loader_with_plugin_script(script_path.clone());
        let _ = fs::remove_file(&script_path);
        assert!(written_exits(&world).is_empty());
        let skipped = world.resource_mut::<DriverQueue>().stop_after_failure(true);
        assert_eq!(skipped.len(), 1);
    }

    #[test]
    fn every_unknown_check_and_target_name_is_reported_with_its_line() {
        let mut world = World::new();
        crate::checks::register_driver_check_in_world(&mut world, "five".to_owned(), returns_five);
        world.init_resource::<DriverTargets>();
        let text = "{\"command\":\"expect\",\"check\":\"five\"}\n\
                    {\"command\":\"expect\",\"check\":\"fiv\"}\n\
                    {\"command\":\"click\",\"at\":{\"target\":\"cell\",\"column\":3}}\n\
                    {\"command\":\"log\",\"text\":\"hp {five} {nope}\"}\n";
        let path = Path::new("t.jsonl");
        let commands = parse_script_text(path, text).expect("script should parse");
        let problems = unknown_name_errors(
            path,
            &commands,
            world.resource::<DriverChecks>(),
            world.resource::<DriverTargets>(),
        );
        let messages: Vec<String> = problems.iter().map(ToString::to_string).collect();
        assert_eq!(
            messages,
            vec![
                "script t.jsonl line 2: unknown check \"fiv\"; did you mean \"five\"?".to_owned(),
                "script t.jsonl line 3: unknown target \"cell\"; no targets are registered"
                    .to_owned(),
                "script t.jsonl line 4: unknown check \"nope\"; registered checks: five".to_owned(),
            ]
        );
    }

    #[test]
    fn a_script_with_unknown_names_exits_with_the_script_not_run_code_before_anything_runs() {
        let script_path = std::env::temp_dir().join(format!(
            "bevy_input_driver_unknown_names_{}.jsonl",
            std::process::id()
        ));
        fs::write(
            &script_path,
            "{\"command\":\"expect\",\"check\":\"nope\"}\n\
             {\"command\":\"click\",\"at\":{\"target\":\"cell\"}}\n",
        )
        .expect("temp script should write");
        let world = run_loader_with_plugin_script(script_path.clone());
        let _ = fs::remove_file(&script_path);
        assert_eq!(
            written_exits(&world),
            vec![AppExit::from_code(SCRIPT_NOT_RUN_EXIT_CODE)]
        );
        let status = world.resource::<DriverStatus>();
        assert!(status.script_loaded.is_none());
        assert_eq!(status.errors.len(), 2, "{:?}", status.errors);
        assert!(status.errors[0].contains("line 1"), "{:?}", status.errors);
        assert!(status.errors[1].contains("line 2"), "{:?}", status.errors);
        assert_eq!(world.resource::<DriverQueue>().step_count(), 0);
    }

    #[test]
    fn script_not_run_code_differs_from_the_failed_check_code() {
        assert_ne!(
            AppExit::from_code(SCRIPT_NOT_RUN_EXIT_CODE),
            AppExit::error()
        );
        assert!(AppExit::from_code(SCRIPT_NOT_RUN_EXIT_CODE).is_error());
    }

    #[test]
    fn skips_comments_and_blank_lines() {
        let text =
            "// header\n\n# note\n{\"command\":\"quit\"}\n   \n{\"command\":\"release_all\"}\n";
        let commands = parse_script_text(Path::new("t.jsonl"), text).expect("script should parse");
        assert_eq!(
            commands
                .iter()
                .map(|script_command| (script_command.line, script_command.command.clone()))
                .collect::<Vec<_>>(),
            vec![
                (4, DriverCommand::Quit {}),
                (6, DriverCommand::ReleaseAll {})
            ]
        );
        assert_eq!(commands[0].text, "{\"command\":\"quit\"}");
    }

    #[test]
    fn a_leading_byte_order_mark_is_ignored_in_both_formats() {
        let text = parse_script_text(Path::new("t.drive"), "\u{feff}quit\n").expect("drive");
        assert_eq!(text[0].command, DriverCommand::Quit {});
        let json = parse_script_text(Path::new("t.jsonl"), "\u{feff}{\"command\":\"quit\"}\n")
            .expect("jsonl");
        assert_eq!(json[0].command, DriverCommand::Quit {});
    }

    #[test]
    fn jsonl_comment_lines_are_skipped_and_line_numbers_stay_right() {
        let text = "# first\n  // second\n{\"command\":\"quit\"}\n";
        let commands = parse_script_text(Path::new("t.jsonl"), text).expect("comments skip");
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].line, 3);
    }

    #[test]
    fn a_trailing_comment_in_jsonl_gets_a_plain_message() {
        let message = parse_script_text(
            Path::new("t.jsonl"),
            "# note\n{\"command\":\"quit\"}  # done\n",
        )
        .expect_err("trailing comment should fail")
        .to_string();
        assert_eq!(
            message,
            "script t.jsonl line 2: a comment must be on its own line in a JSON Lines file; \
             move \"# done\" to the line above"
        );
        let message = parse_script_text(Path::new("t.jsonl"), "{\"command\":\"quit\"} // done\n")
            .expect_err("trailing comment should fail")
            .to_string();
        assert_eq!(
            message,
            "script t.jsonl line 1: a comment must be on its own line in a JSON Lines file; \
             move \"// done\" to the line above"
        );
        let message = parse_script_text(
            Path::new("t.jsonl"),
            "{\"command\":\"no_such_command\"} // done\n",
        )
        .expect_err("unknown command should fail")
        .to_string();
        assert!(message.contains("no_such_command"), "{message}");
        assert!(
            message.ends_with(
                "; also, a comment must be on its own line in a JSON Lines file; \
                 move \"// done\" to the line above"
            ),
            "{message}"
        );
    }

    #[test]
    fn jsonl_errors_show_invisible_characters() {
        let text = "\u{feff}\u{feff}{\"command\":\"quit\"}\n";
        let message = parse_script_text(Path::new("t.jsonl"), text)
            .expect_err("second byte order mark should fail")
            .to_string();
        assert!(message.contains("\\u{feff}"), "{message}");
        assert!(message.contains("invisible character"), "{message}");
        let message = parse_script_text(Path::new("t.jsonl"), "{\"command\":\u{feff}\"quit\"}\n")
            .expect_err("mid-line byte order mark should fail")
            .to_string();
        assert!(message.contains("\\u{feff}"), "{message}");
    }

    #[test]
    fn a_plain_invalid_jsonl_line_keeps_serdes_message() {
        let message = parse_script_text(Path::new("t.jsonl"), "{\"command\":\n")
            .expect_err("bad json should fail")
            .to_string();
        assert!(message.starts_with("script t.jsonl line 1: "), "{message}");
        assert!(message.contains("EOF while parsing"), "{message}");
        assert!(!message.contains("comment"), "{message}");
        let message = parse_script_text(Path::new("t.jsonl"), "{\"command\":\t\n")
            .expect_err("bad json with a tab should fail")
            .to_string();
        assert!(!message.contains("invisible"), "{message}");
    }

    #[test]
    fn drive_files_use_the_text_format_and_keep_lines_and_text() {
        let text = "# header\n\nkey_tap Space hold_frames=2   # tap\r\n  quit\n";
        let commands =
            parse_script_text(Path::new("t.drive"), text).expect("text script should parse");
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].line, 3);
        assert_eq!(commands[0].text, "key_tap Space hold_frames=2");
        assert_eq!(commands[1].line, 4);
        assert_eq!(commands[1].text, "quit");
        assert_eq!(commands[1].command, DriverCommand::Quit {});
    }

    #[test]
    fn drive_files_do_not_accept_slash_comments_and_jsonl_files_do_not_accept_text() {
        assert!(parse_script_text(Path::new("t.drive"), "// note\n").is_err());
        assert!(parse_script_text(Path::new("t.jsonl"), "quit\n").is_err());
        assert!(parse_script_text(Path::new("t.DRIVE"), "quit\n").is_ok());
    }

    #[test]
    fn text_errors_name_file_line_and_column() {
        let text = "quit\nkey_tapp Space\n";
        let message = parse_script_text(Path::new("tests/menu.drive"), text)
            .expect_err("bad line should fail")
            .to_string();
        assert_eq!(
            message,
            "script tests/menu.drive line 2 column 1: unknown command \"key_tapp\"; did you mean \
             \"key_tap\"?"
        );
    }

    #[test]
    fn an_unknown_key_suggests_a_name_in_both_formats() {
        let text = "quit\nquit\nquit\nkey_tap I\n";
        let message = parse_script_text(Path::new("t.drive"), text)
            .expect_err("unknown key should fail")
            .to_string();
        assert_eq!(
            message,
            "script t.drive line 4 column 9: unknown key \"I\"; did you mean \"KeyI\"?"
        );
        let text = "{\"command\":\"quit\"}\n{\"command\":\"key_tap\",\"key\":\"I\"}\n";
        let message = parse_script_text(Path::new("t.jsonl"), text)
            .expect_err("unknown key should fail")
            .to_string();
        assert_eq!(
            message,
            "script t.jsonl line 2: key_tap field \"key\": unknown key \"I\"; did you mean \
             \"KeyI\"?"
        );
    }

    #[test]
    fn a_whole_line_text_error_omits_the_column() {
        let error = ScriptFileError::TextLine {
            path: PathBuf::from("a.drive"),
            line: 5,
            source: TextParseError {
                column: None,
                message: "bad".to_owned(),
            },
        };
        assert_eq!(error.to_string(), "script a.drive line 5: bad");
    }

    #[test]
    fn a_drive_script_with_a_bad_line_exits_with_the_script_not_run_code() {
        let script_path = std::env::temp_dir().join(format!(
            "bevy_input_driver_bad_line_{}.drive",
            std::process::id()
        ));
        fs::write(&script_path, "quit\nbogus\n").expect("temp script should write");
        let world = run_loader_with_plugin_script(script_path.clone());
        let _ = fs::remove_file(&script_path);
        assert_eq!(
            written_exits(&world),
            vec![AppExit::from_code(SCRIPT_NOT_RUN_EXIT_CODE)]
        );
        assert_eq!(world.resource::<DriverQueue>().step_count(), 0);
    }

    #[test]
    fn always_lines_keep_their_mark_and_original_text_in_both_formats() {
        let text = parse_script_text(Path::new("t.drive"), "always quit\nquit\n").expect("drive");
        assert!(text[0].always);
        assert!(!text[1].always);
        assert_eq!(text[0].text, "always quit");
        let json = parse_script_text(
            Path::new("t.jsonl"),
            "{\"command\":\"quit\",\"always\":true}\n{\"command\":\"quit\"}\n",
        )
        .expect("jsonl");
        assert!(json[0].always);
        assert!(!json[1].always);
        assert_eq!(json[0].text, "{\"command\":\"quit\",\"always\":true}");
        assert!(parse_script_text(Path::new("t.drive"), "always always quit\n").is_err());
        assert!(parse_script_text(Path::new("t.drive"), "always\n").is_err());
    }

    #[test]
    fn a_loaded_script_queues_commands_that_remember_their_line() {
        let script_path = std::env::temp_dir().join(format!(
            "bevy_input_driver_origin_{}.drive",
            std::process::id()
        ));
        fs::write(&script_path, "# note\nwait_frames 1\nalways quit\n")
            .expect("temp script should write");
        let mut world = run_loader_with_plugin_script(script_path.clone());
        let _ = fs::remove_file(&script_path);
        let skipped = world
            .resource_mut::<DriverQueue>()
            .stop_after_failure(false);
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].id, 1);
        assert_eq!(skipped[0].line, Some(2));
        assert_eq!(skipped[0].text, "wait_frames 1");
        assert_eq!(skipped[0].source, script_path.display().to_string());
    }

    #[test]
    fn errors_name_file_and_line() {
        let text = "// c\n{\"command\":\"quit\"}\n{\"command\":\"bogus\"}\n";
        let message = parse_script_text(Path::new("t.jsonl"), text)
            .expect_err("bad line should fail")
            .to_string();
        assert!(message.contains("t.jsonl"), "{message}");
        assert!(message.contains("line 3"), "{message}");
        assert!(message.contains("bogus"), "{message}");
    }

    #[test]
    fn finds_script_argument_in_both_forms() {
        assert_eq!(
            script_path_from_arguments(arguments(&["--input-script", "a.jsonl"]))
                .expect("flag with value"),
            Some(PathBuf::from("a.jsonl"))
        );
        assert_eq!(
            script_path_from_arguments(arguments(&["--input-script=b.jsonl"]))
                .expect("flag with equals"),
            Some(PathBuf::from("b.jsonl"))
        );
        assert_eq!(
            script_path_from_arguments(arguments(&["--other"])).expect("no flag"),
            None
        );
        assert!(script_path_from_arguments(arguments(&["--input-script"])).is_err());
    }

    #[test]
    fn finds_drive_script_argument_in_both_forms() {
        assert_eq!(
            script_path_from_arguments(arguments(&["--drive-script", "a.jsonl"]))
                .expect("flag with value"),
            Some(PathBuf::from("a.jsonl"))
        );
        assert_eq!(
            script_path_from_arguments(arguments(&["--drive-script=b.jsonl"]))
                .expect("flag with equals"),
            Some(PathBuf::from("b.jsonl"))
        );
        assert!(script_path_from_arguments(arguments(&["--drive-script"])).is_err());
    }
}
