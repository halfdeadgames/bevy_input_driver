//! Observable driver state, served by `drive/status`.

use bevy::{
    input::{keyboard::KeyCode, mouse::MouseButton, touch::TouchPhase},
    log::error,
    math::Vec2,
    prelude::{Resource, World},
};
use serde::Serialize;

use crate::{
    checks::CheckResult,
    remote_call::{RemoteCallError, failure_message},
    render_readiness::{FailedPipeline, RenderReadiness},
    steps::DriverQueue,
};

const MAXIMUM_RECORDED_ERRORS: usize = 50;
const MAXIMUM_RECORDED_STATE_OPERATIONS: usize = 50;
const MAXIMUM_RECORDED_CHECKS: usize = 50;

const MAXIMUM_RECORDED_SCREENSHOT_REGIONS: usize = 50;

/// A saved screenshot that was cropped to a region.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScreenshotRegion {
    /// Where the file was written.
    pub path: String,
    /// The region kept as `[x, y, width, height]` in logical pixels, after padding and clipping to
    /// the window.
    pub region: [f32; 4],
    /// Width and height of the saved file in pixels.
    pub image: [u32; 2],
    /// True when padding or the node reached outside the window and the region was cut to fit.
    pub clipped: bool,
}

/// A finger the driver put down and has not lifted.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct HeldTouch {
    /// Finger identifier.
    pub id: u64,
    /// Last logical position, used when the touch is canceled.
    pub position: [f32; 2],
}

/// What the driver has done and what it is still doing.
#[derive(Resource, Debug, Default, Serialize)]
pub struct DriverStatus {
    /// Frames the executor has run.
    pub frame_count: u64,
    /// Steps still waiting in the queue.
    pub queue_length: usize,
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
    /// Screenshot paths requested but not yet written.
    pub pending_screenshots: Vec<String>,
    /// Screenshot paths written successfully.
    pub screenshots_saved: Vec<String>,
    /// The latest 50 saved screenshots that were cropped to a region, oldest first. Older entries
    /// are dropped here; `screenshots_saved` keeps every path.
    pub screenshot_regions: Vec<ScreenshotRegion>,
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
}

/// Logs an error and records it in [`DriverStatus`] from code that only has the world.
pub fn record_error_in_world(world: &mut World, message: String) {
    match world.get_resource_mut::<DriverStatus>() {
        Some(mut status) => status.record_error(message),
        None => error!("input driver: {message}"),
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
}

impl DriverStatus {
    /// Records an `expect` result, dropping the oldest past 50. A failure also counts in
    /// [`DriverStatus::checks_failed`] and is added to [`DriverStatus::errors`].
    pub fn note_check_result(&mut self, result: CheckResult) {
        let error = (!result.passed).then(|| {
            let reason = result.message.as_deref().unwrap_or("failed");
            format!("expect {}: {reason}", result.check)
        });
        self.store_check_result(result, error);
    }

    /// Records a `wait_until` result like [`DriverStatus::note_check_result`], except that a
    /// failure adds its message to [`DriverStatus::errors`] as it is, because the message already
    /// starts with `wait_until` and names the check.
    pub fn note_wait_until_result(&mut self, result: CheckResult) {
        let error = (!result.passed).then(|| {
            result
                .message
                .clone()
                .unwrap_or_else(|| format!("wait_until {}: failed", result.check))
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
    /// Counts a command whose target could not be resolved in [`DriverStatus::targets_failed`]
    /// and adds `message` to [`DriverStatus::errors`].
    pub fn note_target_failure(&mut self, message: String) {
        self.targets_failed += 1;
        self.record_error(message);
    }
}

impl DriverStatus {
    /// Counts a failed `remote` command in [`DriverStatus::remote_calls_failed`] and adds
    /// `remote <method>: <error>` to [`DriverStatus::errors`], with control characters escaped
    /// and cut to 1000 characters.
    pub fn note_remote_call_failure(&mut self, method: &str, error: &RemoteCallError) {
        self.remote_calls_failed += 1;
        self.record_error(failure_message(method, error));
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
    }

    /// Logs an error and keeps it in [`DriverStatus::errors`], dropping the oldest past 50.
    pub fn record_error(&mut self, message: impl Into<String>) {
        let message = message.into();
        error!("input driver: {message}");
        self.errors.push(message);
        let excess = self.errors.len().saturating_sub(MAXIMUM_RECORDED_ERRORS);
        self.errors.drain(..excess);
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

    /// Records a finished screenshot and removes one matching pending entry.
    pub fn note_screenshot_saved(&mut self, path: &str) {
        self.remove_one_pending_screenshot(path);
        self.screenshots_saved.push(path.to_owned());
    }

    /// Records a finished screenshot like [`DriverStatus::note_screenshot_saved`] and keeps what
    /// region it was cropped to, dropping the oldest past 50.
    pub fn note_region_screenshot_saved(&mut self, saved: ScreenshotRegion) {
        self.note_screenshot_saved(&saved.path);
        self.screenshot_regions.push(saved);
        let excess = self
            .screenshot_regions
            .len()
            .saturating_sub(MAXIMUM_RECORDED_SCREENSHOT_REGIONS);
        self.screenshot_regions.drain(..excess);
    }

    /// Removes one matching screenshot from the pending list after it failed.
    pub fn note_screenshot_failed(&mut self, path: &str, problem: &str) {
        self.remove_one_pending_screenshot(path);
        self.record_error(format!("screenshot {path}: {problem}"));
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

#[cfg(test)]
mod tests {
    use super::*;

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
        status.note_screenshot_saved("a.png");
        assert_eq!(status.pending_screenshots, vec!["a.png".to_owned()]);
        status.note_screenshot_failed("a.png", "disk full");
        assert!(status.pending_screenshots.is_empty());
        assert_eq!(status.screenshots_saved, vec!["a.png".to_owned()]);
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
