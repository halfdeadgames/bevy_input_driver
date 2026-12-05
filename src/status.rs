//! Observable driver state, served by `drive/status`.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use bevy::{
    input::{keyboard::KeyCode, mouse::MouseButton, touch::TouchPhase},
    log::{error, info},
    math::Vec2,
    prelude::{Resource, World},
};
use serde::Serialize;
use serde_json::Value;

use crate::{
    checks::CheckResult,
    commands::FailureMode,
    console,
    remote_call::{RemoteCallError, failure_message},
    render_readiness::{FailedPipeline, RenderReadiness},
    report::RunCounts,
    steps::{CommandOrigin, DriverQueue},
};

/// How many results `drive/status` keeps.
pub(crate) const MAXIMUM_RECORDED_RESULTS: usize = 200;
const CLEARED_MESSAGE: &str = "dropped by drive/clear";
const MAXIMUM_RECORDED_ERRORS: usize = 50;
const MAXIMUM_RECORDED_STATE_OPERATIONS: usize = 50;
const MAXIMUM_RECORDED_CHECKS: usize = 50;
const MAXIMUM_RECORDED_LOG_ENTRIES: usize = 50;

const MAXIMUM_RECORDED_SCREENSHOTS: usize = 50;

/// A screenshot the driver saved.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SavedScreenshot {
    /// Where the file was written, as given in the command.
    pub path: String,
    /// Width and height of the saved file in pixels.
    pub image_size: [u32; 2],
    /// The region kept as `[x, y, width, height]` in logical pixels, after padding and clipping to
    /// the window. Null for a full-window screenshot.
    pub region: Option<[f32; 4]>,
    /// True when padding or the node reached outside the window and the region was cut to fit.
    /// Always false for a full-window screenshot.
    pub clipped: bool,
}

/// One note written by a `log` command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogEntry {
    /// The id of the `log` command, as in [`CommandResult::id`].
    pub id: u64,
    /// The script path as given on the command line, or `drive/send`.
    pub source: String,
    /// One-based line in the script file, or none for `drive/send`.
    pub line: Option<usize>,
    /// The note with every `{check}` replaced by the value that check returned.
    pub text: String,
}

/// A finger the driver put down and has not lifted.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct HeldTouch {
    /// Finger identifier.
    pub id: u64,
    /// Last logical position, used when the touch is canceled.
    pub position: [f32; 2],
}

/// The wait the executor is serving, so a reader can tell a long wait from a stuck one.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ActiveWait {
    /// The waiting command: `wait_until`, `wait_seconds`, `wait_until_drawn`, `wait_frames`, or
    /// `quit` (which waits for pending screenshots).
    pub command: String,
    /// The command as written, when the driver knows where it came from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// `wait_until` only: the name of the check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    /// `wait_until` only: the check and what it must return, such as `GameState == Playing`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wanted: Option<String>,
    /// Seconds until the deadline, or 0 once it has passed. Absent for `wait_frames`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seconds_left: Option<f32>,
    /// `wait_frames` only: frames still to skip.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frames_left: Option<u32>,
    /// `wait_until` only: the latest value that did not satisfy the comparison.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_value: Option<Value>,
    /// `wait_until` only: the latest error, when the last evaluation failed instead of returning
    /// a value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// What the driver has done and what it is still doing.
