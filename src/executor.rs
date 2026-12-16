//! The system that runs queued steps, one frame at a time.

use std::time::Instant;

use bevy::{
    ecs::{
        message::MessageUpdateSystems,
        system::{NonSendMarker, SystemParam},
    },
    input::{ButtonState, touch::TouchPhase},
    picking::PickingSystems,
    prelude::*,
    time::TimeSystems,
    window::PrimaryWindow,
};
use bevy_winit::WINIT_WINDOWS;
use serde_json::Value;

use crate::{
    checks::{
        CheckError, CheckResult, queue_check_wait_evaluation, queue_quit, run_check, run_check_step,
    },
    clipboard_injection::queue_clipboard_action,
    commands::{LogPiece, parse_log_template},
    console,
    gamepad_injection::GamepadInjector,
    injection::{FileDragAction, ImeAction, InjectionError, InputInjector},
    plugin::DriverSettings,
    real_input::RealInputBlocking,
    remote_call::queue_remote_call,
    render_readiness::RenderReadiness,
    report::{RunEnd, RunReport, queue_run_report},
    screenshot::{ScreenshotCrop, request_screenshot, screenshot_result_value},
    script_file::GAME_EXITED_EARLY_EXIT_CODE,
    seed::queue_set_seed,
    state_handlers::queue_state_operation,
    status::{DriverStatus, FailedOperation},
    steps::{
        CheckWaitProgress, DragFinger, DrawnWaitProgress, DriverQueue, DriverStep, QuitWaitProgress,
    },
    targets::queue_target_resolution,
    time_control::{TimeControlAction, queue_time_action},
    window_control::queue_window_action,
};

/// Registers the queue, the status, and the executor system.
pub struct DriverExecutorPlugin;

impl Plugin for DriverExecutorPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<DriverQueue>()
            .init_resource::<DriverStatus>()
            .init_resource::<RunReport>()
            .add_systems(Startup, set_progress_path)
            // `First`, after the message buffers swap and before picking reads `WindowEvent`s, so
            // picking, `bevy_input`, and the UI see driven input in the frame it is written, as
            // they do for a real device.
            .add_systems(
                First,
                (refresh_window_status, execute_driver_steps)
                    .chain()
                    .after(TimeSystems)
                    .after(MessageUpdateSystems)
                    .before(PickingSystems::Input),
            )
            .add_systems(Last, report_game_exit_before_script_end);
    }
}

/// Tells the status where the progress file goes, once, from the `--drive-report` path.
fn set_progress_path(report: Res<RunReport>, mut status: ResMut<DriverStatus>) {
    status.progress_path = report.progress_path();
}

/// Turns an exit the game made before its launch script reached `quit` into exit code
/// [`GAME_EXITED_EARLY_EXIT_CODE`], and records which script line did not run.
///
/// The driver's own exits are not touched: they set `driver_exit_written` when they are written.
/// An error exit the game wrote itself comes first in the queue, so Bevy keeps the game's code. A
/// game that writes its exit later in `Last` than this system is not seen until the next frame,
/// which never comes.
pub fn report_game_exit_before_script_end(
    mut exits: MessageReader<AppExit>,
    mut commands: Commands,
    mut status: ResMut<DriverStatus>,
    queue: Res<DriverQueue>,
) {
    let script_running =
        status.script_loaded.is_some() && !status.quit_reached && !status.driver_exit_written;
    // Read every exit even when the script is not running, so an old one is never seen later.
    let game_exited = exits.read().count() > 0;
    if !script_running || !game_exited {
        return;
    }
    // A script command still running (a wait, a drag) is the line that did not finish; otherwise
    // name the first line that had not started.
    let running = status
        .active_origin()
        .filter(|origin| origin.line.is_some());
    let message = match running {
        Some(origin) => format!(
            "the game exited before the script finished; running line: {}",
            origin.location()
        ),
        None => match queue.next_script_command() {
            Some(origin) => format!(
                "the game exited before the script finished; next line: {}",
                origin.location()
            ),
            None => "the game exited before the script finished".to_owned(),
        },
    };
    let line = running
        .and_then(|origin| origin.line)
        .or_else(|| queue.next_script_command().and_then(|origin| origin.line));
    let text = running.map(|origin| origin.text.clone()).or_else(|| {
        queue
            .next_script_command()
            .map(|origin| origin.text.clone())
    });
    let file_name = status.script_loaded.as_deref().map(console::file_name);
    console::print_line(&console::game_exited_verdict(file_name.as_deref(), line));
    status.record_error(format!(
        "{message} (exiting with code {GAME_EXITED_EARLY_EXIT_CODE})"
    ));
    status.driver_exit_written = true;
    queue_run_report(
        &mut commands,
        RunEnd::ExitedEarly {
            line,
            text,
            message,
        },
    );
    // A system cannot read and write `AppExit` at once; the command runs at the end of `Last`,
    // before the app checks for an exit.
    commands.write_message(AppExit::from_code(GAME_EXITED_EARLY_EXIT_CODE));
}

/// Copies the primary window's physical size and winit's minimized and focus answers into
/// [`DriverStatus`].
// `NonSendMarker` keeps this on the main thread, the only thread whose `WINIT_WINDOWS` is filled.
pub fn refresh_window_status(
    primary_window: Query<(Entity, &Window), With<PrimaryWindow>>,
    mut status: ResMut<DriverStatus>,
    _main_thread: NonSendMarker,
) {
    let primary_window = primary_window.single().ok();
    let physical_size =
        primary_window.map(|(_, window)| [window.physical_width(), window.physical_height()]);
    let primary_entity = primary_window.map(|(entity, _)| entity);
    let os_minimized = primary_entity.and_then(winit_reports_minimized);
    let os_focused = primary_entity.and_then(winit_reports_focus);
    status.refresh_window_state(physical_size, os_minimized, os_focused);
    status.window_logical_size =
        primary_window.map(|(_, window)| [window.width(), window.height()]);
}

fn winit_reports_minimized(window_entity: Entity) -> Option<bool> {
    WINIT_WINDOWS.with_borrow(|winit_windows| {
        winit_windows
            .get_window(window_entity)
            .and_then(|winit_window| winit_window.is_minimized())
    })
}

/// Whether the operating system has given the window keyboard focus, or none when it has no
/// winit window. Call it only from a system holding `NonSendMarker`.
pub(crate) fn winit_reports_focus(window_entity: Entity) -> Option<bool> {
    WINIT_WINDOWS.with_borrow(|winit_windows| {
        winit_windows
            .get_window(window_entity)
            .map(|winit_window| winit_window.has_focus())
    })
}

/// Every injector the executor writes through, bundled to keep the system's parameter count low.
#[derive(SystemParam)]
pub struct DriverInjectors<'w, 's> {
    input: InputInjector<'w, 's>,
    gamepad: GamepadInjector<'w, 's>,
}

/// Runs steps until a barrier or wait. It runs in `First`, so injected input is read by picking
/// in `First` and by `InputSystems` in `PreUpdate` this frame.
pub fn execute_driver_steps(
    mut queue: ResMut<DriverQueue>,
    mut status: ResMut<DriverStatus>,
    settings: Res<DriverSettings>,
    readiness: Option<Res<RenderReadiness>>,
    mut blocking: ResMut<RealInputBlocking>,
    mut injectors: DriverInjectors,
    mut commands: Commands,
) {
    status.note_frame_started();
    // Wall-clock time, because `time_fixed_step` makes `Time<Real>` advance by a fixed amount.
    let now = Instant::now();
    let readiness = readiness.as_deref();
    // Read before the other counters, which are then at least as new as this frame.
    let render_frame = readiness.map_or(0, RenderReadiness::render_frames_published);
    status.refresh_render_readiness(readiness);
    let quiet_render_frames = readiness.map_or(0, RenderReadiness::quiet_render_frames);
    let waiting_until_drawn = match queue.poll_drawn_wait(now, render_frame, quiet_render_frames) {
        DrawnWaitProgress::StillWaiting => true,
        DrawnWaitProgress::Drawn => {
            report_failed_pipelines(readiness, &mut status);
            false
        }
        DrawnWaitProgress::TimedOut => {
            let message = drawn_timeout_message(readiness);
            status.note_drawn_wait_failure(message);
            false
        }
        DrawnWaitProgress::NotWaiting => false,
    };
    let waiting_for_check = match queue.poll_check_wait(now) {
        CheckWaitProgress::Evaluate(evaluation) => {
            queue_check_wait_evaluation(&mut commands, evaluation);
            true
        }
        CheckWaitProgress::StillWaiting => true,
        CheckWaitProgress::Passed(result)
        | CheckWaitProgress::TimedOut(result)
        | CheckWaitProgress::UnknownCheck(result) => {
            status.note_wait_until_result(result);
            false
        }
        CheckWaitProgress::NotWaiting => false,
    };
    // A failure reported since the last frame, here or by a world command, drops what is queued
    // before any further step runs.
    if let Some(request) = status.take_stop_request() {
        let skipped = queue.stop_after_failure(request.from_script);
        status.note_skipped_commands(&skipped, &request.location);
    }
    // A `quit` lets screenshots finish first: exiting mid-capture loses the file.
    let waiting_to_quit = match queue.poll_quit_wait(now, !status.pending_screenshots.is_empty()) {
        QuitWaitProgress::StillWaiting => true,
        QuitWaitProgress::Ready => {
            queue_quit(&mut commands);
            false
        }
        QuitWaitProgress::TimedOut => {
            let paths = status.pending_screenshots.join(", ");
            status.record_error(format!(
                "quit: screenshots still pending after 5 seconds: {paths}"
            ));
            status.screenshots_failed += status.pending_screenshots.len() as u64;
            // Counted once here: a capture that still ends during the exit frame must not count again.
            status.pending_screenshots.clear();
            queue_quit(&mut commands);
            false
        }
        QuitWaitProgress::NotWaiting => false,
    };
    if !waiting_until_drawn
        && !waiting_for_check
        && !waiting_to_quit
        && !queue.is_still_waiting(now)
    {
        // The step of a `same_frame` group being applied. A group runs inside one pass of this
        // loop, because its only end of frame is its last step.
        let mut group_step: Option<usize> = None;
        loop {
            if queue.front_is_instant() {
                // The checks run after this system, so the whole row of them runs there, in this
                // frame, and the next command starts on the following frame.
                queue_instant_run(&mut commands, queue.generation());
                break;
            }
            let Some(step) = queue.pop_next_step() else {
                break;
            };
            match step {
                DriverStep::EndFrame => break,
                DriverStep::GroupStep { number } => group_step = Some(number),
                DriverStep::Quit => {
                    status.quit_reached = true;
                    queue.begin_quit_wait(now);
                    break;
                }
                DriverStep::BeginCommand(origin) => status.begin_command(origin),
                DriverStep::EndCommand => status.finish_command(),
                // The instant run is queued before the loop pops the step, so none can get here.
                DriverStep::Check { .. }
                | DriverStep::Log { .. }
                | DriverStep::ReadCheck { .. } => {}
                DriverStep::ResolveTargets(command) => {
                    queue.begin_target_resolution();
                    queue_target_resolution(&mut commands, command, queue.generation());
                    break;
                }
                DriverStep::BeginSteppedFrames => {
                    queue_time_action(&mut commands, TimeControlAction::BeginFrameStepping);
                    queue.set_stepping_frames(true);
                }
                DriverStep::EndSteppedFrames => {
                    queue_time_action(&mut commands, TimeControlAction::EndFrameStepping);
                    queue.set_stepping_frames(false);
                }
                DriverStep::WaitFrames(frames) => {
                    if queue.begin_frame_wait(frames) {
                        break;
                    }
                }
                DriverStep::WaitSeconds(seconds) => {
                    if queue.begin_timed_wait(now, seconds) {
                        break;
                    }
                }
                DriverStep::WaitUntilDrawn {
                    timeout_seconds,
                    settle_frames,
                } => match readiness {
                    None => {
                        status.note_drawn_wait_failure(
                            "wait_until_drawn: the app has no renderer, so nothing is drawn"
                                .to_owned(),
                        );
                    }
                    Some(_) => {
                        queue.begin_drawn_wait(now, timeout_seconds, settle_frames, render_frame);
                        break;
                    }
                },
                DriverStep::WaitUntil {
                    check,
                    arguments,
                    comparison,
                    timeout_seconds,
                } => match comparison {
                    Err(message) => {
                        let message = format!("wait_until {check}: {message}");
                        status.note_wait_until_result(CheckResult::failed(&check, None, &message));
                    }
                    Ok(comparison) => {
                        let evaluation = queue.begin_check_wait(
                            now,
                            check,
                            arguments,
                            comparison,
                            timeout_seconds,
                        );
                        queue_check_wait_evaluation(&mut commands, evaluation);
                        break;
                    }
                },
                // Handled here, not in `apply_step`, because the result value needs the window's
                // logical size.
                DriverStep::Screenshot {
                    path,
                    region,
                    padding,
                } => {
                    let crop = region.map(|rectangle| ScreenshotCrop { rectangle, padding });
                    let window_size = status.window_logical_size;
                    status.note_command_value(screenshot_result_value(
                        &path,
                        crop.as_ref(),
                        window_size,
                    ));
                    request_screenshot(&mut commands, &mut status, path, crop);
                }
                DriverStep::Gamepad { slot, action } => {
                    if let Err(problem) = injectors.gamepad.apply(slot, action, &mut commands) {
                        status.note_operation_failure(
                            FailedOperation::Input,
                            action.command_name(),
                            &problem.to_string(),
                        );
                    }
                }
                DriverStep::TouchDrag {
                    phase,
                    position,
                    requested_id,
                } => {
                    if let Err(problem) = apply_drag_touch(
                        phase,
                        position,
                        requested_id,
                        &mut injectors.input,
                        &mut status,
                        &mut queue,
                    ) {
                        status.note_operation_failure(
                            FailedOperation::Input,
                            "input",
                            &problem.to_string(),
                        );
                    }
                }
                DriverStep::ReleaseAll => {
                    queue.set_drag_finger(DragFinger::Idle);
                    if let Err(problem) = release_everything_held(&mut injectors, &mut status) {
                        // With no command running, this is the driver's own cleanup after a
                        // stop, a clear, or the end of a script, so it fails no command.
                        if status.active_command.is_some() {
                            status.note_operation_failure(
                                FailedOperation::Input,
                                "release_all",
                                &problem.to_string(),
                            );
                        } else {
                            status.record_error(format!("release_all: {problem}"));
                        }
                    }
                }
                input_step => {
                    if let Err(problem) = apply_step(
                        &input_step,
                        &mut injectors.input,
                        &mut status,
                        &mut commands,
                        &mut blocking,
                        settings.update_window_cursor_position,
                    ) {
                        let message = match group_step {
                            Some(number) => format!("same_frame step {number}: {problem}"),
                            None => problem.to_string(),
                        };
                        status.note_operation_failure(FailedOperation::Input, "input", &message);
                        if group_step.is_some() {
                            // The later steps of the group are dropped, up to its end of frame.
                            while let Some(skipped) = queue.pop_next_step() {
                                if skipped == DriverStep::EndFrame {
                                    break;
                                }
                            }
                            break;
                        }
                    }
                }
            }
        }
    }
    status.synchronize_with_queue(&queue);
}