#[derive(Resource, Debug, Default, Serialize)]
pub struct DriverStatus {
    /// Frames the executor has run.
    pub frame_count: u64,
    /// The game's process id. 0 until the first frame has run, so poll again. A launcher compares
    /// it with the pid of the process it started, to tell its own game from another one on the
    /// same port.
    pub pid: u32,
    /// Steps still waiting in the queue.
    pub queue_length: usize,
    /// The wait that holds the queue back, or null when nothing waits. Refreshed whenever
    /// `drive/status` is read.
    pub waiting: Option<ActiveWait>,
    /// True when the queue is empty, no wait is active, and no screenshot is pending.
    pub idle: bool,
    /// Driver cursor in logical pixels, once it has moved.
    pub cursor_position: Option<[f32; 2]>,
    /// Keys the driver pressed and has not released.
    pub held_keys: Vec<KeyCode>,
    /// Mouse buttons the driver pressed and has not released.
    pub held_buttons: Vec<MouseButton>,
    /// Fingers the driver started and has not ended or canceled.
    pub held_touches: Vec<HeldTouch>,
    /// The path of a file the driver hovered over the window, with no drop or cancel since, or
    /// null.
    pub hovered_file: Option<String>,
    /// True after an injected `ime_enable`, until `ime_disable` or a release.
    pub ime_enabled: bool,
    /// The focus value the driver last injected with `focus` and has not released yet, or null.
    /// A release writes a focus message only when the window's real focus differs from this
    /// value. `Window::focused` itself is never changed.
    pub injected_focus: Option<bool>,
    /// True after a non-empty preedit, until a commit, a disable, an empty preedit, or a release.
    #[serde(skip)]
    pub(crate) ime_preedit_open: bool,
    /// Screenshot paths requested but not yet written.
    pub pending_screenshots: Vec<String>,
    /// The latest 50 saved screenshots, full and cropped, oldest first. Older entries are dropped
    /// here; `screenshots_saved_count` counts every one.
    pub screenshots_saved: Vec<SavedScreenshot>,
    /// How many screenshots were saved in this run, including those dropped from
    /// `screenshots_saved`.
    pub screenshots_saved_count: u64,
    /// The most recent 50 errors.
    pub errors: Vec<String>,
    /// Path of the launch script that was loaded, if any.
    pub script_loaded: Option<String>,
    /// The seed in `DriverSeed`, if one is set.
    pub seed: Option<u64>,
    /// Whether `Time<Virtual>` is paused. Refreshed once per frame.
    pub paused: bool,
    /// Relative speed of `Time<Virtual>`. Refreshed once per frame, so it reads 0 until the
    /// first frame has finished.
    pub speed: f32,
    /// Milliseconds every frame advances by under `time_fixed_step`, or none under real time.
    pub fixed_step_milliseconds: Option<f64>,
    /// Seconds elapsed on `Time<Virtual>`. Refreshed once per frame.
    pub virtual_elapsed_seconds: f64,
    /// The most recent 50 finished `save_state` and `load_state` operations.
    pub state_operations: Vec<String>,
    /// True once the render pipelines in use have compiled and stayed steady for 3 frames,
    /// the condition `wait_until_drawn` waits for unless it gives another `settle_frames`. Refreshed once per frame; always false
    /// without a renderer.
    pub render_ready: bool,
    /// Render pipelines still queued or compiling. Refreshed once per frame.
    pub pipelines_pending: usize,
    /// Render pipelines whose shaders failed to compile and will not be retried, with the
    /// pipeline label, shader asset paths, and Bevy's error text. Refreshed once per frame; empty
    /// without a renderer.
    pub failed_pipelines: Vec<FailedPipeline>,
    /// Runs of Bevy's `Render` schedule so far, wrapping at `u32::MAX`, or none without a
    /// renderer. Refreshed once per frame. It usually runs 1 or 2 behind `frame_count`, because a
    /// frame is drawn while the next one runs. It counts render runs, not frames shown on screen,
    /// so it keeps rising in a minimized window on Windows; read `window_minimized` for that.
    pub render_frame_count: Option<u32>,
    /// The primary window's size in physical pixels, or none without a primary window.
    /// Refreshed once per frame.
    pub window_size: Option<[u32; 2]>,
    /// True when `window_os_minimized` is true or the primary window's size is 0 by 0. Windows
    /// reports a minimized window as 0 by 0; other platforms may keep the size. Refreshed once
    /// per frame.
    pub window_minimized: bool,
    /// What winit says about the primary window: true when minimized, false when not, or none
    /// when it cannot tell (Wayland, iOS, Android, the web, a game without winit, or no primary
    /// window). Refreshed once per frame.
    pub window_os_minimized: Option<bool>,
    /// What winit says about operating system keyboard focus on the primary window: true when
    /// focused, false when not, or none without a primary window or a winit window (tests and
    /// headless apps). While real input is blocked, the driver empties the keyboard and pointer
    /// queues only in frames where this is true, or in every frame where it is none. Unlike
    /// `Window::focused`, an injected `focus` command does not change it. Refreshed once per
    /// frame.
    pub window_os_focused: Option<bool>,
    /// True while real keyboard and pointer input is blocked. Starts when a launch script loads
    /// or the first live command arrives, and ends with a `real_input` command.
    pub real_input_blocked: bool,
    /// The most recent 50 `expect` results, oldest first.
    pub checks: Vec<CheckResult>,
    /// The latest 50 notes written by `log` commands, oldest first. Reading a check for a note
    /// adds nothing to `checks` and never counts in `checks_failed`. Like `state_operations`,
    /// `drive/clear` leaves it alone.
    pub notes: Vec<LogEntry>,
    /// Failed `expect` commands over the whole process. Never capped, and `drive/clear` does not
    /// reset it, because a `quit` turns any failure into exit code 1.
    pub checks_failed: u64,
    /// Commands that named a target the game could not turn into a position, so their input was
    /// not sent. Never capped, and `drive/clear` does not reset it, because a `quit` turns any
    /// failure into exit code 1.
    pub targets_failed: u64,
    /// `remote` commands that failed: unknown or watching method, a method that could not run, or
    /// a method that returned an error. Never capped, and `drive/clear` does not reset it, because
    /// a `quit` turns any failure into exit code 1.
    pub remote_calls_failed: u64,
    /// `wait_until_drawn` commands that timed out, ran in an app with no renderer, or ended with
    /// a pipeline that failed to compile. Never capped, and `drive/clear` does not reset
    /// it, because a `quit` turns any failure into exit code 1.
    pub drawn_waits_failed: u64,
    /// `log` commands that failed because a placeholder named a check nobody registered. Never
    /// capped, and `drive/clear` does not reset it, because a `quit` turns any failure into exit
    /// code 1.
    pub logs_failed: u64,
    /// `read` commands that failed because the check name is not registered. Never capped, and
    /// `drive/clear` does not reset it, because a `quit` turns any failure into exit code 1.
    pub reads_failed: u64,
    /// `save_state` and `load_state` commands that failed: no hooks registered, the hook could
    /// not run, or the hook returned an error such as a missing file. Never capped, and
    /// `drive/clear` does not reset it, because a `quit` turns any failure into exit code 1.
    pub state_operations_failed: u64,
    /// Requested screenshots that ended without a file: a write or crop error, a window that
    /// could not be read, a minimized window, or a capture still pending when `quit` gave up
    /// waiting. Never capped, and `drive/clear` does not reset it, because a `quit` turns any
    /// failure into exit code 1.
    pub screenshots_failed: u64,
    /// Input commands that were not delivered: no primary window to send events to, or an event
    /// the app could not take. Never capped, and `drive/clear` does not reset it, because a
    /// `quit` turns any failure into exit code 1.
    pub inputs_failed: u64,
    /// `clipboard_set` and `clipboard_restore` commands that failed: no clipboard plugin, or the
    /// clipboard could not be read or written. Never capped, and `drive/clear` does not reset it,
    /// because a `quit` turns any failure into exit code 1.
    pub clipboard_operations_failed: u64,
    /// Window commands (`resize`, `window_minimize`, `window_restore`) that failed: no single
    /// primary window, or a size above the limit. Never capped, and `drive/clear` does not reset
    /// it, because a `quit` turns any failure into exit code 1.
    pub window_operations_failed: u64,
    /// Time commands that failed: a missing time resource or a value the clock cannot take. Never
    /// capped, and `drive/clear` does not reset it, because a `quit` turns any failure into exit
    /// code 1.
    pub time_operations_failed: u64,
    /// `drive/clear` calls that dropped commands from a launch script. Each call counts once, so
    /// the run ends with exit code 1 instead of hanging or passing with lines never run. Never
    /// capped, and `drive/clear` does not reset it, because a `quit` turns any failure into exit
    /// code 1.
    pub script_clears_failed: u64,
    /// The latest 200 command results, oldest first. A `screenshot` result carries a `value` of
    /// `{"path", "region", "clipped"}`; see [`crate::screenshot::screenshot_result_value`]. `drive/clear` adds a `skipped` result, with
    /// the message `dropped by drive/clear`, for each command it drops and for the one that was
    /// running.
    pub results: Vec<CommandResult>,
    /// Commands dropped unrun because an earlier command failed while the failure mode was
    /// `stop`. Never capped, and `drive/clear` does not reset it. Commands dropped by
    /// `drive/clear` itself are not counted here.
    pub commands_skipped: u64,
    /// What a failure does, set by `on_failure`.
    #[serde(skip)]
    pub(crate) failure_mode: FailureMode,
    /// The primary window's logical size as of the last frame, for the `screenshot` result value.
    #[serde(skip)]
    pub(crate) window_logical_size: Option<[f32; 2]>,
    #[serde(skip)]
    pub(crate) active_command: Option<ActiveCommand>,
    /// The progress file the game writes when a script command starts; set at startup when
    /// `--drive-report` is given.
    #[serde(skip)]
    pub(crate) progress_path: Option<std::path::PathBuf>,
    /// True once a progress file problem was printed, so it prints once per run.
    #[serde(skip)]
    pub(crate) progress_problem_printed: bool,
    /// True while a progress file this run wrote exists, so only that file is ever deleted.
    #[serde(skip)]
    pub(crate) progress_written: bool,
    #[serde(skip)]
    pub(crate) stop_request: Option<StopRequest>,
    /// True once the driver itself wrote an `AppExit`, so a later exit is the driver's own.
    #[serde(skip)]
    pub(crate) driver_exit_written: bool,
    /// True once the run reached a `quit` step, which is the end of a script run.
    #[serde(skip)]
    pub(crate) quit_reached: bool,
    /// The script line of the first command that failed, for the final console verdict.
    #[serde(skip)]
    pub(crate) first_failed_script_line: Option<usize>,
    /// Every result ever pushed, counted at push time because `results` keeps only the latest
    /// 200. Read by the run report.
    #[serde(skip)]
    pub(crate) run_counts: RunCounts,
    /// The messages in `errors` that came from a screenshot that could not be saved.
    #[serde(skip)]
    pub(crate) screenshot_errors: Vec<String>,
}

/// How one command ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandOutcome {
    /// Every step ran and nothing failed.
    Ok,
    /// The command failed.
    Failed,
    /// The command was dropped before it finished: by an earlier failure while the failure mode
    /// is `stop`, or by `drive/clear`, which also skips the command that was running.
    Skipped,
}

/// The outcome of one queued command, with where it came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandResult {
    /// The command's id, counting from 1.
    pub id: u64,
    /// The script path as given on the command line, or `drive/send`.
    pub source: String,
    /// One-based line in the script file, or none for `drive/send`.
    pub line: Option<usize>,
    /// The command as written.
    pub text: String,
    /// How the command ended.
    pub outcome: CommandOutcome,
    /// Why it failed or was skipped; none when it is ok, except that a `read` whose check
    /// returned an error is ok with no `value` and the reason here as `error: <problem>`.
    pub message: Option<String>,
    /// What the command produced, as JSON: the value a `read` read, the path and region of a
    /// `screenshot`, or the reply of a `remote` method. Absent for every other command, for a
    /// `remote` whose reply is `null`, and for a command that failed or whose check returned
    /// an error.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
}

#[derive(Debug)]
pub(crate) struct ActiveCommand {
    origin: Arc<CommandOrigin>,
    failed: bool,
    started: Instant,
    // Set by a running `read`, and carried into the command's result when it finishes ok.
    read_value: Option<Value>,
    read_message: Option<String>,
}

// Only wait commands report how long they took, in wall-clock time.
fn reported_duration(origin: &CommandOrigin, started: Instant) -> Option<Duration> {
    origin.is_wait.then(|| started.elapsed())
}

/// A failure that asks the executor to stop the queue.
#[derive(Debug)]
pub(crate) struct StopRequest {
    /// Where the failed command is, for the skipped commands' messages.
    pub(crate) location: String,
    /// True when the failed command came from a script, so the run should exit by itself.
    pub(crate) from_script: bool,
}

/// Logs an error and records it in [`DriverStatus`] from code that only has the world.
pub fn record_error_in_world(world: &mut World, message: String) {
    match world.get_resource_mut::<DriverStatus>() {
        Some(mut status) => status.record_error(message),
        None => error!("input driver: {message}"),
    }
}

/// Which counter a failed operation moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FailedOperation {
    Input,
    Clipboard,
    Window,
    Time,
}

/// Fails the running command from code that only has the world. Without a [`DriverStatus`], it
/// only logs.
pub(crate) fn note_operation_failure_in_world(
    world: &mut World,
    operation: FailedOperation,
    subject: &str,
    reason: &str,
) {
    match world.get_resource_mut::<DriverStatus>() {
        Some(mut status) => status.note_operation_failure(operation, subject, reason),
        None => error!("input driver: {subject}: {reason}"),
    }
}

impl DriverStatus {
    /// Counts a failed input, clipboard, window, or time command in its own counter and adds
    /// `subject: reason` to [`DriverStatus::errors`]. It fails the running command like a failed
    /// `expect`, but adds nothing to [`DriverStatus::checks`].
    ///
    /// With no command running, the failure is still counted and recorded, but there is no
    /// command to fail and nothing to stop.
    pub(crate) fn note_operation_failure(
        &mut self,
        operation: FailedOperation,
        subject: &str,
        reason: &str,
    ) {
        match operation {
            FailedOperation::Input => self.inputs_failed += 1,
            FailedOperation::Clipboard => self.clipboard_operations_failed += 1,
            FailedOperation::Window => self.window_operations_failed += 1,
            FailedOperation::Time => self.time_operations_failed += 1,
        }
        let error = self.note_command_failure(format!("{subject}: {reason}"), reason);
        self.record_error(error);
    }
}

impl DriverStatus {
    /// Records a finished `save_state` or `load_state`, dropping the oldest past 50.
    pub fn note_state_operation(&mut self, description: String) {
        self.state_operations.push(description);
        let excess = self
            .state_operations
            .len()
            .saturating_sub(MAXIMUM_RECORDED_STATE_OPERATIONS);
        self.state_operations.drain(..excess);
    }

    /// Counts a failed `save_state` or `load_state` in [`DriverStatus::state_operations_failed`]
    /// and adds `subject: reason` to [`DriverStatus::errors`], where `subject` is the command
    /// and its path. It fails the running command like a failed `expect`, but adds nothing to
    /// [`DriverStatus::checks`].
    ///
    /// With no command running, the failure is still counted and recorded in `errors` as
    /// `subject: reason`, but there is no command to fail and nothing to stop. This is the same
    /// as [`DriverStatus::note_target_failure`] and [`DriverStatus::note_remote_call_failure`].
    pub fn note_state_operation_failure(&mut self, subject: &str, reason: &str) {
        self.state_operations_failed += 1;
        let error = self.note_command_failure(format!("{subject}: {reason}"), reason);
        self.record_error(error);
    }
}

impl DriverStatus {
    /// Records an `expect` result, dropping the oldest past 50. A failure also counts in
    /// [`DriverStatus::checks_failed`] and is added to [`DriverStatus::errors`].
    ///
    /// While a queued command runs, the error starts with where the command came from, as in
    /// `scripts/menu.drive:14: expect player_hp >= 3: expected at least 3, got 2`.
    pub fn note_check_result(&mut self, result: CheckResult) {
        let error = (!result.passed).then(|| {
            let reason = result.message.as_deref().unwrap_or("failed");
            let plain = format!("expect {}: {reason}", result.check);
            self.note_failure_of_kind(plain, reason, true)
        });
        self.store_check_result(result, error);
    }

    /// Records a `wait_until` result like [`DriverStatus::note_check_result`], except that a
    /// failure adds its message to [`DriverStatus::errors`] as it is, because the message already
    /// starts with `wait_until` and names the check.
    pub fn note_wait_until_result(&mut self, result: CheckResult) {
        let error = (!result.passed).then(|| {
            let message = result
                .message
                .clone()
                .unwrap_or_else(|| format!("wait_until {}: failed", result.check));
            let reason = wait_until_reason(&message);
            self.note_command_failure(message.clone(), reason)
        });
        self.store_check_result(result, error);
    }

    fn store_check_result(&mut self, result: CheckResult, error: Option<String>) {
        if let Some(error) = error {
            self.checks_failed += 1;
            self.record_error(error);
        }
        self.checks.push(result);
        let excess = self.checks.len().saturating_sub(MAXIMUM_RECORDED_CHECKS);
        self.checks.drain(..excess);
    }
}

impl DriverStatus {
    /// Writes a note from the running `log` command to the log and to [`DriverStatus::log`],
    /// dropping the oldest past 50. The note is attributed to the current command; without one,
    /// to command 0 from `drive/send`.
    pub(crate) fn note_log(&mut self, text: String) {
        let (id, source, line) = self.active_command.as_ref().map_or_else(
            || (0, "drive/send".to_owned(), None),
            |active| {
                let origin = &active.origin;
                (origin.id, origin.source.clone(), origin.line)
            },
        );
        let location = line.map_or_else(
            || format!("command {id}"),
            |line_number| format!("{source}:{line_number}"),
        );
        info!("input driver log: {location}: {text}");
        self.notes.push(LogEntry {
            id,
            source,
            line,
            text,
        });
        let excess = self
            .notes
            .len()
            .saturating_sub(MAXIMUM_RECORDED_LOG_ENTRIES);
        self.notes.drain(..excess);
    }

    /// Fails the running `log` command with `reason` and adds the message to
    /// [`DriverStatus::errors`]. It counts in [`DriverStatus::logs_failed`]. It is not an
    /// `expect`, so nothing is added to [`DriverStatus::checks`] or counted in
    /// [`DriverStatus::checks_failed`].
    pub(crate) fn note_log_failure(&mut self, reason: &str) {
        self.logs_failed += 1;
        let error = self.note_command_failure(format!("log: {reason}"), reason);
        self.record_error(error);
    }

    /// Records what the running `read` command read: writes it to the log and keeps it for the
    /// command's entry in [`DriverStatus::results`]. `label` is the check as written, with its
    /// arguments. Nothing is added to [`DriverStatus::checks`] or counted in
    /// [`DriverStatus::checks_failed`].
    pub(crate) fn note_read(&mut self, label: &str, value: Value) {
        let location = self.read_location();
        info!("input driver read: {location}: {label} = {value}");
        if let Some(active) = self.active_command.as_mut() {
            active.read_value = Some(value);
        }
    }