/// Queues a world command that runs the row of `expect`, `read`, and `log` steps at the front of
/// the queue, all in this frame.
///
/// Nothing that is not an instant step runs inside the row, so the game has not changed since
/// the frame began and the barrier before each later line is not needed. The row stops at a
/// requested stop, and leaves the markers and barriers of a following non-instant command for the
/// executor. A queue cleared since `generation` was read is left alone, even by a game check
/// partway through the row.
fn queue_instant_run(commands: &mut Commands, generation: u64) {
    commands.queue(move |world: &mut World| {
        while world.resource::<DriverQueue>().generation() == generation
            && world.resource::<DriverStatus>().stop_request.is_none()
        {
            let Some(step) = world.resource_mut::<DriverQueue>().pop_instant_run_step() else {
                break;
            };
            run_instant_step(world, step);
        }
        world.resource_scope(|world, queue: Mut<DriverQueue>| {
            world
                .resource_mut::<DriverStatus>()
                .synchronize_with_queue(&queue);
        });
    });
}

fn run_instant_step(world: &mut World, step: DriverStep) {
    match step {
        DriverStep::Check {
            check,
            arguments,
            comparison,
        } => run_check_step(world, &check, arguments, &comparison),
        DriverStep::ReadCheck { check, arguments } => run_read_step(world, &check, arguments),
        DriverStep::Log { text } => run_log_step(world, &text),
        DriverStep::BeginCommand(origin) => {
            world.resource_mut::<DriverStatus>().begin_command(origin)
        }
        DriverStep::EndCommand => world.resource_mut::<DriverStatus>().finish_command(),
        _ => {}
    }
}

/// Fills in the placeholders of a `log` text and records the note.
///
/// The checks run through [`run_check`] and never through `note_check_result`, so a log adds
/// nothing to the `checks` list and never counts in `checks_failed`.
fn run_log_step(world: &mut World, text: &str) {
    match fill_log_text(world, text) {
        Ok(filled) => world.resource_mut::<DriverStatus>().note_log(filled),
        Err(reason) => world
            .resource_mut::<DriverStatus>()
            .note_log_failure(&reason),
    };
}

/// Runs a check once and records its value on the running `read` command.
///
/// The check runs through [`run_check`] and never through `note_check_result`, so a read adds
/// nothing to the `checks` list and never counts in `checks_failed`. An unknown name fails the
/// command; a check that errors right now leaves it ok with no value.
fn run_read_step(world: &mut World, check: &str, arguments: Value) {
    let label = if arguments.is_null() {
        check.to_owned()
    } else {
        format!("{check}({arguments})")
    };
    let outcome = run_check(world, check, arguments);
    let mut status = world.resource_mut::<DriverStatus>();
    match outcome {
        Ok(value) => status.note_read(&label, value),
        Err(problem @ CheckError::Unknown { .. }) => {
            status.note_read_failure(&problem.to_string());
        }
        Err(problem) => status.note_read_error(&label, &problem.to_string()),
    }
}

// An unknown check name is the only error that fails the command; a check that errors right now
// is written inline, since it may well work at another time.
fn fill_log_text(world: &mut World, text: &str) -> Result<String, String> {
    let mut filled = String::new();
    for piece in parse_log_template(text)? {
        match piece {
            LogPiece::Literal(literal) => filled.push_str(&literal),
            LogPiece::Placeholder(name) => match run_check(world, &name, Value::Null) {
                Ok(value) => filled.push_str(&log_value_text(&value)),
                Err(problem @ CheckError::Unknown { .. }) => return Err(problem.to_string()),
                Err(problem) => {
                    let inline = format!("{{{name}: error: {problem}}}");
                    filled.push_str(&inline);
                }
            },
        }
    }
    Ok(filled)
}

// A string reads better without its quotes; everything else is compact JSON.
fn log_value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn drawn_timeout_message(readiness: Option<&RenderReadiness>) -> String {
    let pending = readiness.map_or(0, RenderReadiness::pending_pipelines);
    let total = readiness.map_or(0, RenderReadiness::total_pipelines);
    let reason = if total == 0 {
        "no render pipelines exist yet (is a camera drawing anything?)".to_owned()
    } else if pending > 0 {
        format!("{pending} of {total} pipelines still compiling")
    } else {
        format!(
            "the pipeline count ({total}) kept changing; a game that keeps making new              pipelines can pass a lower settle_frames"
        )
    };
    format!("wait_until_drawn: timed out: {reason}")
}

fn report_failed_pipelines(readiness: Option<&RenderReadiness>, status: &mut DriverStatus) {
    let failed = readiness.map_or(0, RenderReadiness::failed_pipelines);
    if failed > 0 {
        let noun = if failed == 1 { "pipeline" } else { "pipelines" };
        status.note_drawn_wait_failure(format!(
            "wait_until_drawn: {failed} {noun} failed to compile; see failed_pipelines in drive/status"
        ));
    }
}

fn apply_step(
    step: &DriverStep,
    injector: &mut InputInjector,
    status: &mut DriverStatus,
    commands: &mut Commands,
    blocking: &mut RealInputBlocking,
    update_window_cursor_position: bool,
) -> Result<(), InjectionError> {
    match step {
        DriverStep::KeyDown { key, text } => {
            injector.key(*key, text.as_deref(), ButtonState::Pressed)?;
            status.note_key_down(*key);
        }
        DriverStep::KeyUp { key } => {
            injector.key(*key, None, ButtonState::Released)?;
            status.note_key_up(*key);
        }
        DriverStep::MouseMove { position } => {
            injector.move_cursor(*position, status.cursor(), update_window_cursor_position)?;
            status.set_cursor(*position);
        }
        DriverStep::MouseDown { button } => {
            injector.mouse_button(*button, ButtonState::Pressed)?;
            status.note_button_down(*button);
        }
        DriverStep::MouseUp { button } => {
            injector.mouse_button(*button, ButtonState::Released)?;
            status.note_button_up(*button);
        }
        DriverStep::Scroll { unit, x, y } => injector.scroll(*unit, *x, *y)?,
        DriverStep::Touch {
            phase,
            position,
            id,
        } => {
            if *phase == TouchPhase::Started {
                refuse_held_touch(status, *id)?;
            }
            injector.touch(*phase, *position, *id)?;
            status.note_touch(*phase, *id, *position);
        }
        DriverStep::Pinch { delta } => injector.pinch(*delta),
        DriverStep::Rotate { delta } => injector.rotate(*delta),
        DriverStep::Pan { delta } => injector.pan(*delta),
        DriverStep::DoubleTap => injector.double_tap(),
        DriverStep::Window(action) => queue_window_action(commands, *action),
        DriverStep::Focus { focused } => {
            injector.focus(*focused)?;
            status.note_injected_focus(*focused);
        }
        DriverStep::FileDrag(action) => {
            injector.file_drag_and_drop(action.clone())?;
            match action {
                FileDragAction::Hover(path) => status.note_file_hover(&path.to_string_lossy()),
                FileDragAction::Drop(_) | FileDragAction::HoverCancel => {
                    status.note_file_hover_ended();
                }
            }
        }
        DriverStep::Ime(action) => {
            injector.ime(action.clone())?;
            match action {
                ImeAction::Enable => status.note_ime_enabled(),
                ImeAction::Disable => status.note_ime_disabled(),
                ImeAction::Preedit { value, .. } => status.note_ime_preedit(value),
                ImeAction::Commit(_) => status.note_ime_commit(),
            }
        }
        DriverStep::Clipboard(action) => queue_clipboard_action(commands, action.clone()),
        DriverStep::RealInput { blocked } => blocking.set_blocked(*blocked),
        DriverStep::OnFailure(mode) => status.failure_mode = *mode,
        DriverStep::RemoteCall { method, parameters } => {
            queue_remote_call(commands, method.clone(), parameters.clone());
        }
        DriverStep::SetSeed(seed) => queue_set_seed(commands, *seed),
        DriverStep::Time(action) => queue_time_action(commands, *action),
        DriverStep::State { operation, path } => {
            queue_state_operation(commands, *operation, path.clone());
        }
        DriverStep::TouchDrag { .. }
        | DriverStep::Gamepad { .. }
        | DriverStep::ReleaseAll
        | DriverStep::EndFrame
        | DriverStep::GroupStep { .. }
        | DriverStep::ResolveTargets(_)
        | DriverStep::WaitFrames(_)
        | DriverStep::WaitSeconds(_)
        | DriverStep::WaitUntilDrawn { .. }
        | DriverStep::WaitUntil { .. }
        | DriverStep::Quit
        | DriverStep::Screenshot { .. }
        | DriverStep::Check { .. }
        | DriverStep::Log { .. }
        | DriverStep::ReadCheck { .. }
        | DriverStep::BeginCommand(_)
        | DriverStep::EndCommand
        | DriverStep::BeginSteppedFrames
        | DriverStep::EndSteppedFrames => {}
    }
    Ok(())
}