    /// Records that the running `read` command's check exists but returned an error: the command
    /// stays ok, with no value and the problem as its `error: <problem>` message.
    pub(crate) fn note_read_error(&mut self, label: &str, problem: &str) {
        let location = self.read_location();
        info!("input driver read: {location}: {label} = error: {problem}");
        if let Some(active) = self.active_command.as_mut() {
            active.read_message = Some(format!("error: {problem}"));
        }
    }

    /// Fails the running `read` command with `reason` and adds the message to
    /// [`DriverStatus::errors`]. It counts in [`DriverStatus::reads_failed`]. It is not an
    /// `expect`, so nothing is added to [`DriverStatus::checks`] or counted in
    /// [`DriverStatus::checks_failed`].
    pub(crate) fn note_read_failure(&mut self, reason: &str) {
        self.reads_failed += 1;
        let error = self.note_failure_of_kind(format!("read: {reason}"), reason, true);
        self.record_error(error);
    }

    // The same origin text `log` uses; without a command, `drive/send` as command 0.
    fn read_location(&self) -> String {
        self.active_command
            .as_ref()
            .map_or_else(|| "command 0".to_owned(), |active| active.origin.location())
    }
}

impl DriverStatus {
    /// Counts a command whose target could not be resolved in [`DriverStatus::targets_failed`]
    /// and adds `message` to [`DriverStatus::errors`].
    pub fn note_target_failure(&mut self, message: String) {
        self.targets_failed += 1;
        let error = self.note_command_failure(message.clone(), reason_after_name(&message));
        self.record_error(error);
    }
}

impl DriverStatus {
    /// Counts a failed `remote` command in [`DriverStatus::remote_calls_failed`] and adds
    /// `remote <method>: <error>` to [`DriverStatus::errors`], with control characters escaped
    /// and cut to 1000 characters.
    pub fn note_remote_call_failure(&mut self, method: &str, error: &RemoteCallError) {
        self.remote_calls_failed += 1;
        let message = failure_message(method, error);
        let error = self.note_command_failure(message.clone(), reason_after_name(&message));
        self.record_error(error);
    }

    /// Counts a failed `wait_until_drawn` in [`DriverStatus::drawn_waits_failed`] and adds
    /// `message` to [`DriverStatus::errors`].
    pub(crate) fn note_drawn_wait_failure(&mut self, message: String) {
        self.drawn_waits_failed += 1;
        let error = self.note_command_failure(message.clone(), reason_after_name(&message));
        self.record_error(error);
    }
}

impl DriverStatus {
    /// Counts a `drive/clear` that dropped `dropped` commands of the launch script `source` in
    /// [`DriverStatus::script_clears_failed`] and adds
    /// `drive/clear dropped <dropped> commands of <source>` to [`DriverStatus::errors`].
    pub(crate) fn note_script_clear_failure(&mut self, dropped: usize, source: &str) {
        self.script_clears_failed += 1;
        let noun = if dropped == 1 { "command" } else { "commands" };
        self.record_error(format!("drive/clear dropped {dropped} {noun} of {source}"));
    }

    /// True when the command that is running now has already reported a failure.
    pub(crate) fn active_command_failed(&self) -> bool {
        self.active_command
            .as_ref()
            .is_some_and(|active| active.failed)
    }
}

// The part of `<name>: <reason>` after the first colon, for messages whose command is already
// named by the prefix.
fn reason_after_name(message: &str) -> &str {
    message
        .split_once(": ")
        .map_or(message, |(_, reason)| reason)
}

// A `wait_until` message reads `wait_until <check and comparison>: <reason>`. The comparison may
// hold a quoted value with a colon in it, so the split skips quoted text.
fn wait_until_reason(message: &str) -> &str {
    let mut in_string = false;
    let mut escaped = false;
    for (index, character) in message.char_indices() {
        if in_string {
            match character {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => in_string = false,
                _ => {}
            }
        } else if character == '"' {
            in_string = true;
        } else if message[index..].starts_with(": ") {
            return &message[index + 2..];
        }
    }
    message
}

impl DriverStatus {
    /// Starts attributing failures to the command with this origin.
    pub(crate) fn begin_command(&mut self, origin: Arc<CommandOrigin>) {
        self.write_progress_file(&origin);
        self.active_command = Some(ActiveCommand {
            origin,
            failed: false,
            started: Instant::now(),
            read_value: None,
            read_message: None,
        });
    }

    /// Writes the progress file for a script command that starts now, synchronously so a panic
    /// later in the frame leaves the right line. A command without a script line (sent over BRP)
    /// removes the file this run wrote, so a crash inside it is not blamed on an older script
    /// line. A problem prints one note per run and never changes the run.
    fn write_progress_file(&mut self, origin: &CommandOrigin) {
        let Some(path) = &self.progress_path else {
            return;
        };
        let outcome = match origin.line {
            Some(line) => crate::report::write_progress_file(path, origin, line).inspect(|()| {
                self.progress_written = true;
            }),
            None if self.progress_written => {
                self.progress_written = false;
                match std::fs::remove_file(path) {
                    Err(problem) if problem.kind() != std::io::ErrorKind::NotFound => {
                        Err(format!("cannot delete {}: {problem}", path.display()))
                    }
                    _ => Ok(()),
                }
            }
            None => Ok(()),
        };
        if let Err(problem) = outcome
            && !self.progress_problem_printed
        {
            self.progress_problem_printed = true;
            eprintln!("drive progress file problem: {problem}");
        }
    }

    /// Sets the value the running command carries into its result, as a `read` does. The
    /// `screenshot` command uses it to report its path and region.
    pub(crate) fn note_command_value(&mut self, value: Value) {
        if let Some(active) = self.active_command.as_mut() {
            active.read_value = Some(value);
        }
    }

    /// Ends the current command, recording it as ok unless a failure was reported against it.
    /// A `read` carries the value it read, or why it has none, into the result.
    pub(crate) fn finish_command(&mut self) {
        if let Some(active) = self.active_command.take()
            && !active.failed
        {
            let elapsed = reported_duration(&active.origin, active.started);
            self.push_result(
                &active.origin,
                CommandOutcome::Ok,
                active.read_message,
                active.read_value,
                elapsed,
            );
        }
    }

    /// Where the command that is running now came from, if one is running.
    pub(crate) fn active_origin(&self) -> Option<&CommandOrigin> {
        self.active_command
            .as_ref()
            .map(|active| active.origin.as_ref())
    }

    /// Records a `skipped` result with the message `dropped by drive/clear` for the running
    /// command, unless it already failed, and for every command in `queued`. Also forgets any
    /// pending request to stop the queue. These results do not count in
    /// [`DriverStatus::commands_skipped`].
    pub(crate) fn note_cleared_commands(&mut self, queued: &[Arc<CommandOrigin>]) {
        self.stop_request = None;
        let running = self.active_command.take();
        let running = running.filter(|active| !active.failed);
        let origins = running.iter().map(|active| &active.origin).chain(queued);
        for origin in origins {
            self.push_result(
                origin,
                CommandOutcome::Skipped,
                Some(CLEARED_MESSAGE.to_owned()),
                None,
                None,
            );
        }
    }

    /// Reports a failure against the current command and returns the error message to record.
    ///
    /// Without a current command, `plain` is the message, as before commands carried origins.
    /// With one, the message is `<location>: <text>: <reason>`. The first failure of a command
    /// also records its result and, while the failure mode is `stop`, asks the executor to drop
    /// the commands queued after it.
    fn note_command_failure(&mut self, plain: String, reason: &str) -> String {
        self.note_failure_of_kind(plain, reason, false)
    }

    // Like `note_command_failure`. `is_expect_or_read` marks a failed `expect` or `read`, which the
    // failure mode `continue_expects` lets the run survive.
    fn note_failure_of_kind(
        &mut self,
        plain: String,
        reason: &str,
        is_expect_or_read: bool,
    ) -> String {
        let Some(active) = self.active_command.as_mut() else {
            return plain;
        };
        let origin = Arc::clone(&active.origin);
        let message = format!("{}: {reason}", origin.prefix());
        if !active.failed {
            active.failed = true;
            let elapsed = reported_duration(&origin, active.started);
            self.first_failed_script_line = self.first_failed_script_line.or(origin.line);
            self.push_result(
                &origin,
                CommandOutcome::Failed,
                Some(reason.to_owned()),
                None,
                elapsed,
            );
            let stops = match self.failure_mode {
                FailureMode::Stop => true,
                FailureMode::ContinueExpects => !is_expect_or_read,
                FailureMode::Continue => false,
            };
            if stops && self.stop_request.is_none() {
                self.stop_request = Some(StopRequest {
                    location: origin.location(),
                    from_script: origin.line.is_some(),
                });
            }
        }
        message
    }

    /// Takes the pending request to stop the queue, and forgets the failed command.
    pub(crate) fn take_stop_request(&mut self) -> Option<StopRequest> {
        let request = self.stop_request.take()?;
        self.active_command = None;
        Some(request)
    }

    /// Records every command in `skipped` as skipped after the failure at `location`.
    pub(crate) fn note_skipped_commands(&mut self, skipped: &[Arc<CommandOrigin>], location: &str) {
        let message = format!("skipped after the failure at {location}");
        for origin in skipped {
            self.commands_skipped += 1;
            self.push_result(
                origin,
                CommandOutcome::Skipped,
                Some(message.clone()),
                None,
                None,
            );
        }
    }

    fn push_result(
        &mut self,
        origin: &CommandOrigin,
        outcome: CommandOutcome,
        message: Option<String>,
        value: Option<Value>,
        elapsed: Option<Duration>,
    ) {
        // Only a command that ends ok carries a read value or a read error message.
        let read = if outcome == CommandOutcome::Ok {
            value
                .as_ref()
                .map(Value::to_string)
                .or_else(|| message.clone())
        } else {
            None
        };
        console::print_line(&console::result_line(
            origin.id,
            outcome,
            &origin.text,
            read.as_deref(),
            elapsed,
        ));
        if outcome == CommandOutcome::Failed
            && let Some(message) = &message
        {
            console::print_line(&console::detail_line(message));
        }
        let result = CommandResult {
            id: origin.id,
            source: origin.source.clone(),
            line: origin.line,
            text: origin.text.clone(),
            outcome,
            message,
            value,
        };
        self.run_counts.note_result(&result);
        self.results.push(result);
        let excess = self.results.len().saturating_sub(MAXIMUM_RECORDED_RESULTS);
        self.results.drain(..excess);
    }
}

impl DriverStatus {
    /// Copies the latest pipeline compilation progress, or clears it without a renderer.
    pub fn refresh_render_readiness(&mut self, readiness: Option<&RenderReadiness>) {
        self.render_ready = readiness.is_some_and(RenderReadiness::is_drawn);
        self.pipelines_pending = readiness.map_or(0, RenderReadiness::pending_pipelines);
        self.render_frame_count = readiness.map(RenderReadiness::render_frames_published);
        self.refresh_failed_pipelines(readiness);
    }

    fn refresh_failed_pipelines(&mut self, readiness: Option<&RenderReadiness>) {
        match readiness {
            Some(readiness) => readiness.copy_failed_pipelines_into(&mut self.failed_pipelines),
            None => self.failed_pipelines.clear(),
        }
    }

    /// Copies the primary window's physical size and winit's minimized and focus answers, or
    /// clears them without a primary window.
    pub fn refresh_window_state(
        &mut self,
        physical_size: Option<[u32; 2]>,
        os_minimized: Option<bool>,
        os_focused: Option<bool>,
    ) {
        self.window_size = physical_size;
        self.window_os_minimized = os_minimized;
        self.window_os_focused = os_focused;
        // The size check stays even where winit answers: on Windows a window can end up 0 by 0
        // while the OS says it is not minimized, and screenshots of it come back 1 by 1.
        self.window_minimized = os_minimized == Some(true) || physical_size == Some([0, 0]);
    }

    /// Copies queue-derived fields so a reader sees the queue as it is right now.
    pub fn synchronize_with_queue(&mut self, queue: &DriverQueue) {
        self.queue_length = queue.step_count();
        self.idle = queue.is_idle() && self.pending_screenshots.is_empty();
        self.waiting = queue.active_wait(Instant::now()).map(|mut wait| {
            wait.text = self.active_origin().map(|origin| origin.text.clone());
            wait
        });
    }

    /// Logs an error and keeps it in [`DriverStatus::errors`], dropping the oldest past 50.
    pub fn record_error(&mut self, message: impl Into<String>) {
        self.push_error(message.into(), false);
    }

    // `screenshot_errors` keeps the messages of screenshots that could not be saved, so the run
    // report can tell what kind the first remaining error was without guessing from its text.
    // It holds the messages, not one flag per error, because `errors` is public and a game may
    // push to it or clear it directly.
    fn push_error(&mut self, message: String, from_screenshot: bool) {
        error!("input driver: {message}");
        if from_screenshot {
            self.screenshot_errors.push(message.clone());
            let excess = self
                .screenshot_errors
                .len()
                .saturating_sub(MAXIMUM_RECORDED_ERRORS);
            self.screenshot_errors.drain(..excess);
        }
        self.errors.push(message);
        let excess = self.errors.len().saturating_sub(MAXIMUM_RECORDED_ERRORS);
        self.errors.drain(..excess);
    }

    /// True when the first error still in [`DriverStatus::errors`] came from a screenshot that
    /// could not be saved.
    pub(crate) fn first_error_is_screenshot(&self) -> bool {
        self.errors
            .first()
            .is_some_and(|first| self.screenshot_errors.contains(first))
    }

    /// The driver cursor as a vector.
    #[must_use]
    pub fn cursor(&self) -> Option<Vec2> {
        self.cursor_position.map(Vec2::from)
    }

    /// Remembers the driver cursor.
    pub fn set_cursor(&mut self, position: Vec2) {
        self.cursor_position = Some(position.to_array());
    }

    /// Records that the driver pressed `key`.
    pub fn note_key_down(&mut self, key: KeyCode) {
        if !self.held_keys.contains(&key) {
            self.held_keys.push(key);
        }
    }

    /// Records that the driver released `key`.
    pub fn note_key_up(&mut self, key: KeyCode) {
        self.held_keys.retain(|held| *held != key);
    }

    /// Records that the driver pressed `button`.
    pub fn note_button_down(&mut self, button: MouseButton) {
        if !self.held_buttons.contains(&button) {
            self.held_buttons.push(button);
        }
    }

    /// Records that the driver released `button`.
    pub fn note_button_up(&mut self, button: MouseButton) {
        self.held_buttons.retain(|held| *held != button);
    }

    /// Records that the driver touched, moved, or lifted the finger `id` at `position`.
    pub fn note_touch(&mut self, phase: TouchPhase, id: u64, position: Vec2) {
        let existing = self.held_touches.iter().position(|touch| touch.id == id);
        match (phase, existing) {
            (TouchPhase::Started | TouchPhase::Moved, Some(index)) => {
                self.held_touches[index].position = position.to_array();
            }
            (TouchPhase::Started, None) => self.held_touches.push(HeldTouch {
                id,
                position: position.to_array(),
            }),
            (TouchPhase::Ended | TouchPhase::Canceled, Some(index)) => {
                self.held_touches.remove(index);
            }
            (TouchPhase::Moved | TouchPhase::Ended | TouchPhase::Canceled, None) => {}
        }
    }