/// Fails a finger start on an id that is already held, naming the lowest free id.
fn refuse_held_touch(status: &DriverStatus, id: u64) -> Result<(), InjectionError> {
    let is_held = |candidate: u64| {
        status
            .held_touches
            .iter()
            .any(|touch| touch.id == candidate)
    };
    if !is_held(id) {
        return Ok(());
    }
    let free_id = (0..).find(|candidate| !is_held(*candidate)).unwrap_or(id);
    Err(InjectionError::TouchAlreadyHeld { id, free_id })
}

/// Runs one step of a `touch_drag`. The finger is chosen at the start and kept in the queue until
/// the drag ends, so a drag that failed to start never touches a held finger.
fn apply_drag_touch(
    phase: TouchPhase,
    position: Vec2,
    requested_id: Option<u64>,
    injector: &mut InputInjector,
    status: &mut DriverStatus,
    queue: &mut DriverQueue,
) -> Result<(), InjectionError> {
    if phase == TouchPhase::Started {
        queue.set_drag_finger(DragFinger::Idle);
        // With no requested id, finger 0 when it is free, as it is the lowest id.
        let id = requested_id.unwrap_or_else(|| {
            (0..)
                .find(|candidate| {
                    status
                        .held_touches
                        .iter()
                        .all(|touch| touch.id != *candidate)
                })
                .unwrap_or(0)
        });
        refuse_held_touch(status, id)?;
        injector.touch(phase, position, id)?;
        status.note_touch(phase, id, position);
        queue.set_drag_finger(DragFinger::Active(id));
        // Set at the start step, which runs inside the command, so the result carries it.
        status.note_command_value(serde_json::json!({ "id": id }));
        return Ok(());
    }
    if let DragFinger::Active(id) = queue.drag_finger() {
        injector.touch(phase, position, id)?;
        status.note_touch(phase, id, position);
    }
    if phase == TouchPhase::Ended {
        queue.set_drag_finger(DragFinger::Idle);
    }
    Ok(())
}

fn release_everything_held(
    injectors: &mut DriverInjectors,
    status: &mut DriverStatus,
) -> Result<(), InjectionError> {
    // First, because it cannot fail and so is never skipped by an error below.
    injectors.gamepad.release_all();
    let result = release_held_input(&mut injectors.input, status);
    if result.is_err() {
        // The only failure is a missing primary window, so no release can ever be delivered.
        // Forgetting the holds keeps `drive/status` honest and lets the next `release_all` succeed.
        status.held_keys.clear();
        status.held_buttons.clear();
        status.held_touches.clear();
        status.hovered_file = None;
        status.ime_enabled = false;
        status.ime_preedit_open = false;
        status.injected_focus = None;
    }
    result
}

// Each item leaves its list only after its release was written.
fn release_held_input(
    injector: &mut InputInjector,
    status: &mut DriverStatus,
) -> Result<(), InjectionError> {
    while let Some(key) = status.held_keys.first().copied() {
        injector.key(key, None, ButtonState::Released)?;
        status.note_key_up(key);
    }
    while let Some(button) = status.held_buttons.first().copied() {
        injector.mouse_button(button, ButtonState::Released)?;
        status.note_button_up(button);
    }
    while let Some(touch) = status.held_touches.first().copied() {
        let position = Vec2::from(touch.position);
        injector.touch(TouchPhase::Canceled, position, touch.id)?;
        status.note_touch(TouchPhase::Canceled, touch.id, position);
    }
    release_window_state(injector, status)
}