    /// Records that the driver hovered a file over the window.
    pub(crate) fn note_file_hover(&mut self, path: &str) {
        self.hovered_file = Some(path.to_owned());
    }

    /// Records that the hovering file was dropped or left the window.
    pub(crate) fn note_file_hover_ended(&mut self) {
        self.hovered_file = None;
    }

    /// Records that the driver enabled the input method editor.
    pub(crate) fn note_ime_enabled(&mut self) {
        self.ime_enabled = true;
    }

    /// Records that the driver disabled the input method editor, which ends any preedit.
    pub(crate) fn note_ime_disabled(&mut self) {
        self.ime_enabled = false;
        self.ime_preedit_open = false;
    }

    /// Records composing text: open when `text` is not empty, closed when it is.
    pub(crate) fn note_ime_preedit(&mut self, text: &str) {
        self.ime_preedit_open = !text.is_empty();
    }

    /// Records that composing text was committed.
    pub(crate) fn note_ime_commit(&mut self) {
        self.ime_preedit_open = false;
    }

    /// Records the focus value the driver injected.
    pub(crate) fn note_injected_focus(&mut self, focused: bool) {
        self.injected_focus = Some(focused);
    }

    /// Records a finished screenshot, removes one matching pending entry, and keeps the latest 50
    /// records, dropping the oldest. [`DriverStatus::screenshots_saved_count`] is never capped.
    pub fn note_screenshot_saved(&mut self, saved: SavedScreenshot) {
        self.remove_one_pending_screenshot(&saved.path);
        self.screenshots_saved.push(saved);
        self.screenshots_saved_count += 1;
        let excess = self
            .screenshots_saved
            .len()
            .saturating_sub(MAXIMUM_RECORDED_SCREENSHOTS);
        self.screenshots_saved.drain(..excess);
    }

    /// Counts one more executor frame and refreshes the process id.
    pub(crate) fn note_frame_started(&mut self) {
        self.frame_count += 1;
        self.pid = std::process::id();
    }

    /// Removes one matching screenshot from the pending list after it failed, and counts it in
    /// [`DriverStatus::screenshots_failed`].
    pub fn note_screenshot_failed(&mut self, path: &str, problem: &str) {
        self.remove_one_pending_screenshot(path);
        self.screenshots_failed += 1;
        self.push_error(format!("screenshot {path}: {problem}"), true);
    }

    /// Counts an already saved screenshot in [`DriverStatus::screenshots_failed`] because
    /// pipelines failed to compile, so its image may be blank.
    pub(crate) fn note_screenshot_with_failed_pipelines(&mut self, path: &str, failed: usize) {
        self.screenshots_failed += 1;
        self.push_error(
            format!("screenshot {path}: {}", failed_pipelines_text(failed)),
            true,
        );
    }

    // Two requests for one path are two captures, so each result clears only one entry.
    fn remove_one_pending_screenshot(&mut self, path: &str) {
        if let Some(index) = self
            .pending_screenshots
            .iter()
            .position(|pending| pending == path)
        {
            self.pending_screenshots.remove(index);
        }
    }
}