// Undoes an injected file hover, IME state, and focus. Like the held lists, each tracker is
// cleared only after its release was written.
fn release_window_state(
    injector: &mut InputInjector,
    status: &mut DriverStatus,
) -> Result<(), InjectionError> {
    if status.hovered_file.is_some() {
        injector.file_drag_and_drop(FileDragAction::HoverCancel)?;
        status.note_file_hover_ended();
    }
    if status.ime_preedit_open {
        injector.ime(ImeAction::Preedit {
            value: String::new(),
            cursor: None,
        })?;
        status.note_ime_preedit("");
    }
    if status.ime_enabled {
        injector.ime(ImeAction::Disable)?;
        status.note_ime_disabled();
    }
    if let Some(injected) = status.injected_focus {
        let real = injector.real_window_focused()?;
        if real != injected {
            injector.focus(real)?;
        }
        status.injected_focus = None;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use bevy::{
        ecs::message::Messages,
        input::InputPlugin,
        picking::{
            PickingPlugin,
            input::PointerInputPlugin,
            pointer::{PointerAction, PointerId, PointerInput},
        },
        window::{FileDragAndDrop, Ime, WindowEvent, WindowFocused},
    };

    use super::*;
    use crate::{
        checks::{exit_for_failures, register_driver_check_in_world},
        commands::parse_command_text,
        gamepad_injection::DriverGamepadPlugin,
        injection::DriverWindowEventPlugin,
        real_input::DriverRealInputPlugin,
        status::{CommandOutcome, LogEntry},
        steps::SourcedCommand,
        text_script::parse_marked_text_line,
    };

    fn window_app(window: Window) -> (App, Entity) {
        let mut app = App::new();
        app.add_plugins((
            InputPlugin,
            DriverRealInputPlugin,
            DriverExecutorPlugin,
            DriverGamepadPlugin,
            DriverWindowEventPlugin,
        ))
        .add_message::<WindowEvent>()
        .insert_resource(DriverSettings {
            port: None,
            script_path: None,
            update_window_cursor_position: false,
            off_screen_for_scripts: false,
            allow_failed_pipelines: false,
        });
        let window_entity = app.world_mut().spawn((window, PrimaryWindow)).id();
        (app, window_entity)
    }

    // Every command ends its frame, so one update runs exactly one command.
    fn run_command(app: &mut App, text: &str) {
        let command = parse_command_text(text).expect("command should parse");
        app.world_mut()
            .resource_mut::<DriverQueue>()
            .enqueue_commands(&[command]);
        app.update();
    }

    fn written<MessageType: Message + Clone>(app: &App) -> Vec<MessageType> {
        let messages = app.world().resource::<Messages<MessageType>>();
        messages.get_cursor().read(messages).cloned().collect()
    }

    #[test]
    fn focus_writes_the_message_but_leaves_the_window_component_alone() {
        let (mut app, window) = window_app(Window {
            focused: false,
            ..default()
        });
        run_command(&mut app, r#"{"command":"focus","focused":true}"#);

        let expected = WindowFocused {
            window,
            focused: true,
        };
        assert_eq!(written::<WindowFocused>(&app), vec![expected.clone()]);
        assert_eq!(
            written::<WindowEvent>(&app),
            vec![WindowEvent::WindowFocused(expected)]
        );
        let component = app.world().get::<Window>(window).expect("window exists");
        assert!(!component.focused);
    }

    /// Every `PointerInput` that picking wrote in `First`, with whether the pointer's entity
    /// existed at that moment.
    #[derive(Resource, Default)]
    struct PickedInputs(Vec<(PointerInput, bool)>);

    fn record_picked_inputs(
        mut inputs: MessageReader<PointerInput>,
        pointers: Query<&PointerId>,
        mut recorded: ResMut<PickedInputs>,
    ) {
        for input in inputs.read() {
            let pointer_exists = pointers.iter().any(|pointer| *pointer == input.pointer_id);
            recorded.0.push((input.clone(), pointer_exists));
        }
    }

    // The real picking plugins, so the test fails if the executor runs after picking reads.
    fn picking_app() -> App {
        let (mut app, _window) = window_app(Window::default());
        app.add_plugins((PickingPlugin, PointerInputPlugin))
            .init_resource::<PickedInputs>()
            .add_systems(
                First,
                record_picked_inputs.in_set(PickingSystems::PostInput),
            );
        app
    }

    #[test]
    fn picking_sees_a_driven_cursor_move_in_the_same_update() {
        let mut app = picking_app();
        run_command(&mut app, r#"{"command":"mouse_move","x":10,"y":20}"#);

        let recorded = &app.world().resource::<PickedInputs>().0;
        assert_eq!(recorded.len(), 1, "{recorded:?}");
        let (input, _) = &recorded[0];
        assert_eq!(input.pointer_id, PointerId::Mouse);
        assert_eq!(input.location.position, Vec2::new(10.0, 20.0));
    }

    #[test]
    fn picking_sees_a_move_and_a_release_from_a_same_frame_group_in_one_update() {
        let mut app = picking_app();
        run_command(&mut app, r#"{"command":"mouse_down"}"#);
        app.world_mut().resource_mut::<PickedInputs>().0.clear();
        run_command(
            &mut app,
            r#"{"command":"same_frame","steps":[
                {"command":"mouse_move","x":40,"y":50},{"command":"mouse_up"}]}"#,
        );

        // This proves both inputs arrive in one update, move first. It does not prove which
        // target the release hits.
        let recorded = &app.world().resource::<PickedInputs>().0;
        let moved = recorded.iter().position(|(input, _)| {
            matches!(input.action, PointerAction::Move { .. })
                && input.location.position == Vec2::new(40.0, 50.0)
        });
        let released = recorded
            .iter()
            .position(|(input, _)| matches!(input.action, PointerAction::Release(_)));
        assert!(
            moved
                .zip(released)
                .is_some_and(|(moved, released)| moved < released),
            "{recorded:?}"
        );
    }

    #[test]
    fn picking_releases_a_driven_touch_while_its_pointer_still_exists() {
        let mut app = picking_app();
        run_command(
            &mut app,
            r#"{"command":"touch","phase":"started","x":3,"y":4,"id":5}"#,
        );
        run_command(
            &mut app,
            r#"{"command":"touch","phase":"ended","x":3,"y":4,"id":5}"#,
        );

        let recorded = &app.world().resource::<PickedInputs>().0;
        let release = recorded.iter().find(|(input, _)| {
            input.pointer_id == PointerId::Touch(5)
                && matches!(input.action, PointerAction::Release(_))
        });
        assert!(
            release.is_some_and(|(_, pointer_exists)| *pointer_exists),
            "{recorded:?}"
        );
    }

    #[test]
    fn resize_changes_the_logical_size() {
        let (mut app, window) = window_app(Window::default());
        run_command(&mut app, r#"{"command":"resize","width":800,"height":600}"#);

        let resolution = &app
            .world()
            .get::<Window>(window)
            .expect("window exists")
            .resolution;
        assert_eq!((resolution.width(), resolution.height()), (800.0, 600.0));
    }

    #[test]
    fn file_drop_writes_the_path_for_the_primary_window() {
        let (mut app, window) = window_app(Window::default());
        run_command(
            &mut app,
            r#"{"command":"file_drop","path":"assets/level.txt"}"#,
        );

        let expected = FileDragAndDrop::DroppedFile {
            window,
            path_buf: PathBuf::from("assets/level.txt"),
        };
        assert_eq!(written::<FileDragAndDrop>(&app), vec![expected.clone()]);
        assert_eq!(
            written::<WindowEvent>(&app),
            vec![WindowEvent::FileDragAndDrop(expected)]
        );
    }

    #[test]
    fn ime_commit_and_preedit_write_ime_messages() {
        let (mut app, window) = window_app(Window::default());
        run_command(
            &mut app,
            r#"{"command":"ime_preedit","text":"に","cursor":[0,3]}"#,
        );
        run_command(&mut app, r#"{"command":"ime_commit","text":"日本"}"#);

        assert_eq!(
            written::<Ime>(&app),
            vec![
                Ime::Preedit {
                    window,
                    value: "に".to_owned(),
                    cursor: Some((0, 3))
                },
                Ime::Commit {
                    window,
                    value: "日本".to_owned()
                }
            ]
        );
    }

    #[test]
    fn clipboard_set_without_a_clipboard_records_the_error() {
        let (mut app, _window) = window_app(Window::default());
        run_command(&mut app, r#"{"command":"clipboard_set","text":"hello"}"#);

        assert_eq!(
            app.world().resource::<DriverStatus>().errors,
            vec![
                "clipboard_set: the game has no ClipboardPlugin, so the clipboard cannot be set"
                    .to_owned()
            ]
        );
        assert_eq!(
            app.world()
                .resource::<DriverStatus>()
                .clipboard_operations_failed,
            1
        );
    }

    #[derive(Resource, Default)]
    struct Counter(u32);

    fn counting_check(mut counter: ResMut<Counter>) -> u32 {
        counter.0 += 1;
        counter.0
    }

    fn not_ready_check() -> Result<u32> {
        Err("not ready".into())
    }

    fn name_entry_check() -> &'static str {
        "NameEntry"
    }

    fn wait_until_app() -> App {
        let (mut app, _window) = window_app(Window::default());
        app.init_resource::<Counter>();
        register_driver_check_in_world(app.world_mut(), "count".to_owned(), counting_check);
        register_driver_check_in_world(app.world_mut(), "state".to_owned(), name_entry_check);
        app
    }

    // Wall-clock waits need real time to pass, so each update sleeps a little.
    fn update_until_idle(app: &mut App) {
        for _ in 0..200 {
            app.update();
            if app.world().resource::<DriverQueue>().is_idle() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("the queue never became idle");
    }

    fn enqueue(app: &mut App, text: &str) {
        let command = parse_command_text(text).expect("command should parse");
        app.world_mut()
            .resource_mut::<DriverQueue>()
            .enqueue_commands(&[command]);
    }

    #[test]
    fn wait_until_passes_after_a_few_polls_and_records_one_result() {
        let mut app = wait_until_app();
        enqueue(
            &mut app,
            r#"{"command":"wait_until","check":"count","at_least":3}"#,
        );
        update_until_idle(&mut app);

        assert_eq!(app.world().resource::<Counter>().0, 3);
        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.checks_failed, 0);
        assert_eq!(status.checks.len(), 1);
        assert!(status.checks[0].passed);
        assert_eq!(status.checks[0].value, Some(serde_json::json!(3)));
        assert!(status.errors.is_empty());
    }

    #[test]
    fn wait_until_without_a_comparison_ends_on_the_first_value() {
        let mut app = wait_until_app();
        enqueue(&mut app, r#"{"command":"wait_until","check":"state"}"#);
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.checks.len(), 1);
        assert!(status.checks[0].passed);
        assert_eq!(status.checks_failed, 0);
    }

    #[test]
    fn wait_until_timeout_names_the_comparison_and_the_last_value() {
        let mut app = wait_until_app();
        enqueue(
            &mut app,
            r#"{"command":"wait_until","check":"state","equals":"Playing","timeout_seconds":0.05}"#,
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.checks_failed, 1);
        assert_eq!(status.checks.len(), 1);
        assert_eq!(
            status.checks[0].message.as_deref(),
            Some(r#"wait_until state == "Playing": timed out after 0.05s; last value "NameEntry""#)
        );
        assert_eq!(status.checks[0].value, Some(serde_json::json!("NameEntry")));
        assert_eq!(
            status.errors,
            vec![
                r#"wait_until state == "Playing": timed out after 0.05s; last value "NameEntry""#
                    .to_owned()
            ]
        );
    }

    #[test]
    fn wait_until_timeout_reports_the_last_error_when_the_check_only_errored() {
        let mut app = wait_until_app();
        register_driver_check_in_world(app.world_mut(), "not_ready".to_owned(), not_ready_check);
        enqueue(
            &mut app,
            r#"{"command":"wait_until","check":"not_ready","timeout_seconds":0.05}"#,
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.checks_failed, 1);
        assert_eq!(status.checks.len(), 1);
        assert_eq!(
            status.checks[0].message.as_deref(),
            Some("wait_until not_ready: timed out after 0.05s; last error: not ready")
        );
        assert_eq!(status.checks[0].value, None);
    }

    #[test]
    fn wait_until_fails_at_once_for_an_unknown_check_name() {
        let mut app = wait_until_app();
        enqueue(
            &mut app,
            r#"{"command":"wait_until","check":"stat","equals":"Playing","timeout_seconds":60}"#,
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.checks_failed, 1);
        assert_eq!(status.checks.len(), 1);
        let message = status.checks[0].message.clone().unwrap_or_default();
        assert!(
            message.starts_with(
                r#"wait_until stat == "Playing": no check named "stat"; did you mean "state"? Registered checks: "#
            ),
            "{message}"
        );
        assert_eq!(status.errors, vec![message]);
    }

    #[test]
    fn a_running_wait_until_keeps_the_queue_busy_until_it_is_cleared() {
        let mut app = wait_until_app();
        enqueue(
            &mut app,
            r#"{"command":"wait_until","check":"count","equals":999,"timeout_seconds":60}"#,
        );
        for _ in 0..4 {
            app.update();
        }
        assert!(!app.world().resource::<DriverQueue>().is_idle());
        assert!(!app.world().resource::<DriverStatus>().idle);

        let stale = {
            let mut queue = app.world_mut().resource_mut::<DriverQueue>();
            let stale = queue.begin_check_wait(
                Instant::now(),
                "count".to_owned(),
                serde_json::Value::Null,
                None,
                1.0,
            );
            queue.clear_and_release_all();
            stale
        };
        update_until_idle(&mut app);
        let runs_before = app.world().resource::<Counter>().0;
        crate::checks::queue_check_wait_evaluation(&mut app.world_mut().commands(), stale);
        app.world_mut().flush();
        for _ in 0..3 {
            app.update();
        }
        assert_eq!(app.world().resource::<Counter>().0, runs_before);
        let status = app.world().resource::<DriverStatus>();
        assert!(status.idle);
        assert!(status.checks.is_empty());
        assert_eq!(status.checks_failed, 0);
    }

    #[test]
    fn window_events_without_a_primary_window_record_an_error() {
        let (mut app, window) = window_app(Window::default());
        app.world_mut().despawn(window);
        run_command(&mut app, r#"{"command":"focus","focused":true}"#);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.errors.len(), 1);
        assert_eq!(status.inputs_failed, 1);
    }

    // Each line is a `.drive` text line; a script source gives them line numbers, `drive/send`
    // does not.
    fn enqueue_lines(app: &mut App, source: &str, lines: &[&str]) -> Vec<u64> {
        let commands: Vec<SourcedCommand> = lines
            .iter()
            .enumerate()
            .map(|(index, line)| {
                let parsed = parse_marked_text_line(line)
                    .expect("line should parse")
                    .expect("line should hold a command");
                SourcedCommand {
                    source: source.to_owned(),
                    line: (source != "drive/send").then_some(index + 1),
                    text: (*line).to_owned(),
                    always: parsed.always,
                    command: parsed.command,
                }
            })
            .collect();
        app.world_mut()
            .resource_mut::<DriverQueue>()
            .enqueue_sourced_commands(commands)
    }

    // `enqueue_lines` reads `.drive` text, which cannot write a `same_frame` group.
    fn enqueue_json(app: &mut App, texts: &[&str]) {
        let commands: Vec<crate::commands::DriverCommand> = texts
            .iter()
            .map(|text| parse_command_text(text).expect("command should parse"))
            .collect();
        app.world_mut()
            .resource_mut::<DriverQueue>()
            .enqueue_commands(&commands);
    }

    fn outcomes(status: &DriverStatus) -> Vec<(u64, CommandOutcome)> {
        status
            .results
            .iter()
            .map(|result| (result.id, result.outcome))
            .collect()
    }

    fn held_touch_ids(app: &App) -> Vec<u64> {
        let status = app.world().resource::<DriverStatus>();
        status.held_touches.iter().map(|touch| touch.id).collect()
    }

    // Runs the queued drag one frame at a time and returns the held ids once a second finger
    // shows up, or after the drag when none did.
    fn held_ids_during_drag(app: &mut App) -> Vec<u64> {
        for _ in 0..200 {
            app.update();
            let held = held_touch_ids(app);
            if held.len() > 1 {
                return held;
            }
            if app.world().resource::<DriverQueue>().is_idle() {
                return held;
            }
        }
        panic!("the queue never became idle");
    }

    #[test]
    fn a_touch_drag_without_an_id_uses_the_lowest_free_finger_and_keeps_finger_zero() {
        let (mut app, _window) = window_app(Window::default());
        enqueue_lines(
            &mut app,
            "drive/send",
            &["touch started [100, 100]", "touch_drag [10, 10] [20, 20]"],
        );
        assert_eq!(held_ids_during_drag(&mut app), vec![0, 1]);
        update_until_idle(&mut app);
        assert_eq!(held_touch_ids(&app), vec![0]);
        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.inputs_failed, 0, "{:?}", status.errors);
    }

    #[test]
    fn a_touch_drag_without_an_id_uses_finger_zero_when_nothing_is_held() {
        let (mut app, _window) = window_app(Window::default());
        enqueue_lines(
            &mut app,
            "drive/send",
            &[
                "touch_drag [10, 10] [20, 20]",
                "touch_drag [10, 10] [20, 20]",
            ],
        );
        let mut seen = Vec::new();
        for _ in 0..200 {
            app.update();
            for id in held_touch_ids(&app) {
                if !seen.contains(&id) {
                    seen.push(id);
                }
            }
            if app.world().resource::<DriverQueue>().is_idle() {
                break;
            }
        }
        assert_eq!(seen, vec![0]);
        assert!(held_touch_ids(&app).is_empty());
        assert_eq!(app.world().resource::<DriverStatus>().inputs_failed, 0);
    }

    #[test]
    fn starting_a_held_finger_fails_and_injects_nothing() {
        let (mut app, _window) = window_app(Window::default());
        enqueue_lines(
            &mut app,
            "drive/send",
            &[
                "on_failure continue",
                "touch started [100, 100]",
                "touch started [5, 5]",
                "touch_drag [10, 10] [20, 20] id=0",
            ],
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.inputs_failed, 2, "{:?}", status.errors);
        let message = "touch id 0 is already held; give this command another id, such as id=1";
        assert!(
            status.errors.iter().all(|error| error.contains(message)),
            "{:?}",
            status.errors
        );
        assert_eq!(status.held_touches.len(), 1);
        assert_eq!(status.held_touches[0].position, [100.0, 100.0]);
    }

    #[test]
    fn a_same_frame_group_can_start_and_end_the_same_finger() {
        let (mut app, _window) = window_app(Window::default());
        enqueue_json(
            &mut app,
            &[r#"{"command":"same_frame","steps":[
                    {"command":"touch","phase":"started","x":3,"y":4,"id":2},
                    {"command":"touch","phase":"ended","x":3,"y":4,"id":2}]}"#],
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.inputs_failed, 0, "{:?}", status.errors);
        assert!(status.held_touches.is_empty());
    }

    #[test]
    fn a_failed_step_names_its_position_and_drops_the_rest_of_the_group() {
        let (mut app, _window) = window_app(Window::default());
        enqueue_json(
            &mut app,
            &[
                r#"{"command":"on_failure","action":"continue"}"#,
                r#"{"command":"touch","phase":"started","x":100,"y":100}"#,
                r#"{"command":"same_frame","steps":[
                    {"command":"mouse_move","x":1,"y":2},
                    {"command":"touch","phase":"started","x":5,"y":5,"id":0},
                    {"command":"mouse_move","x":77,"y":88}]}"#,
            ],
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.inputs_failed, 1, "{:?}", status.errors);
        assert!(
            status
                .errors
                .iter()
                .all(|error| error.contains("same_frame step 2: touch id 0 is already held")),
            "{:?}",
            status.errors
        );
        assert_eq!(status.cursor(), Some(Vec2::new(1.0, 2.0)));
        assert_eq!(status.held_touches.len(), 1);
    }

    #[test]
    fn a_stopped_drag_leaves_no_remembered_finger() {
        let (mut app, _window) = window_app(Window::default());
        enqueue_lines(
            &mut app,
            "drive/send",
            &["touch started [100, 100]", "touch_drag [10, 10] [20, 20]"],
        );
        assert_eq!(held_ids_during_drag(&mut app), vec![0, 1]);
        app.world_mut()
            .resource_mut::<DriverQueue>()
            .clear_and_release_all();
        update_until_idle(&mut app);
        assert!(held_touch_ids(&app).is_empty());
        enqueue_lines(&mut app, "drive/send", &["touch_drag [10, 10] [20, 20]"]);
        let mut seen = Vec::new();
        for _ in 0..200 {
            app.update();
            for id in held_touch_ids(&app) {
                if !seen.contains(&id) {
                    seen.push(id);
                }
            }
            if app.world().resource::<DriverQueue>().is_idle() {
                break;
            }
        }
        assert_eq!(seen, vec![0]);
    }

    #[test]
    fn a_touch_drag_reports_the_finger_it_used_as_its_result_value() {
        let (mut app, _window) = window_app(Window::default());
        enqueue_lines(
            &mut app,
            "drive/send",
            &[
                "touch started [100, 100]",
                "touch_drag [10, 10] [20, 20]",
                "touch_drag [10, 10] [20, 20] id=5",
            ],
        );
        update_until_idle(&mut app);
        let status = app.world().resource::<DriverStatus>();
        let values: Vec<_> = status
            .results
            .iter()
            .map(|result| result.value.clone())
            .collect();
        assert_eq!(
            values,
            vec![
                None,
                Some(serde_json::json!({ "id": 1 })),
                Some(serde_json::json!({ "id": 5 }))
            ]
        );
    }

    #[test]
    fn a_touch_drag_skips_to_the_lowest_free_finger_and_a_refusal_names_it() {
        let (mut app, _window) = window_app(Window::default());
        enqueue_lines(
            &mut app,
            "drive/send",
            &[
                "on_failure continue",
                "touch started [100, 100]",
                "touch started [100, 100] id=2",
                "touch_drag [10, 10] [20, 20]",
            ],
        );
        let mut seen = Vec::new();
        for _ in 0..200 {
            app.update();
            for id in held_touch_ids(&app) {
                if !seen.contains(&id) {
                    seen.push(id);
                }
            }
            if app.world().resource::<DriverQueue>().is_idle() {
                break;
            }
        }
        seen.sort_unstable();
        assert_eq!(seen, vec![0, 1, 2]);
        assert_eq!(held_touch_ids(&app), vec![0, 2]);
        enqueue_lines(&mut app, "drive/send", &["touch started [5, 5] id=2"]);
        update_until_idle(&mut app);
        let status = app.world().resource::<DriverStatus>();
        assert!(
            status.errors.iter().any(|error| error.contains(
                "touch id 2 is already held; give this command another id, such as id=1"
            )),
            "{:?}",
            status.errors
        );
    }

    #[test]
    fn a_failed_touch_start_error_names_the_lowest_free_id() {
        let mut status = DriverStatus::default();
        status.note_touch(TouchPhase::Started, 0, Vec2::ZERO);
        status.note_touch(TouchPhase::Started, 1, Vec2::ZERO);
        let problem = refuse_held_touch(&status, 1).expect_err("finger 1 is held");
        assert_eq!(
            problem.to_string(),
            "touch id 1 is already held; give this command another id, such as id=2"
        );
        assert_eq!(refuse_held_touch(&status, 2), Ok(()));
    }

    #[test]
    fn a_failed_command_and_the_release_after_it_count_once() {
        let (mut app, window) = window_app(Window::default());
        app.add_message::<AppExit>();
        enqueue_lines(&mut app, "scripts/test.drive", &["key_down KeyA"]);
        update_until_idle(&mut app);
        app.world_mut().despawn(window);
        enqueue_lines(&mut app, "scripts/test.drive", &["key_up KeyA", "quit"]);
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.inputs_failed, 1, "{:?}", status.errors);
        assert_eq!(status.errors.len(), 2, "{:?}", status.errors);
        assert!(
            status.errors[1].starts_with("release_all: "),
            "{:?}",
            status.errors
        );
    }

    #[test]
    fn release_all_without_a_window_clears_the_held_lists_so_the_next_one_succeeds() {
        let (mut app, window) = window_app(Window::default());
        run_command(&mut app, r#"{"command":"key_down","key":"KeyA"}"#);
        run_command(&mut app, r#"{"command":"mouse_down","button":"Left"}"#);
        assert!(!app.world().resource::<DriverStatus>().held_keys.is_empty());
        app.world_mut().despawn(window);

        run_command(&mut app, r#"{"command":"release_all"}"#);
        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.errors.len(), 1, "{:?}", status.errors);
        assert!(status.held_keys.is_empty());
        assert!(status.held_buttons.is_empty());
        assert!(status.held_touches.is_empty());

        run_command(&mut app, r#"{"command":"release_all"}"#);
        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.errors.len(), 1, "{:?}", status.errors);
    }

    #[test]
    fn release_all_without_a_window_clears_the_window_state_trackers() {
        let (mut app, window) = window_app(Window::default());
        run_command(&mut app, r#"{"command":"file_hover","path":"a.txt"}"#);
        run_command(&mut app, r#"{"command":"ime_enable"}"#);
        run_command(&mut app, r#"{"command":"ime_preedit","text":"ab"}"#);
        run_command(&mut app, r#"{"command":"focus","focused":false}"#);
        app.world_mut().despawn(window);

        run_command(&mut app, r#"{"command":"release_all"}"#);
        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.errors.len(), 1, "{:?}", status.errors);
        assert_eq!(status.hovered_file, None);
        assert!(!status.ime_enabled);
        assert!(!status.ime_preedit_open);
        assert_eq!(status.injected_focus, None);

        run_command(&mut app, r#"{"command":"release_all"}"#);
        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.errors.len(), 1, "{:?}", status.errors);
    }

    fn focused_window() -> Window {
        Window {
            focused: true,
            ..default()
        }
    }

    #[test]
    fn release_all_cancels_a_file_hover_but_not_a_dropped_file() {
        let (mut app, _window) = window_app(focused_window());
        run_command(&mut app, r#"{"command":"file_hover","path":"a.txt"}"#);
        assert_eq!(
            app.world()
                .resource::<DriverStatus>()
                .hovered_file
                .as_deref(),
            Some("a.txt")
        );
        run_command(&mut app, r#"{"command":"release_all"}"#);
        let messages = written::<FileDragAndDrop>(&app);
        assert!(
            matches!(
                messages.last(),
                Some(FileDragAndDrop::HoveredFileCanceled { .. })
            ),
            "{messages:?}"
        );
        assert_eq!(app.world().resource::<DriverStatus>().hovered_file, None);

        let (mut app, _window) = window_app(focused_window());
        run_command(&mut app, r#"{"command":"file_hover","path":"a.txt"}"#);
        run_command(&mut app, r#"{"command":"file_drop","path":"a.txt"}"#);
        assert_eq!(app.world().resource::<DriverStatus>().hovered_file, None);
        run_command(&mut app, r#"{"command":"release_all"}"#);
        let canceled = written::<FileDragAndDrop>(&app)
            .into_iter()
            .filter(|message| matches!(message, FileDragAndDrop::HoveredFileCanceled { .. }))
            .count();
        assert_eq!(canceled, 0);
    }

    #[test]
    fn release_all_ends_an_open_preedit_then_disables_the_editor() {
        let (mut app, _window) = window_app(focused_window());
        run_command(&mut app, r#"{"command":"ime_enable"}"#);
        run_command(&mut app, r#"{"command":"ime_preedit","text":"ab"}"#);
        app.world_mut().resource_mut::<Messages<Ime>>().clear();
        run_command(&mut app, r#"{"command":"release_all"}"#);

        let messages = written::<Ime>(&app);
        match messages.as_slice() {
            [Ime::Preedit { value, cursor, .. }, Ime::Disabled { .. }] => {
                assert!(value.is_empty());
                assert_eq!(*cursor, None);
            }
            other => panic!("unexpected messages: {other:?}"),
        }
        let status = app.world().resource::<DriverStatus>();
        assert!(!status.ime_enabled);
        assert!(!status.ime_preedit_open);
    }

    #[test]
    fn release_all_restores_the_real_focus_only_when_it_differs() {
        let (mut app, _window) = window_app(focused_window());
        run_command(&mut app, r#"{"command":"focus","focused":false}"#);
        assert_eq!(
            app.world().resource::<DriverStatus>().injected_focus,
            Some(false)
        );
        run_command(&mut app, r#"{"command":"release_all"}"#);
        let messages = written::<WindowFocused>(&app);
        assert!(
            matches!(messages.last(), Some(WindowFocused { focused: true, .. })),
            "{messages:?}"
        );
        assert_eq!(app.world().resource::<DriverStatus>().injected_focus, None);

        let (mut app, _window) = window_app(focused_window());
        run_command(&mut app, r#"{"command":"focus","focused":true}"#);
        app.world_mut()
            .resource_mut::<Messages<WindowFocused>>()
            .clear();
        run_command(&mut app, r#"{"command":"release_all"}"#);
        assert!(written::<WindowFocused>(&app).is_empty());
        assert_eq!(app.world().resource::<DriverStatus>().injected_focus, None);
    }

    fn hold_window_state(app: &mut App) {
        run_command(app, r#"{"command":"file_hover","path":"a.txt"}"#);
        run_command(app, r#"{"command":"ime_enable"}"#);
        run_command(app, r#"{"command":"focus","focused":false}"#);
    }

    fn assert_window_state_released(app: &App) {
        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.hovered_file, None);
        assert!(!status.ime_enabled);
        assert_eq!(status.injected_focus, None);
        let canceled = written::<FileDragAndDrop>(app)
            .into_iter()
            .any(|message| matches!(message, FileDragAndDrop::HoveredFileCanceled { .. }));
        assert!(canceled);
        let disabled = written::<Ime>(app)
            .into_iter()
            .any(|message| matches!(message, Ime::Disabled { .. }));
        assert!(disabled);
        let refocused = written::<WindowFocused>(app)
            .into_iter()
            .any(|message| message.focused);
        assert!(refocused);
    }

    #[test]
    fn clearing_the_queue_releases_the_window_state() {
        let (mut app, _window) = window_app(focused_window());
        hold_window_state(&mut app);
        app.world_mut()
            .resource_mut::<DriverQueue>()
            .clear_and_release_all();
        update_until_idle(&mut app);
        assert_window_state_released(&app);
    }

    #[test]
    fn stopping_after_a_failure_releases_the_window_state() {
        let (mut app, _window) = window_app(focused_window());
        hold_window_state(&mut app);
        let _skipped = app
            .world_mut()
            .resource_mut::<DriverQueue>()
            .stop_after_failure(false);
        update_until_idle(&mut app);
        assert_window_state_released(&app);
    }

    #[test]
    fn the_status_serializes_the_window_state_fields() {
        let mut status = DriverStatus::default();
        status.note_file_hover("a.txt");
        status.note_ime_enabled();
        status.note_injected_focus(false);
        let value = serde_json::to_value(&status).expect("status should serialize");
        assert_eq!(value["hovered_file"], "a.txt");
        assert_eq!(value["ime_enabled"], true);
        assert_eq!(value["injected_focus"], false);
        assert!(value.get("ime_preedit_open").is_none());
    }

    fn pause_state_after_step_frames(paused_before: bool) -> bool {
        let (mut app, _window) = window_app(Window::default());
        app.init_resource::<Time<bevy::time::Virtual>>();
        if paused_before {
            app.world_mut()
                .resource_mut::<Time<bevy::time::Virtual>>()
                .pause();
        }
        enqueue(&mut app, r#"{"command":"step_frames","frames":2}"#);
        update_until_idle(&mut app);
        app.world()
            .resource::<Time<bevy::time::Virtual>>()
            .is_paused()
    }

    #[test]
    fn step_frames_leaves_a_running_game_running_and_a_paused_game_paused() {
        assert!(!pause_state_after_step_frames(false));
        assert!(pause_state_after_step_frames(true));
    }

    #[test]
    fn input_without_a_primary_window_fails_the_command_and_the_quit_exits_with_an_error() {
        let (mut app, window) = window_app(Window::default());
        app.add_message::<AppExit>();
        app.world_mut().despawn(window);
        enqueue_lines(
            &mut app,
            "scripts/test.drive",
            &["key_tap Escape", "key_tap Space", "quit"],
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.inputs_failed, 1);
        assert_eq!(status.first_failed_script_line, Some(1));
        assert_eq!(
            outcomes(status),
            vec![
                (1, CommandOutcome::Failed),
                (2, CommandOutcome::Skipped),
                (3, CommandOutcome::Skipped)
            ]
        );
        assert!(
            status.errors[0].starts_with("scripts/test.drive:1: key_tap Escape: no primary window"),
            "{:?}",
            status.errors
        );
        assert_eq!(exit_for_failures(status), AppExit::error());
    }

    #[test]
    fn wait_until_drawn_without_a_renderer_fails_the_command() {
        let (mut app, _window) = window_app(Window::default());
        app.add_message::<AppExit>();
        enqueue_lines(
            &mut app,
            "scripts/test.drive",
            &["wait_until_drawn", "key_tap Escape"],
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.drawn_waits_failed, 1);
        assert_eq!(
            outcomes(status),
            vec![(1, CommandOutcome::Failed), (2, CommandOutcome::Skipped)]
        );
        assert!(
            status.errors[0].ends_with("the app has no renderer, so nothing is drawn"),
            "{:?}",
            status.errors
        );
        assert_eq!(exit_for_failures(status), AppExit::error());
    }

    #[test]
    fn a_failed_clipboard_set_fails_its_command() {
        let (mut app, _window) = window_app(Window::default());
        app.add_message::<AppExit>();
        enqueue_lines(
            &mut app,
            "scripts/test.drive",
            &[r#"clipboard_set "hello""#],
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.clipboard_operations_failed, 1);
        assert_eq!(outcomes(status), vec![(1, CommandOutcome::Failed)]);
        assert_eq!(exit_for_failures(status), AppExit::error());
    }

    #[test]
    fn a_failure_stops_the_script_skips_plain_commands_and_still_runs_always_commands() {
        let mut app = wait_until_app();
        app.add_message::<AppExit>();
        let ids = enqueue_lines(
            &mut app,
            "scripts/test.drive",
            &[
                "expect state == Playing",
                "expect state == NameEntry",
                "always expect count >= 1",
            ],
        );
        assert_eq!(ids, vec![1, 2, 3]);
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.errors.len(), 1);
        assert!(
            status.errors[0].starts_with("scripts/test.drive:1: expect state == Playing: "),
            "{:?}",
            status.errors
        );
        assert_eq!(
            outcomes(status),
            vec![
                (1, CommandOutcome::Failed),
                (2, CommandOutcome::Skipped),
                (3, CommandOutcome::Ok)
            ]
        );
        assert_eq!(status.results[1].line, Some(2));
        assert_eq!(
            status.results[1].message.as_deref(),
            Some("skipped after the failure at scripts/test.drive:1")
        );
        assert_eq!(status.commands_skipped, 1);
        assert_eq!(status.checks.len(), 2);
        // The script's own quit line, if it had one, was skipped, so the stop quits by itself.
        assert_eq!(written::<AppExit>(&app), vec![AppExit::error()]);
    }

    #[test]
    fn a_failure_over_send_names_the_command_id_and_does_not_quit() {
        let mut app = wait_until_app();
        app.add_message::<AppExit>();
        enqueue_lines(
            &mut app,
            "drive/send",
            &["expect state == Playing", "expect state == NameEntry"],
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert!(
            status.errors[0].starts_with("command 1: expect state == Playing: "),
            "{:?}",
            status.errors
        );
        assert_eq!(status.results[0].line, None);
        assert_eq!(
            status.results[1].message.as_deref(),
            Some("skipped after the failure at command 1")
        );
        assert!(written::<AppExit>(&app).is_empty());
    }

    #[test]
    fn a_send_failure_still_quits_when_a_launch_script_is_queued() {
        let mut app = wait_until_app();
        app.add_message::<AppExit>();
        enqueue_lines(&mut app, "drive/send", &["expect state == Playing"]);
        enqueue_lines(
            &mut app,
            "scripts/test.drive",
            &["expect state == NameEntry", "quit"],
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.commands_skipped, 2);
        assert_eq!(written::<AppExit>(&app), vec![AppExit::error()]);
    }

    #[test]
    fn a_failure_inside_an_always_command_keeps_the_appended_quit() {
        let mut app = wait_until_app();
        app.add_message::<AppExit>();
        enqueue_lines(&mut app, "scripts/test.drive", &["expect state == Playing"]);
        enqueue_lines(&mut app, "drive/send", &["always expect state == Playing"]);
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.checks_failed, 2);
        assert_eq!(written::<AppExit>(&app), vec![AppExit::error()]);
    }

    #[test]
    fn clearing_the_queue_forgets_a_failure_that_was_about_to_stop_it() {
        let mut app = wait_until_app();
        enqueue_lines(&mut app, "drive/send", &["expect state == Playing"]);
        // One frame ends the command's first barrier; the next queues the check.
        app.update();
        app.update();
        app.world_mut()
            .resource_mut::<DriverQueue>()
            .clear_and_release_all();
        app.world_mut()
            .resource_mut::<DriverStatus>()
            .note_cleared_commands(&[]);
        enqueue_lines(&mut app, "drive/send", &["expect state == NameEntry"]);
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.commands_skipped, 0);
        assert_eq!(status.results.last().map(|result| result.id), Some(2));
        assert_eq!(
            status.results.last().map(|result| result.outcome),
            Some(CommandOutcome::Ok)
        );
    }

    fn clear_like_drive_clear(app: &mut App) {
        let world = app.world_mut();
        let mut status = world.remove_resource::<DriverStatus>().expect("status");
        crate::remote::clear_queue(&mut status, &mut world.resource_mut::<DriverQueue>());
        world.insert_resource(status);
    }

    #[test]
    fn clearing_script_commands_still_quits_with_an_error_naming_the_clear() {
        let mut app = wait_until_app();
        app.add_message::<AppExit>();
        enqueue_lines(
            &mut app,
            "scripts/test.drive",
            &["key_down KeyA", "key_up KeyA", "key_down KeyB", "quit"],
        );
        clear_like_drive_clear(&mut app);
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.script_clears_failed, 1);
        assert_eq!(
            status.errors,
            vec!["drive/clear dropped 4 commands of scripts/test.drive".to_owned()]
        );
        assert_eq!(written::<AppExit>(&app), vec![AppExit::error()]);
    }

    #[test]
    fn clearing_only_the_added_end_of_script_quit_still_quits_with_success() {
        let mut app = wait_until_app();
        app.add_message::<AppExit>();
        app.world_mut()
            .resource_mut::<DriverQueue>()
            .enqueue_sourced_commands([SourcedCommand {
                source: "scripts/test.drive".to_owned(),
                line: None,
                text: "quit".to_owned(),
                always: true,
                command: crate::commands::DriverCommand::Quit {},
            }]);
        clear_like_drive_clear(&mut app);
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.script_clears_failed, 0);
        assert!(status.errors.is_empty(), "{:?}", status.errors);
        assert_eq!(written::<AppExit>(&app), vec![AppExit::Success]);
    }

    // Puts the app in the state after the executor popped a `quit` and began waiting for
    // screenshots: the quit command is running and the queue holds the quit wait.
    fn app_with_a_waiting_quit(source: &str, line: Option<usize>) -> App {
        let mut app = wait_until_app();
        app.add_message::<AppExit>();
        let origin = std::sync::Arc::new(crate::steps::CommandOrigin {
            id: 1,
            source: source.to_owned(),
            line,
            text: "quit".to_owned(),
            always: true,
            is_wait: false,
        });
        app.world_mut()
            .resource_mut::<DriverStatus>()
            .begin_command(origin);
        app.world_mut()
            .resource_mut::<DriverQueue>()
            .begin_quit_wait(std::time::Instant::now());
        app
    }

    #[test]
    fn clearing_during_the_added_end_of_script_quit_still_quits_with_success() {
        let mut app = app_with_a_waiting_quit("scripts/test.drive", None);
        clear_like_drive_clear(&mut app);
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.script_clears_failed, 0);
        assert!(status.errors.is_empty(), "{:?}", status.errors);
        assert_eq!(written::<AppExit>(&app), vec![AppExit::Success]);
    }

    #[test]
    fn clearing_during_an_explicit_script_quit_line_still_quits_with_success() {
        let mut app = app_with_a_waiting_quit("scripts/test.drive", Some(3));
        clear_like_drive_clear(&mut app);
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.script_clears_failed, 0);
        assert!(status.errors.is_empty(), "{:?}", status.errors);
        assert_eq!(written::<AppExit>(&app), vec![AppExit::Success]);
    }

    #[test]
    fn clearing_during_a_quit_sent_over_drive_send_cancels_it() {
        let mut app = app_with_a_waiting_quit(crate::remote::SEND_SOURCE, None);
        clear_like_drive_clear(&mut app);
        update_until_idle(&mut app);

        assert_eq!(
            app.world().resource::<DriverStatus>().script_clears_failed,
            0
        );
        assert!(written::<AppExit>(&app).is_empty());
    }

    #[test]
    fn clearing_a_quit_sent_over_drive_send_cancels_it() {
        let mut app = wait_until_app();
        app.add_message::<AppExit>();
        enqueue_lines(&mut app, "drive/send", &["quit"]);
        clear_like_drive_clear(&mut app);
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.script_clears_failed, 0);
        assert!(written::<AppExit>(&app).is_empty());
    }

    #[test]
    fn clearing_a_live_queue_without_a_script_does_not_quit() {
        let mut app = wait_until_app();
        app.add_message::<AppExit>();
        enqueue_lines(&mut app, "drive/send", &["key_down KeyA", "key_up KeyA"]);
        clear_like_drive_clear(&mut app);
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.script_clears_failed, 0);
        assert!(status.errors.is_empty(), "{:?}", status.errors);
        assert!(written::<AppExit>(&app).is_empty());
    }

    #[test]
    fn quit_waits_for_pending_screenshots() {
        let mut app = wait_until_app();
        app.add_message::<AppExit>();
        app.world_mut()
            .resource_mut::<DriverStatus>()
            .pending_screenshots
            .push("shot.png".to_owned());
        enqueue_lines(&mut app, "scripts/test.drive", &["quit"]);
        for _ in 0..10 {
            app.update();
        }
        assert!(written::<AppExit>(&app).is_empty());

        app.world_mut()
            .resource_mut::<DriverStatus>()
            .note_screenshot_saved(crate::status::SavedScreenshot {
                path: "shot.png".to_owned(),
                image_size: [1, 1],
                region: None,
                clipped: false,
            });
        update_until_idle(&mut app);
        assert_eq!(written::<AppExit>(&app), vec![AppExit::Success]);
    }

    #[test]
    fn on_failure_continue_keeps_running_after_a_failure() {
        let mut app = wait_until_app();
        app.add_message::<AppExit>();
        enqueue_lines(
            &mut app,
            "scripts/test.drive",
            &[
                "on_failure continue",
                "expect state == Playing",
                "expect state == NameEntry",
            ],
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(
            outcomes(status),
            vec![
                (1, CommandOutcome::Ok),
                (2, CommandOutcome::Failed),
                (3, CommandOutcome::Ok)
            ]
        );
        assert_eq!(status.commands_skipped, 0);
        assert_eq!(status.checks_failed, 1);
        assert!(written::<AppExit>(&app).is_empty());
    }

    #[test]
    fn on_failure_continue_expects_survives_a_failed_expect_but_not_a_failed_action() {
        let mut app = log_app();
        app.add_message::<AppExit>();
        enqueue_lines(
            &mut app,
            "scripts/test.drive",
            &[
                "on_failure continue_expects",
                "expect state == NameEntry",
                "expect state == Playing",
                r#"log "{nope}""#,
                "expect state == Playing",
            ],
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(
            outcomes(status),
            vec![
                (1, CommandOutcome::Ok),
                (2, CommandOutcome::Ok),
                (3, CommandOutcome::Failed),
                (4, CommandOutcome::Failed),
                (5, CommandOutcome::Skipped)
            ]
        );
        assert_eq!(status.commands_skipped, 1);
        assert_eq!(status.checks_failed, 1);
    }

    #[test]
    fn on_failure_stop_after_continue_stops_again() {
        let mut app = wait_until_app();
        app.add_message::<AppExit>();
        enqueue_lines(
            &mut app,
            "scripts/test.drive",
            &[
                "on_failure continue",
                "expect state == Playing",
                "on_failure stop",
                "expect state == Playing",
                "expect state == NameEntry",
            ],
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.commands_skipped, 1);
        assert_eq!(status.checks_failed, 2);
    }

    #[derive(Resource, Default)]
    struct FrameCount {
        frames: u32,
        key_frame: Option<u32>,
    }

    fn count_frame(mut counter: ResMut<FrameCount>, keys: Res<ButtonInput<KeyCode>>) {
        counter.frames += 1;
        if keys.just_pressed(KeyCode::KeyA) {
            counter.key_frame = Some(counter.frames);
        }
    }

    fn frame_check(counter: Res<FrameCount>) -> u32 {
        counter.frames
    }

    fn frame_app() -> App {
        let mut app = log_app();
        app.init_resource::<FrameCount>()
            .add_systems(Update, count_frame);
        register_driver_check_in_world(app.world_mut(), "frame".to_owned(), frame_check);
        app
    }

    #[test]
    fn a_row_of_reads_sees_one_frame() {
        let mut app = frame_app();
        enqueue_lines(
            &mut app,
            "scripts/test.drive",
            &["read frame", "read frame", "read frame"],
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        let values: Vec<_> = status.results.iter().map(|result| &result.value).collect();
        assert_eq!(values.len(), 3);
        assert!(values[0].is_some());
        assert!(values.iter().all(|value| *value == values[0]));
    }

    #[test]
    fn a_failed_expect_in_a_row_skips_the_rest_of_the_row() {
        let mut app = frame_app();
        enqueue_lines(
            &mut app,
            "scripts/test.drive",
            &[
                "expect state == NameEntry",
                "expect state == Playing",
                "expect state == NameEntry",
            ],
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(
            outcomes(status),
            vec![
                (1, CommandOutcome::Ok),
                (2, CommandOutcome::Failed),
                (3, CommandOutcome::Skipped)
            ]
        );
        assert_eq!(status.checks.len(), 2);
        assert!(
            status.errors[0].starts_with("scripts/test.drive:2:"),
            "{:?}",
            status.errors
        );
    }

    #[test]
    fn a_row_of_expects_keeps_going_after_a_failure_in_continue_mode() {
        let mut app = frame_app();
        enqueue_lines(
            &mut app,
            "scripts/test.drive",
            &[
                "on_failure continue",
                "expect state == NameEntry",
                "expect state == Playing",
                "expect state == NameEntry",
            ],
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(
            outcomes(status),
            vec![
                (1, CommandOutcome::Ok),
                (2, CommandOutcome::Ok),
                (3, CommandOutcome::Failed),
                (4, CommandOutcome::Ok)
            ]
        );
        assert_eq!(status.commands_skipped, 0);
    }

    #[test]
    fn a_key_after_a_row_of_checks_is_pressed_on_the_next_frame() {
        let mut app = frame_app();
        enqueue_lines(
            &mut app,
            "scripts/test.drive",
            &[
                "expect state == NameEntry",
                "read frame",
                "expect state == NameEntry",
                "key_tap KeyA",
            ],
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        let read_frame = status.results[1]
            .value
            .as_ref()
            .and_then(Value::as_u64)
            .expect("the read recorded a frame");
        // A read runs before that frame's `Update`, so it sees the count of the frame before.
        let checks_frame = read_frame + 1;
        let key_frame = app.world().resource::<FrameCount>().key_frame;
        assert_eq!(key_frame.map(u64::from), Some(checks_frame + 1));
    }

    #[test]
    fn a_log_and_a_read_in_a_row_of_expects_run_in_the_same_frame() {
        let mut app = frame_app();
        enqueue_lines(
            &mut app,
            "scripts/test.drive",
            &[
                "expect state == NameEntry",
                r#"log "frame {frame}""#,
                "read frame",
                "expect frame >= 1",
            ],
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        let read_frame = status.results[2]
            .value
            .as_ref()
            .and_then(Value::as_u64)
            .expect("the read recorded a frame");
        assert_eq!(status.notes[0].text, format!("frame {read_frame}"));
        assert_eq!(status.commands_skipped, 0);
        assert_eq!(status.checks_failed, 0);
    }

    #[derive(Resource)]
    struct GameExitsNow(AppExit);

    fn game_exits(wanted: Res<GameExitsNow>, mut exits: MessageWriter<AppExit>) {
        exits.write(wanted.0.clone());
    }

    fn script_app(lines: &[&str]) -> App {
        let mut app = wait_until_app();
        app.add_message::<AppExit>();
        app.add_systems(Update, game_exits.run_if(resource_exists::<GameExitsNow>));
        enqueue_lines(&mut app, "t.drive", lines);
        app.world_mut().resource_mut::<DriverStatus>().script_loaded = Some("t.drive".to_owned());
        app
    }

    #[test]
    fn a_game_exit_during_a_script_line_becomes_code_three_and_names_the_running_line() {
        let mut app = script_app(&["wait_frames 3", "wait_frames 3", "quit"]);
        app.update();
        app.insert_resource(GameExitsNow(AppExit::Success));
        app.update();

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(
            status.errors,
            vec![
                "the game exited before the script finished; running line: t.drive:1 (exiting with \
                 code 3)"
                    .to_owned()
            ]
        );
        assert_eq!(
            written::<AppExit>(&app),
            vec![AppExit::Success, AppExit::from_code(3)]
        );
    }

    #[test]
    fn a_game_error_exit_comes_before_the_driver_code_so_bevy_keeps_it() {
        let mut app = script_app(&["wait_frames 3", "wait_frames 3", "quit"]);
        app.update();
        app.insert_resource(GameExitsNow(AppExit::from_code(7)));
        app.update();

        let exits = written::<AppExit>(&app);
        assert_eq!(exits.first(), Some(&AppExit::from_code(7)));
    }

    #[test]
    fn the_drivers_own_quit_is_not_reported_as_the_game_exiting() {
        let mut app = script_app(&["wait_frames 1", "quit"]);
        update_until_idle(&mut app);
        assert_eq!(written::<AppExit>(&app), vec![AppExit::Success]);
        assert!(app.world().resource::<DriverStatus>().errors.is_empty());
    }

    #[test]
    fn a_game_exit_after_the_script_reached_quit_is_left_alone() {
        let mut app = script_app(&["quit"]);
        app.world_mut().resource_mut::<DriverStatus>().quit_reached = true;
        app.insert_resource(GameExitsNow(AppExit::Success));
        app.update();
        assert_eq!(written::<AppExit>(&app), vec![AppExit::Success]);
    }

    #[test]
    fn a_game_exit_without_a_launch_script_is_left_alone() {
        let mut app = script_app(&["wait_frames 3", "quit"]);
        app.world_mut().resource_mut::<DriverStatus>().script_loaded = None;
        app.insert_resource(GameExitsNow(AppExit::Success));
        app.update();
        assert_eq!(written::<AppExit>(&app), vec![AppExit::Success]);
    }

    fn position_check() -> [f64; 2] {
        [13.12, 3.25]
    }

    fn log_app() -> App {
        let mut app = wait_until_app();
        app.add_message::<AppExit>();
        register_driver_check_in_world(app.world_mut(), "position".to_owned(), position_check);
        register_driver_check_in_world(app.world_mut(), "not_ready".to_owned(), not_ready_check);
        app
    }

    #[test]
    fn a_log_fills_values_without_touching_the_checks() {
        let mut app = log_app();
        enqueue_lines(
            &mut app,
            "scripts/test.drive",
            &[
                r#"log "{state} at {position}, count {count}, {{literal}}""#,
                "quit",
            ],
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(
            status.notes,
            vec![LogEntry {
                id: 1,
                source: "scripts/test.drive".to_owned(),
                line: Some(1),
                text: "NameEntry at [13.12,3.25], count 1, {literal}".to_owned()
            }]
        );
        assert!(status.checks.is_empty());
        assert_eq!(status.checks_failed, 0);
        assert!(status.errors.is_empty());
        assert_eq!(written::<AppExit>(&app), vec![AppExit::Success]);
    }

    #[test]
    fn a_check_that_errors_is_written_inline_and_the_log_passes() {
        let mut app = log_app();
        enqueue_lines(&mut app, "drive/send", &[r#"log "value {not_ready}""#]);
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.notes[0].text, "value {not_ready: error: not ready}");
        assert_eq!(status.notes[0].line, None);
        assert_eq!(outcomes(status), vec![(1, CommandOutcome::Ok)]);
        assert!(status.errors.is_empty());
        assert_eq!(status.checks_failed, 0);
    }

    #[test]
    fn a_log_naming_an_unknown_check_fails_like_expect_without_counting_a_check() {
        let mut app = log_app();
        enqueue_lines(
            &mut app,
            "scripts/test.drive",
            &[r#"log "{nope}""#, "expect state == NameEntry"],
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert!(status.notes.is_empty());
        assert_eq!(
            outcomes(status),
            vec![(1, CommandOutcome::Failed), (2, CommandOutcome::Skipped)]
        );
        assert_eq!(status.errors.len(), 1);
        assert!(
            status.errors[0].starts_with(
                r#"scripts/test.drive:1: log "{nope}": no check named "nope"; registered checks: "#
            ),
            "{:?}",
            status.errors
        );
        assert_eq!(status.checks_failed, 0);
        assert!(status.checks.is_empty());
        assert_eq!(written::<AppExit>(&app), vec![AppExit::error()]);
    }

    #[test]
    fn a_read_records_the_value_without_touching_the_checks() {
        let mut app = log_app();
        enqueue_lines(
            &mut app,
            "scripts/test.drive",
            &["read position", "read state", "quit"],
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(
            status.results[0].value,
            Some(serde_json::json!([13.12, 3.25]))
        );
        assert_eq!(status.results[0].outcome, CommandOutcome::Ok);
        assert_eq!(status.results[0].message, None);
        assert_eq!(
            status.results[1].value,
            Some(serde_json::json!("NameEntry"))
        );
        assert!(status.checks.is_empty());
        assert_eq!(status.checks_failed, 0);
        assert_eq!(status.reads_failed, 0);
        assert!(status.errors.is_empty());
        assert_eq!(written::<AppExit>(&app), vec![AppExit::Success]);
    }

    #[test]
    fn a_read_of_a_check_that_errors_is_ok_with_an_error_message_and_no_value() {
        let mut app = log_app();
        enqueue_lines(&mut app, "drive/send", &["read not_ready"]);
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(outcomes(status), vec![(1, CommandOutcome::Ok)]);
        assert_eq!(status.results[0].value, None);
        assert_eq!(
            status.results[0].message.as_deref(),
            Some("error: not ready")
        );
        assert_eq!(status.reads_failed, 0);
        assert!(status.errors.is_empty());
    }

    #[test]
    fn a_read_of_an_unknown_check_fails_and_counts_in_reads_failed() {
        let mut app = log_app();
        enqueue_lines(&mut app, "drive/send", &["read nope"]);
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(outcomes(status), vec![(1, CommandOutcome::Failed)]);
        assert_eq!(status.results[0].value, None);
        assert_eq!(status.reads_failed, 1);
        assert_eq!(status.checks_failed, 0);
        assert!(status.checks.is_empty());
        assert_eq!(status.errors.len(), 1);
        assert!(
            status.errors[0].starts_with(r#"command 1: read nope: no check named "nope""#),
            "{:?}",
            status.errors
        );
        assert_eq!(crate::checks::exit_for_failures(status), AppExit::error());
    }

    // A game with save and load hooks that both return `outcome`, or with no hooks at all.
    fn state_app(outcome: Option<Result<(), String>>) -> App {
        let mut app = log_app();
        if let Some(outcome) = outcome {
            let save_outcome = outcome.clone();
            let save = app
                .world_mut()
                .register_system(move |In(_path): In<PathBuf>| save_outcome.clone());
            let load = app
                .world_mut()
                .register_system(move |In(_path): In<PathBuf>| outcome.clone());
            app.insert_resource(crate::state_handlers::DriverStateHandlers {
                save: Some(save),
                load: Some(load),
            });
        }
        app
    }

    #[test]
    fn a_failed_load_or_save_counts_stops_the_script_and_exits_with_an_error() {
        for command in ["load_state", "save_state"] {
            let line = format!("{command} slot.json");
            let expected_error = format!("{line}: handler failed: no such file");
            let mut app = state_app(Some(Err("no such file".to_owned())));
            enqueue_lines(
                &mut app,
                "scripts/test.drive",
                &[line.as_str(), "expect state == NameEntry"],
            );
            update_until_idle(&mut app);

            let status = app.world().resource::<DriverStatus>();
            assert_eq!(status.state_operations_failed, 1);
            assert_eq!(status.checks_failed, 0);
            assert!(status.state_operations.is_empty());
            assert_eq!(
                outcomes(status),
                vec![(1, CommandOutcome::Failed), (2, CommandOutcome::Skipped)]
            );
            assert_eq!(
                status.results[0].message.as_deref(),
                Some("handler failed: no such file")
            );
            assert_eq!(
                status.errors,
                vec![format!("scripts/test.drive:1: {expected_error}")]
            );
            assert_eq!(status.first_failed_script_line, Some(1));
            assert_eq!(crate::checks::exit_for_failures(status), AppExit::error());
            assert_eq!(written::<AppExit>(&app), vec![AppExit::error()]);
        }
    }

    #[test]
    fn a_load_without_hooks_counts_and_stops_the_script() {
        let mut app = state_app(None);
        enqueue_lines(
            &mut app,
            "scripts/test.drive",
            &["load_state slot.json", "expect state == NameEntry"],
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.state_operations_failed, 1);
        assert_eq!(
            outcomes(status),
            vec![(1, CommandOutcome::Failed), (2, CommandOutcome::Skipped)]
        );
        assert_eq!(
            status.results[0].message.as_deref(),
            Some("no load system registered: call add_save_hooks")
        );
    }

    #[test]
    fn a_hook_that_cannot_run_counts_and_stops_the_script() {
        for command in ["load_state", "save_state"] {
            let mut app = state_app(Some(Ok(())));
            let handlers = *app
                .world()
                .resource::<crate::state_handlers::DriverStateHandlers>();
            for handler in [handlers.save, handlers.load].into_iter().flatten() {
                app.world_mut()
                    .unregister_system(handler)
                    .expect("the hook was registered");
            }
            let line = format!("{command} slot.json");
            enqueue_lines(
                &mut app,
                "scripts/test.drive",
                &[line.as_str(), "expect state == NameEntry"],
            );
            update_until_idle(&mut app);

            let status = app.world().resource::<DriverStatus>();
            assert_eq!(status.state_operations_failed, 1);
            assert_eq!(
                outcomes(status),
                vec![(1, CommandOutcome::Failed), (2, CommandOutcome::Skipped)]
            );
            assert!(
                status.results[0]
                    .message
                    .as_deref()
                    .is_some_and(|message| message.starts_with("cannot run handler: ")),
                "{:?}",
                status.results[0].message
            );
            assert_eq!(written::<AppExit>(&app), vec![AppExit::error()]);
        }
    }

    #[test]
    fn clearing_the_queue_keeps_a_state_failure_and_the_error_exit() {
        let mut app = state_app(Some(Err("no such file".to_owned())));
        enqueue_lines(&mut app, "drive/send", &["load_state slot.json"]);
        update_until_idle(&mut app);
        let mut queue = DriverQueue::default();
        queue.clear_and_release_all();
        let mut status = app.world_mut().resource_mut::<DriverStatus>();
        status.synchronize_with_queue(&queue);
        assert_eq!(status.state_operations_failed, 1);
        assert_eq!(crate::checks::exit_for_failures(&status), AppExit::error());
    }

    #[test]
    fn a_failed_load_over_send_counts_and_skips_the_next_command() {
        let mut app = state_app(Some(Err("no such file".to_owned())));
        enqueue_lines(
            &mut app,
            "drive/send",
            &["load_state slot.json", "expect state == NameEntry"],
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.state_operations_failed, 1);
        assert_eq!(
            status.errors,
            vec!["command 1: load_state slot.json: handler failed: no such file".to_owned()]
        );
        assert_eq!(status.commands_skipped, 1);
    }

    #[test]
    fn a_successful_load_and_save_count_nothing_and_let_the_script_go_on() {
        let mut app = state_app(Some(Ok(())));
        enqueue_lines(
            &mut app,
            "scripts/test.drive",
            &[
                "load_state slot.json",
                "save_state slot.json",
                "expect state == NameEntry",
            ],
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(status.state_operations_failed, 0);
        assert_eq!(
            status.state_operations,
            vec!["loaded slot.json".to_owned(), "saved slot.json".to_owned()]
        );
        assert_eq!(
            outcomes(status),
            vec![
                (1, CommandOutcome::Ok),
                (2, CommandOutcome::Ok),
                (3, CommandOutcome::Ok)
            ]
        );
        assert!(status.errors.is_empty());
        assert_eq!(crate::checks::exit_for_failures(status), AppExit::Success);
    }

    #[test]
    fn a_log_after_a_failure_is_skipped_unless_marked_always() {
        let mut app = log_app();
        enqueue_lines(
            &mut app,
            "scripts/test.drive",
            &[
                "expect state == Playing",
                r#"log "plain""#,
                r#"always log "kept""#,
            ],
        );
        update_until_idle(&mut app);

        let status = app.world().resource::<DriverStatus>();
        assert_eq!(
            outcomes(status),
            vec![
                (1, CommandOutcome::Failed),
                (2, CommandOutcome::Skipped),
                (3, CommandOutcome::Ok)
            ]
        );
        assert_eq!(status.notes.len(), 1);
        assert_eq!(status.notes[0].text, "kept");
        assert_eq!(status.checks_failed, 1);
    }

    #[test]
    fn log_values_are_strings_unquoted_and_everything_else_compact_json() {
        assert_eq!(log_value_text(&serde_json::json!("Playing")), "Playing");
        assert_eq!(log_value_text(&serde_json::json!(5)), "5");
        assert_eq!(
            log_value_text(&serde_json::json!([13.12, 3.25])),
            "[13.12,3.25]"
        );
        assert_eq!(
            log_value_text(&serde_json::json!({"a": [true, null]})),
            r#"{"a":[true,null]}"#
        );
    }
}