/// Why a screenshot taken while pipelines have failed counts as failed.
pub(crate) fn failed_pipelines_text(failed: usize) -> String {
    let noun = if failed == 1 { "pipeline" } else { "pipelines" };
    format!(
        "{failed} {noun} failed to compile, so the image may be blank; see failed_pipelines in drive/status; set InputDriverPlugin::allow_failed_pipelines to accept this"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_carries_the_current_process_id() {
        let mut status = DriverStatus::default();
        assert_eq!(status.pid, 0);
        status.note_frame_started();
        assert_eq!(status.pid, std::process::id());
        assert_eq!(status.frame_count, 1);
        let json = serde_json::to_value(&status).expect("status should serialize");
        assert_eq!(json["pid"], std::process::id());
    }

    #[test]
    fn the_fixed_step_serializes_under_the_full_word_key() {
        let status = DriverStatus {
            fixed_step_milliseconds: Some(16.5),
            ..DriverStatus::default()
        };
        let json = serde_json::to_value(&status).expect("status should serialize");
        assert_eq!(json["fixed_step_milliseconds"], 16.5);
        assert!(json.get("fixed_step_ms").is_none());
    }

    #[test]
    fn each_screenshot_result_clears_only_one_pending_entry() {
        let mut status = DriverStatus {
            pending_screenshots: vec!["a.png".to_owned(), "a.png".to_owned()],
            ..DriverStatus::default()
        };
        status.note_screenshot_saved(full_screenshot("a.png"));
        assert_eq!(status.pending_screenshots, vec!["a.png".to_owned()]);
        status.note_screenshot_failed("a.png", "disk full");
        assert!(status.pending_screenshots.is_empty());
        assert_eq!(status.screenshots_saved, vec![full_screenshot("a.png")]);
    }

    fn full_screenshot(path: &str) -> SavedScreenshot {
        SavedScreenshot {
            path: path.to_owned(),
            image_size: [4, 3],
            region: None,
            clipped: false,
        }
    }

    #[test]
    fn only_the_latest_fifty_screenshots_are_kept_but_all_are_counted() {
        let mut status = DriverStatus::default();
        for number in 0..60 {
            status.note_screenshot_saved(full_screenshot(&format!("{number}.png")));
        }
        assert_eq!(status.screenshots_saved.len(), MAXIMUM_RECORDED_SCREENSHOTS);
        assert_eq!(status.screenshots_saved_count, 60);
        assert_eq!(status.screenshots_saved[0].path, "10.png");
        assert_eq!(status.screenshots_saved[49].path, "59.png");
        let json = serde_json::to_value(&status).expect("status should serialize");
        assert_eq!(json["screenshots_saved_count"], 60);
        assert!(json["screenshots_saved"][0]["region"].is_null());
        assert_eq!(
            json["screenshots_saved"][0]["image_size"],
            serde_json::json!([4, 3])
        );
    }

    #[test]
    fn a_failed_screenshot_is_counted_once_and_serialized() {
        let mut status = DriverStatus {
            pending_screenshots: vec!["a.png".to_owned()],
            ..DriverStatus::default()
        };
        assert_eq!(status.screenshots_failed, 0);
        status.note_screenshot_failed("a.png", "disk full");
        assert_eq!(status.screenshots_failed, 1);
        status.note_screenshot_saved(full_screenshot("b.png"));
        assert_eq!(status.screenshots_failed, 1);
        let json = serde_json::to_value(&status).expect("status should serialize");
        assert_eq!(json["screenshots_failed"], 1);
    }

    #[test]
    fn each_failed_operation_moves_its_own_counter_and_is_serialized() {
        let mut status = DriverStatus::default();
        status.note_operation_failure(FailedOperation::Input, "key_tap", "no window");
        status.note_operation_failure(FailedOperation::Clipboard, "clipboard_set", "no plugin");
        status.note_operation_failure(FailedOperation::Window, "resize", "too big");
        status.note_operation_failure(FailedOperation::Time, "time", "bad speed");
        status.note_script_clear_failure(2, "scripts/menu.drive");
        let json = serde_json::to_value(&status).expect("status should serialize");
        assert_eq!(json["script_clears_failed"], 1);
        assert_eq!(json["inputs_failed"], 1);
        assert_eq!(json["clipboard_operations_failed"], 1);
        assert_eq!(json["window_operations_failed"], 1);
        assert_eq!(json["time_operations_failed"], 1);
        assert_eq!(status.errors[0], "key_tap: no window");
    }

    #[test]
    fn touches_are_held_from_start_until_end_or_cancel() {
        let mut status = DriverStatus::default();
        status.note_touch(TouchPhase::Started, 1, Vec2::new(1.0, 2.0));
        status.note_touch(TouchPhase::Started, 2, Vec2::ZERO);
        status.note_touch(TouchPhase::Moved, 1, Vec2::new(5.0, 6.0));
        assert_eq!(status.held_touches.len(), 2);
        assert_eq!(status.held_touches[0].position, [5.0, 6.0]);
        status.note_touch(TouchPhase::Ended, 1, Vec2::ZERO);
        status.note_touch(TouchPhase::Canceled, 2, Vec2::ZERO);
        assert!(status.held_touches.is_empty());
    }

    #[test]
    fn a_zero_sized_window_counts_as_minimized_whatever_winit_says() {
        let mut status = DriverStatus::default();
        for os_minimized in [None, Some(false), Some(true)] {
            status.refresh_window_state(Some([0, 0]), os_minimized, None);
            assert!(status.window_minimized);
            assert_eq!(status.window_os_minimized, os_minimized);
        }
    }

    #[test]
    fn winit_reporting_minimized_counts_even_when_the_size_is_kept() {
        let mut status = DriverStatus::default();
        status.refresh_window_state(Some([1280, 720]), Some(true), None);
        assert!(status.window_minimized);
        assert_eq!(status.window_size, Some([1280, 720]));
    }

    #[test]
    fn a_sized_window_is_not_minimized_unless_winit_says_so() {
        let mut status = DriverStatus::default();
        for os_minimized in [None, Some(false)] {
            status.refresh_window_state(Some([1280, 720]), os_minimized, None);
            assert!(!status.window_minimized);
        }
        status.refresh_window_state(None, None, None);
        assert!(!status.window_minimized);
        assert_eq!(status.window_size, None);
        assert_eq!(status.window_os_minimized, None);
    }

    #[test]
    fn copies_winit_focus_and_clears_it_without_a_window() {
        let mut status = DriverStatus::default();
        for os_focused in [Some(true), Some(false)] {
            status.refresh_window_state(Some([1280, 720]), Some(false), os_focused);
            assert_eq!(status.window_os_focused, os_focused);
        }
        status.refresh_window_state(None, None, None);
        assert_eq!(status.window_os_focused, None);
    }

    fn origin(id: u64, line: Option<usize>, text: &str) -> Arc<CommandOrigin> {
        Arc::new(CommandOrigin {
            id,
            source: if line.is_some() {
                "scripts/menu.drive".to_owned()
            } else {
                "drive/send".to_owned()
            },
            line,
            text: text.to_owned(),
            always: false,
            is_wait: text.starts_with("wait"),
        })
    }

    #[test]
    fn a_script_command_writes_progress_and_a_drive_send_command_does_not() {
        let folder =
            std::env::temp_dir().join(format!("bevy_input_driver_status_{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("folder");
        let progress = folder.join("report.progress.json");
        let mut status = DriverStatus {
            progress_path: Some(progress.clone()),
            ..DriverStatus::default()
        };
        status.begin_command(origin(1, None, "click Start"));
        assert!(!progress.exists());
        status.begin_command(origin(2, Some(7), "click Start"));
        let text = std::fs::read_to_string(&progress).expect("progress file");
        let _ = std::fs::remove_dir_all(&folder);
        let value: Value = serde_json::from_str(&text).expect("valid json");
        assert_eq!(value["line"], 7);
        assert_eq!(value["script"], "scripts/menu.drive");
        assert_eq!(value["command"], "click Start");
    }

    #[test]
    fn a_drive_send_command_removes_the_progress_file_this_run_wrote() {
        let folder = std::env::temp_dir().join(format!(
            "bevy_input_driver_status_removed_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&folder).expect("folder");
        let progress = folder.join("report.progress.json");
        // A file that was there before the run is not this run's to delete.
        std::fs::write(&progress, b"mine").expect("write");
        let mut status = DriverStatus {
            progress_path: Some(progress.clone()),
            ..DriverStatus::default()
        };
        status.begin_command(origin(1, None, "click Start"));
        let kept = progress.exists();
        status.begin_command(origin(2, Some(7), "click Start"));
        assert!(status.progress_written);
        status.begin_command(origin(3, None, "click Start"));
        let removed = !progress.exists();
        status.begin_command(origin(4, Some(9), "click Start"));
        let written_again = progress.exists();
        let _ = std::fs::remove_dir_all(&folder);
        assert!(kept);
        assert!(removed);
        assert!(written_again);
    }

    #[test]
    fn only_wait_commands_report_a_duration() {
        let started = Instant::now();
        assert!(reported_duration(&origin(1, Some(1), "wait_frames 2"), started).is_some());
        assert!(reported_duration(&origin(2, Some(2), "click Start"), started).is_none());
    }

    #[test]
    fn the_first_failed_script_line_is_kept() {
        let mut status = DriverStatus::default();
        status.begin_command(origin(1, None, "expect hp == 1"));
        status.note_check_result(CheckResult::failed("hp", None, "expected 1, got 2"));
        assert_eq!(status.first_failed_script_line, None);
        status.begin_command(origin(2, Some(8), "expect hp == 1"));
        status.note_check_result(CheckResult::failed("hp", None, "expected 1, got 2"));
        status.begin_command(origin(3, Some(9), "expect hp == 1"));
        status.note_check_result(CheckResult::failed("hp", None, "expected 1, got 2"));
        assert_eq!(status.first_failed_script_line, Some(8));
    }

    #[test]
    fn failures_start_with_the_script_line_or_the_command_id() {
        let mut status = DriverStatus::default();
        status.begin_command(origin(4, Some(14), "expect player_hp >= 3"));
        status.note_check_result(CheckResult::failed(
            "player_hp",
            None,
            "expected at least 3, got 2",
        ));
        status.begin_command(origin(5, None, "click Start"));
        status.note_target_failure("click: no target named \"Start\"".to_owned());
        assert_eq!(
            status.errors,
            vec![
                "scripts/menu.drive:14: expect player_hp >= 3: expected at least 3, got 2"
                    .to_owned(),
                "command 5: click Start: no target named \"Start\"".to_owned()
            ]
        );
        assert_eq!(status.results[0].outcome, CommandOutcome::Failed);
        assert_eq!(
            status.results[0].message.as_deref(),
            Some("expected at least 3, got 2")
        );
    }

    #[test]
    fn reasons_do_not_repeat_the_command() {
        let mut status = DriverStatus::default();
        status.begin_command(origin(1, Some(7), "wait_until state == \"a: b\""));
        status.note_wait_until_result(CheckResult::failed(
            "state",
            None,
            "wait_until state == \"a: b\": timed out after 1s; last value \"c\"",
        ));
        status.begin_command(origin(2, Some(8), "wait_until_drawn"));
        status.note_drawn_wait_failure("wait_until_drawn: timed out: 2 of 3 pipelines".to_owned());
        assert_eq!(
            status.errors,
            vec![
                "scripts/menu.drive:7: wait_until state == \"a: b\": timed out after 1s; last \
                 value \"c\""
                    .to_owned(),
                "scripts/menu.drive:8: wait_until_drawn: timed out: 2 of 3 pipelines".to_owned()
            ]
        );
    }

    #[test]
    fn clearing_the_queue_forgets_a_pending_stop_request() {
        let mut status = DriverStatus::default();
        status.begin_command(origin(1, None, "expect hp == 1"));
        status.note_check_result(CheckResult::failed("hp", None, "expected 1, got 2"));
        status.note_cleared_commands(&[]);
        assert!(status.take_stop_request().is_none());
    }

    #[test]
    fn clearing_skips_the_running_and_the_queued_commands_without_counting_them() {
        let mut status = DriverStatus::default();
        status.begin_command(origin(1, None, "wait_seconds 5"));
        let queued = [origin(2, None, "key_tap A"), origin(3, None, "key_tap B")];
        status.note_cleared_commands(&queued);
        let outcomes: Vec<(u64, CommandOutcome)> = status
            .results
            .iter()
            .map(|result| (result.id, result.outcome))
            .collect();
        assert_eq!(
            outcomes,
            vec![
                (1, CommandOutcome::Skipped),
                (2, CommandOutcome::Skipped),
                (3, CommandOutcome::Skipped)
            ]
        );
        assert!(
            status
                .results
                .iter()
                .all(|result| { result.message.as_deref() == Some("dropped by drive/clear") })
        );
        assert_eq!(status.commands_skipped, 0);
        assert!(status.active_origin().is_none());
    }

    #[test]
    fn clearing_keeps_the_result_of_a_running_command_that_already_failed() {
        let mut status = DriverStatus::default();
        status.begin_command(origin(1, None, "expect hp == 1"));
        status.note_check_result(CheckResult::failed("hp", None, "expected 1, got 2"));
        status.note_cleared_commands(&[origin(2, None, "quit")]);
        assert_eq!(status.results.len(), 2);
        assert_eq!(status.results[0].outcome, CommandOutcome::Failed);
        assert_eq!(status.results[1].outcome, CommandOutcome::Skipped);
        assert!(status.take_stop_request().is_none());
    }

    #[test]
    fn log_entries_name_their_command_and_keep_only_the_latest_50() {
        let mut status = DriverStatus::default();
        for (number, line) in (1..=60_u64).zip(1..=60_usize) {
            status.begin_command(origin(number, Some(line), "log \"x\""));
            status.note_log(format!("note {number}"));
            status.finish_command();
        }
        assert_eq!(status.notes.len(), MAXIMUM_RECORDED_LOG_ENTRIES);
        assert_eq!(
            status.notes[0],
            LogEntry {
                id: 11,
                source: "scripts/menu.drive".to_owned(),
                line: Some(11),
                text: "note 11".to_owned()
            }
        );
        assert_eq!(status.notes[49].text, "note 60");
        assert!(status.checks.is_empty());
        assert_eq!(status.checks_failed, 0);
    }

    #[test]
    fn a_failed_log_command_is_not_an_expect() {
        let mut status = DriverStatus::default();
        status.begin_command(origin(3, Some(9), "log \"{nope}\""));
        status.note_log_failure("no check named \"nope\"");
        assert_eq!(status.checks_failed, 0);
        assert_eq!(status.logs_failed, 1);
        assert!(status.checks.is_empty());
        assert!(status.notes.is_empty());
        assert_eq!(
            status.errors,
            vec!["scripts/menu.drive:9: log \"{nope}\": no check named \"nope\"".to_owned()]
        );
        assert_eq!(status.results[0].outcome, CommandOutcome::Failed);
    }

    #[test]
    fn a_read_carries_its_value_into_the_result_and_is_not_an_expect() {
        let mut status = DriverStatus::default();
        status.begin_command(origin(1, Some(4), "read hp"));
        status.note_read("hp", serde_json::json!(5));
        status.finish_command();
        status.begin_command(origin(2, Some(5), "read mood"));
        status.note_read_error("mood", "not ready");
        status.finish_command();
        status.begin_command(origin(3, Some(6), "quit"));
        status.finish_command();
        assert_eq!(status.results[0].value, Some(serde_json::json!(5)));
        assert_eq!(status.results[0].message, None);
        assert_eq!(status.results[1].value, None);
        assert_eq!(status.results[1].outcome, CommandOutcome::Ok);
        assert_eq!(
            status.results[1].message.as_deref(),
            Some("error: not ready")
        );
        assert_eq!(status.results[2].value, None);
        assert!(status.checks.is_empty());
        assert_eq!(status.checks_failed, 0);
        assert_eq!(status.reads_failed, 0);
        let first = serde_json::to_value(&status.results[0]).expect("result should serialize");
        assert_eq!(first["value"], serde_json::json!(5));
        let last = serde_json::to_value(&status.results[2]).expect("result should serialize");
        assert!(last.get("value").is_none());
    }

    #[test]
    fn a_failed_read_counts_in_reads_failed_only() {
        let mut status = DriverStatus::default();
        status.begin_command(origin(3, Some(9), "read nope"));
        status.note_read_failure("no check named \"nope\"");
        assert_eq!(status.reads_failed, 1);
        assert_eq!(status.checks_failed, 0);
        assert_eq!(status.results[0].outcome, CommandOutcome::Failed);
        assert_eq!(status.results[0].value, None);
        assert_eq!(
            status.errors,
            vec!["scripts/menu.drive:9: read nope: no check named \"nope\"".to_owned()]
        );
    }

    #[test]
    fn a_failure_without_a_command_keeps_the_plain_message() {
        let mut status = DriverStatus::default();
        status.note_check_result(CheckResult::failed("hp", None, "expected 5, got 3"));
        assert_eq!(
            status.errors,
            vec!["expect hp: expected 5, got 3".to_owned()]
        );
        assert!(status.results.is_empty());
        assert!(status.take_stop_request().is_none());
    }

    #[test]
    fn only_the_first_failure_of_a_command_makes_a_result_and_a_stop_request() {
        let mut status = DriverStatus::default();
        status.begin_command(origin(1, Some(2), "remote game/set"));
        status.note_drawn_wait_failure("first".to_owned());
        status.note_drawn_wait_failure("second".to_owned());
        status.finish_command();
        assert_eq!(status.drawn_waits_failed, 2);
        assert_eq!(status.errors.len(), 2);
        assert_eq!(status.results.len(), 1);
        let request = status.take_stop_request().expect("a stop was requested");
        assert_eq!(request.location, "scripts/menu.drive:2");
        assert!(request.from_script);
    }

    #[test]
    fn continue_mode_counts_failures_without_a_stop_request() {
        let mut status = DriverStatus {
            failure_mode: FailureMode::Continue,
            ..DriverStatus::default()
        };
        status.begin_command(origin(1, Some(2), "wait_until_drawn"));
        status.note_drawn_wait_failure("timed out".to_owned());
        assert_eq!(status.drawn_waits_failed, 1);
        assert!(status.take_stop_request().is_none());
    }

    #[test]
    fn keeps_only_the_latest_two_hundred_results() {
        let mut status = DriverStatus::default();
        for id in 1..=210 {
            status.begin_command(origin(id, Some(1), "wait_frames 1"));
            status.finish_command();
        }
        assert_eq!(status.results.len(), 200);
        assert_eq!(status.results.first().map(|result| result.id), Some(11));
        assert_eq!(status.results.last().map(|result| result.id), Some(210));
    }

    #[test]
    fn results_serialize_with_snake_case_outcomes_and_null_message() {
        let mut status = DriverStatus::default();
        status.begin_command(origin(17, None, "expect GameState == Playing"));
        status.finish_command();
        let json = serde_json::to_value(&status).expect("status should serialize");
        assert_eq!(
            json["results"][0],
            serde_json::json!({
                "id": 17,
                "source": "drive/send",
                "line": null,
                "text": "expect GameState == Playing",
                "outcome": "ok",
                "message": null
            })
        );
    }

    #[test]
    fn keeps_only_the_last_fifty_errors() {
        let mut status = DriverStatus::default();
        for index in 0..60 {
            status.record_error(format!("error {index}"));
        }
        assert_eq!(status.errors.len(), 50);
        assert_eq!(status.errors.first().map(String::as_str), Some("error 10"));
    }
}
