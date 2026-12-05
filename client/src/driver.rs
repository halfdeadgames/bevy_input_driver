//! The `Driver`: a running game and the calls that drive it.

use std::fmt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Number, Value, json};

use crate::command::{Check, Command};
use crate::error::DriverError;
use crate::exit::GameExit;
use crate::non_finite::checked_value;
use crate::process::{GameProcess, Launch, TempFolder, deadline_after, pick_free_port};
use crate::reply::{FinishedCommand, Outcome, RpcFailure, WaitReply, parse_queued_ids};
use crate::reply::{parse_wait_reply, parse_wait_timeout, status_is_ready};
use crate::rpc::{DEFAULT_CALL_TIMEOUT, Rpc};
use crate::value::{CheckValue, CommandOutput, Screenshot};

/// The game method that queues commands.
const SEND_METHOD: &str = "drive/send";
/// The game method that replies when commands have finished.
const WAIT_METHOD: &str = "drive/wait";
/// The game method that reports the driver's state.
const STATUS_METHOD: &str = "drive/status";
/// How long one `drive/wait` call lasts in the game. Short, so a dead game is noticed quickly.
const WAIT_SLICE_SECONDS: f64 = 0.5;
/// How often the readiness check looks at the game while it starts.
const READY_POLL_INTERVAL: Duration = Duration::from_millis(250);
/// The time limit of the HTTP call that asks the game to quit.
const QUIT_CALL_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a quitting game has to exit before it is killed.
const QUIT_WAIT: Duration = Duration::from_secs(5);
/// How long a failed HTTP call waits to see whether the game process ended.
const EXIT_GRACE: Duration = Duration::from_millis(1500);
/// How long a screenshot file may take to appear after its command finished.
const SCREENSHOT_FILE_WAIT: Duration = Duration::from_secs(5);

/// What a `wait_until` command was waiting for, to word its timeout.
struct WaitContext {
    check: String,
    condition: String,
    timeout: Duration,
}

/// How `Driver::shutdown` ended the game.
enum Shutdown {
    /// The driver does not own a game process.
    NotOwned,
    /// The game exited by itself in this way.
    Exited(GameExit),
    /// The game did not exit in time and was killed.
    Killed,
}

/// A game that failed to become ready, and whether it ended by itself while starting.
struct StartupFailure {
    error: DriverError,
    exited_early: bool,
}

/// A connection to a running game, usually one this driver started.
///
/// Dropping a driver that started its game always shuts the game down: it sends `quit`, waits
/// up to 5 seconds, then kills it. This also happens when the test panicked.
///
/// ```no_run
/// use bevy_input_driver_client::{Command, Driver, DriverError, Launch, Target};
///
/// # fn main() -> Result<(), DriverError> {
/// let mut driver = Driver::launch(Launch::binary("target/debug/my_game"))?;
/// driver.send(Command::WaitForFirstFrame)?;
/// driver.send(Command::Click(Target::named("New Game")))?;
/// # Ok(())
/// # }
/// ```
pub struct Driver {
    rpc: Rpc,
    process: Option<GameProcess>,
    // Only a driver that attached with `connect` owns a folder itself; a launched game's folder
    // belongs to its `GameProcess`.
    own_folder: Option<TempFolder>,
    next_index: usize,
    screenshot_count: u32,
    last_screenshot: Option<PathBuf>,
    quit_sent: bool,
}

impl fmt::Debug for Driver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Driver")
            .field("port", &self.rpc.port())
            .field("owns_game", &self.process.is_some())
            .field("commands_sent", &self.next_index)
            .finish_non_exhaustive()
    }
}

impl Driver {
    fn with_process(process: GameProcess, port: u16) -> Self {
        Self {
            rpc: Rpc::new(port, DEFAULT_CALL_TIMEOUT),
            process: Some(process),
            own_folder: None,
            next_index: 0,
            screenshot_count: 0,
            last_screenshot: None,
            quit_sent: false,
        }
    }

    /// Starts the game, waits until it has drawn its first frame, and returns a driver that owns
    /// it. If `fixed_time_step` was set, the step is applied before this returns.
    ///
    /// When the port was left at 0 and the game ends by itself before it was ready, for example
    /// because another program took the port, the launch is tried once more on a new port.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::Launch`] when the program cannot start, ends early, or is not ready
    /// within the startup timeout, and also, before anything starts, when the launch was made
    /// [`without_remote`](Launch::without_remote). The error carries the end of the game's log.
    pub fn launch(launch: Launch) -> Result<Self, DriverError> {
        if !launch.remote {
            return Err(DriverError::launch(
                "a driver talks to the game over its remote-control port, but this launch uses \
                 without_remote(). Drop without_remote(), or use GameProcess for a script-only run",
            ));
        }
        let attempts = if launch.port == 0 { 2 } else { 1 };
        let mut last_error = None;
        for _ in 0..attempts {
            let port = if launch.port == 0 {
                pick_free_port()?
            } else {
                launch.port
            };
            let mut process = GameProcess::spawn_on_port(&launch, Some(port))?;
            match Self::wait_until_ready(&mut process, port, launch.startup_timeout) {
                Ok(()) => return Self::finish_launch(process, port, &launch),
                Err(failure) if failure.exited_early => last_error = Some(failure.error),
                Err(failure) => return Err(failure.error),
            }
        }
        Err(last_error.unwrap_or_else(|| DriverError::launch("the game did not start")))
    }

    fn finish_launch(
        process: GameProcess,
        port: u16,
        launch: &Launch,
    ) -> Result<Self, DriverError> {
        let mut driver = Self::with_process(process, port);
        if let Some(step) = launch.fixed_time_step {
            driver.send(Command::TimeFixedStep(step))?;
            // The step is part of the launch, not one of the commands the caller sent.
            driver.next_index = 0;
        }
        Ok(driver)
    }

    fn wait_until_ready(
        process: &mut GameProcess,
        port: u16,
        timeout: Duration,
    ) -> Result<(), StartupFailure> {
        let not_early = |error: DriverError| StartupFailure {
            error,
            exited_early: false,
        };
        let mut rpc = Rpc::new(port, QUIT_CALL_TIMEOUT);
        let started = Instant::now();
        loop {
            if let Ok(status) = rpc.call(STATUS_METHOD, Value::Null)
                && status_is_ready(&status, process.id())
            {
                return Ok(());
            }
            if let Some(exit) = process
                .wait_timeout(READY_POLL_INTERVAL)
                .map_err(not_early)?
            {
                return Err(StartupFailure {
                    error: DriverError::Launch {
                        reason: format!("the game {exit} before it was ready"),
                        log_tail: process.log_tail(),
                    },
                    exited_early: true,
                });
            }
            if started.elapsed() >= timeout {
                return Err(not_early(DriverError::Launch {
                    reason: format!(
                        "the game was not ready after {}. It must answer on port {} and draw its \
                         first frame; raise startup_timeout if it needs longer",
                        crate::error::format_seconds(timeout),
                        port
                    ),
                    log_tail: process.log_tail(),
                }));
            }
        }
    }

    /// Attaches to a game that already runs and listens on this port. The driver does not own
    /// the game: dropping it leaves the game running.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::Connection`] when nothing answers on the port, and
    /// [`DriverError::Launch`] when the temp folder for screenshots cannot be created.
    pub fn connect(port: u16) -> Result<Self, DriverError> {
        let folder = TempFolder::create()?;
        let mut driver = Self {
            rpc: Rpc::new(port, DEFAULT_CALL_TIMEOUT),
            process: None,
            own_folder: Some(folder),
            next_index: 0,
            screenshot_count: 0,
            last_screenshot: None,
            quit_sent: false,
        };
        driver.status()?;
        Ok(driver)
    }

    /// The port the game listens on.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.rpc.port()
    }

    /// The game's log file, or none for a driver that attached with [`Driver::connect`].
    #[must_use]
    pub fn log_path(&self) -> Option<&Path> {
        self.process.as_ref().map(GameProcess::log_path)
    }

    /// The path of the last screenshot taken with [`Driver::screenshot`].
    #[must_use]
    pub fn last_screenshot(&self) -> Option<&Path> {
        self.last_screenshot.as_deref()
    }

    /// The game's `drive/status` reply, as JSON.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::GameExited`] when the game ended, [`DriverError::Connection`] when
    /// it cannot be reached, and [`DriverError::Protocol`] when it answers with something else.
    pub fn status(&mut self) -> Result<Value, DriverError> {
        match self.rpc.call(STATUS_METHOD, Value::Null) {
            Ok(status) => Ok(status),
            Err(failure) => Err(self.error_from(failure)),
        }
    }

    /// Sends one command and waits until the game has finished it.
    ///
    /// The driver stays usable after a failed command. [`Command::Quit`] returns once the game
    /// process has exited.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::InvalidCommand`], before anything is sent, when the command holds a
    /// non-finite number (NaN or infinity) or a `WaitUntil` timeout that is zero or above 3600
    /// seconds. Returns [`DriverError::CommandFailed`] when the game refuses, fails, or skips the
    /// command. Returns [`DriverError::GameExited`] when the game process ends first,
    /// [`DriverError::Timeout`] when the command takes too long, and
    /// [`DriverError::Connection`] or [`DriverError::Protocol`] when the game cannot be reached
    /// or answers wrongly.
    pub fn send(&mut self, command: Command) -> Result<CommandOutput, DriverError> {
        if let Some(reason) = command.problem() {
            return Err(DriverError::InvalidCommand { reason });
        }
        let index = self.next_index;
        self.next_index += 1;
        let text = command.to_string();
        let failed = |reason: String| DriverError::CommandFailed {
            index,
            command: text.clone(),
            reason,
        };
        let wait = match &command {
            Command::WaitUntil { check, timeout } => Some(WaitContext {
                check: check.name().to_owned(),
                condition: check.condition_text(),
                timeout: *timeout,
            }),
            _ => None,
        };
        let queued = match self.rpc.call(SEND_METHOD, command.to_json()) {
            Ok(queued) => queued,
            Err(RpcFailure::Remote { message, .. }) => return Err(failed(message)),
            // The game may exit while it answers a quit; the process wait decides the result.
            Err(RpcFailure::Connection(_) | RpcFailure::TimedOut)
                if matches!(command, Command::Quit) =>
            {
                return self.finish_quit(index, text);
            }
            Err(failure) => return Err(self.error_from(failure)),
        };
        let id = match parse_queued_ids(&queued).map_err(DriverError::protocol)?[..] {
            [id] => id,
            _ => {
                return Err(DriverError::protocol(format!(
                    "drive/send queued something other than one command for {text}: {queued}"
                )));
            }
        };
        if matches!(command, Command::Quit) {
            return self.finish_quit(index, text);
        }
        let limit = command.time_limit();
        let deadline = deadline_after(limit);
        loop {
            if let Some(error) = self.exited_error()? {
                return Err(error);
            }
            let parameters = json!({ "ids": [id], "timeout_seconds": WAIT_SLICE_SECONDS });
            let reply = match self.rpc.call(WAIT_METHOD, parameters) {
                Ok(reply) => Some(reply),
                // A slow but living game is still working; only the command's own deadline and
                // the process check at the top of the loop end the wait.
                Err(RpcFailure::TimedOut) => None,
                Err(failure) => return Err(self.error_from(failure)),
            };
            if let Some(reply) = reply {
                match parse_wait_reply(&reply, id).map_err(DriverError::protocol)? {
                    WaitReply::Finished(finished) => {
                        return Self::output_of(index, text, wait.as_ref(), finished);
                    }
                    WaitReply::Missing(reason) => {
                        return Err(DriverError::protocol(format!(
                            "the game no longer has the result of {text}: {reason}"
                        )));
                    }
                    WaitReply::Pending => {}
                }
            }
            if Instant::now() >= deadline {
                return Err(DriverError::Timeout {
                    what: format!("command {index} ({text}) to finish"),
                    after: limit,
                });
            }
        }
    }

    fn finish_quit(&mut self, index: usize, text: String) -> Result<CommandOutput, DriverError> {
        self.quit_sent = true;
        if let Some(process) = self.process.as_mut() {
            let waited = Duration::from_secs(10);
            if process.wait_timeout(waited)?.is_none() {
                return Err(DriverError::Timeout {
                    what: "the game to exit after the quit command".to_owned(),
                    after: waited,
                });
            }
        }
        Ok(CommandOutput {
            index,
            command: text,
            value: None,
            message: None,
        })
    }

    fn output_of(
        index: usize,
        command: String,
        wait: Option<&WaitContext>,
        finished: FinishedCommand,
    ) -> Result<CommandOutput, DriverError> {
        match finished.outcome {
            Outcome::Ok => Ok(CommandOutput {
                index,
                command,
                value: finished.value,
                message: finished.message,
            }),
            Outcome::Failed => {
                if let Some(wait) = wait
                    && let Some(timeout) = finished.message.as_deref().and_then(parse_wait_timeout)
                {
                    return Err(DriverError::CheckTimedOut {
                        check: wait.check.clone(),
                        condition: wait.condition.clone(),
                        last_value: timeout.last_value,
                        after: wait.timeout,
                        note: timeout.note,
                    });
                }
                Err(DriverError::CommandFailed {
                    index,
                    command,
                    reason: finished
                        .message
                        .unwrap_or_else(|| "the game gave no reason".to_owned()),
                })
            }
            Outcome::Skipped => Err(DriverError::CommandFailed {
                index,
                command,
                reason: finished.message.unwrap_or_else(|| {
                    "the game skipped it because an earlier command failed".to_owned()
                }),
            }),
        }
    }

    /// Reads a check's current value.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::CommandFailed`] when no check has this name or the check returned
    /// an error, and the other errors of [`Driver::send`].
    pub fn check(&mut self, name: &str) -> Result<CheckValue, DriverError> {
        self.read_check(name, Command::Read(name.to_owned()))
    }

    /// Reads a check's current value, giving the check this input.
    ///
    /// ```no_run
    /// # use bevy_input_driver_client::{Driver, DriverError};
    /// # use serde_json::json;
    /// # fn demo(mut driver: Driver) -> Result<(), DriverError> {
    /// let points = driver.check_with("resource", json!({"type": "Score", "path": ".points"}))?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::InvalidCommand`], before anything is sent, when the arguments hold
    /// a NaN or infinity or cannot be turned into JSON. Returns [`DriverError::CommandFailed`]
    /// when no check has this name or the check returned an error, and the other errors of
    /// [`Driver::send`].
    pub fn check_with(
        &mut self,
        name: &str,
        arguments: impl Serialize,
    ) -> Result<CheckValue, DriverError> {
        let (arguments, problem) = checked_value("arguments", &arguments);
        if let Some(problem) = problem {
            return Err(DriverError::InvalidCommand {
                reason: problem.message("check_with"),
            });
        }
        let command = Command::ReadWith {
            check: name.to_owned(),
            arguments,
        };
        self.read_check(name, command)
    }

    fn read_check(&mut self, name: &str, command: Command) -> Result<CheckValue, DriverError> {
        let output = self.send(command)?;
        match output.value {
            Some(value) => Ok(CheckValue::new(name, value)),
            None => Err(DriverError::CommandFailed {
                index: output.index,
                command: output.command,
                reason: output
                    .message
                    .unwrap_or_else(|| "the check returned no value".to_owned()),
            }),
        }
    }

    /// Waits in the game until the check holds, for at most `timeout` of wall-clock time.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::CheckTimedOut`] when the check does not hold in time, with the
    /// last value the game saw, and the other errors of [`Driver::send`].
    pub fn wait_for(&mut self, check: Check, timeout: Duration) -> Result<(), DriverError> {
        self.send(Command::WaitUntil { check, timeout }).map(|_| ())
    }

    /// Saves a screenshot of the whole window into this driver's temp folder and returns once
    /// the file exists.
    ///
    /// The folder is removed when the driver is dropped, unless a panic is unwinding. To keep a
    /// screenshot, copy it or send `Command::Screenshot` with your own path.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Driver::send`], and [`DriverError::Timeout`] when the game said
    /// it finished but no file appeared.
    pub fn screenshot(&mut self) -> Result<Screenshot, DriverError> {
        self.screenshot_count += 1;
        let path = self
            .folder()
            .join(format!("screenshot_{:04}.png", self.screenshot_count));
        let output = self.send(Command::Screenshot {
            path: path.to_string_lossy().into_owned(),
            region: None,
        })?;
        let deadline = Instant::now() + SCREENSHOT_FILE_WAIT;
        while !path.exists() {
            if Instant::now() >= deadline {
                return Err(DriverError::Timeout {
                    what: format!("the screenshot file {} to appear", path.display()),
                    after: SCREENSHOT_FILE_WAIT,
                });
            }
            thread::sleep(Duration::from_millis(20));
        }
        self.last_screenshot = Some(path.clone());
        // The game records the status entry in the same step that writes the file. A failed
        // status read only leaves the size unknown.
        let image = self
            .status()
            .ok()
            .and_then(|status| saved_image_size(&status, &path.to_string_lossy()));
        Ok(Screenshot {
            path,
            details: output.into_value(),
            image,
        })
    }

    fn folder(&self) -> &Path {
        match (&self.process, &self.own_folder) {
            (Some(process), _) => process.folder(),
            (None, Some(folder)) => folder.path(),
            (None, None) => Path::new("."),
        }
    }

    /// Asks the game to quit and returns how it exited, killing it if it does not exit within 5
    /// seconds. Dropping a driver does the same, without the result.
    ///
    /// For a driver from [`Driver::connect`] this sends `quit` and returns `None`.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::Timeout`] when the game did not exit within 5 seconds and had to be
    /// killed, since a killed game has no exit code of its own. Returns [`DriverError::Launch`]
    /// when the game cannot be ended, and the errors of [`Driver::send`] for an attached driver.
    pub fn quit(mut self) -> Result<Option<GameExit>, DriverError> {
        match self.shutdown()? {
            Shutdown::Exited(exit) => Ok(Some(exit)),
            Shutdown::Killed => Err(DriverError::Timeout {
                what: "waiting for the game to exit after quit; it did not, so it was killed"
                    .to_owned(),
                after: QUIT_WAIT,
            }),
            Shutdown::NotOwned => self.send(Command::Quit).map(|_| None),
        }
    }

    /// Quit, wait, kill. Safe to call again.
    fn shutdown(&mut self) -> Result<Shutdown, DriverError> {
        let Some(process) = self.process.as_mut() else {
            return Ok(Shutdown::NotOwned);
        };
        if let Some(exit) = process.wait_timeout(Duration::ZERO)? {
            return Ok(Shutdown::Exited(exit));
        }
        if !self.quit_sent {
            self.quit_sent = true;
            let mut quick = Rpc::new(self.rpc.port(), QUIT_CALL_TIMEOUT);
            // The game may exit before it answers, so a failed call is not an error here.
            let _ = quick.call(SEND_METHOD, Command::Quit.to_json());
        }
        if let Some(exit) = process.wait_timeout(QUIT_WAIT)? {
            return Ok(Shutdown::Exited(exit));
        }
        process.kill()?;
        Ok(Shutdown::Killed)
    }

    /// An error saying the game exited, when the process we own has ended.
    fn exited_error(&mut self) -> Result<Option<DriverError>, DriverError> {
        let Some(process) = self.process.as_mut() else {
            return Ok(None);
        };
        Ok(process
            .wait_timeout(Duration::ZERO)?
            .map(|exit| DriverError::GameExited {
                exit,
                log_tail: process.log_tail(),
            }))
    }

    /// Turns a failed call into the error the caller should see. A dead game is reported as
    /// such, not as a refused connection.
    fn error_from(&mut self, failure: RpcFailure) -> DriverError {
        match failure {
            RpcFailure::Connection(reason) => {
                if let Some(process) = self.process.as_mut()
                    && let Ok(Some(exit)) = process.wait_timeout(EXIT_GRACE)
                {
                    return DriverError::GameExited {
                        exit,
                        log_tail: process.log_tail(),
                    };
                }
                DriverError::Connection {
                    port: self.rpc.port(),
                    reason,
                    attached: self.process.is_none(),
                }
            }
            RpcFailure::TimedOut => {
                if let Some(process) = self.process.as_mut()
                    && let Ok(Some(exit)) = process.wait_timeout(Duration::ZERO)
                {
                    return DriverError::GameExited {
                        exit,
                        log_tail: process.log_tail(),
                    };
                }
                DriverError::Timeout {
                    what: format!("the game on port {} to answer", self.rpc.port()),
                    after: DEFAULT_CALL_TIMEOUT,
                }
            }
            RpcFailure::Protocol(reason) => DriverError::protocol(reason),
            RpcFailure::Remote { code, message } => DriverError::protocol(format!(
                "the game refused the call with error {code}: {message}"
            )),
        }
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        if let Some(process) = &self.process {
            if thread::panicking() {
                eprintln!(
                    "the game's log and screenshots are kept in {}",
                    process.folder().display()
                );
            }
            let _ = self.shutdown();
        }
    }
}

/// The saved file's `[width, height]` from the latest `drive/status` record for `path`. The
/// latest wins, since a path can be saved more than once.
fn saved_image_size(status: &Value, path: &str) -> Option<[u32; 2]> {
    let entry = status
        .get("screenshots_saved")?
        .as_array()?
        .iter()
        .rev()
        .find(|entry| entry.get("path").and_then(Value::as_str) == Some(path))?;
    let size = entry.get("image_size")?.as_array()?;
    let width = u32::try_from(size.first()?.as_u64()?).ok()?;
    let height = u32::try_from(size.get(1)?.as_u64()?).ok()?;
    Some([width, height])
}

/// True when two values are equal, comparing numbers by numeric value.
fn values_match(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left_number), Value::Number(right_number)) => {
            match (whole_number(left_number), whole_number(right_number)) {
                (Some(left_whole), Some(right_whole)) => left_whole == right_whole,
                (Some(whole), None) => whole_matches_float(whole, right_number),
                (None, Some(whole)) => whole_matches_float(whole, left_number),
                (None, None) => left_number.as_f64() == right_number.as_f64(),
            }
        }
        _ => left == right,
    }
}

/// True when a float holds exactly this integer. Converting the integer to `f64` instead would
/// round integers above 2^53 onto their neighbors.
fn whole_matches_float(whole: i128, float: &Number) -> bool {
    float.as_f64().is_some_and(|value| {
        value.fract() == 0.0 && value.abs() < 2f64.powi(127) && value as i128 == whole
    })
}

/// The exact value of an integer, wide enough for both `i64` and `u64`.
fn whole_number(number: &Number) -> Option<i128> {
    number
        .as_i64()
        .map(i128::from)
        .or_else(|| number.as_u64().map(i128::from))
}

/// The work of `assert_check!`.
///
/// # Panics
///
/// Panics when the check cannot be read or does not read as expected.
#[doc(hidden)]
#[track_caller]
pub fn assert_check_matches(
    driver: &mut Driver,
    name: &str,
    expected: Result<Value, String>,
    must_equal: bool,
) {
    let expected = match expected {
        Ok(expected) => expected,
        Err(problem) => {
            let hint = if problem.ends_with("numbers must be finite") {
                "; give a finite expected value"
            } else {
                ""
            };
            panic!("assert_check failed for check \"{name}\": {problem}{hint}")
        }
    };
    let screenshot = match driver.last_screenshot() {
        Some(path) => path.display().to_string(),
        None => "none taken yet".to_owned(),
    };
    let actual = match driver.check(name) {
        Ok(value) => value,
        Err(error) => panic!(
            "assert_check failed for check \"{name}\": {error}\nlast screenshot: {screenshot}"
        ),
    };
    let matches = values_match(actual.as_json(), &expected);
    if matches != must_equal {
        let relation = if must_equal { "equal" } else { "differ from" };
        panic!(
            "assert_check failed: check \"{name}\" should {relation} {expected} but is {}\nlast screenshot: {screenshot}",
            actual.as_json()
        );
    }
}

/// Checks a game check's value and panics with a readable message when it is wrong.
///
/// The message names the check, the expected and actual values, and the path of the last
/// screenshot taken with `Driver::screenshot`.
///
/// A NaN expected value can never compare equal, so the macro refuses it with a panic instead
/// of sending it.
///
/// ```no_run
/// # use bevy_input_driver_client::{assert_check, Driver, DriverError};
/// # fn demo(mut driver: Driver) -> Result<(), DriverError> {
/// assert_check!(driver, "state" == "Playing");
/// assert_check!(driver, "player_hp" != 0);
/// # Ok(())
/// # }
/// ```
#[macro_export]
macro_rules! assert_check {
    ($driver:expr, $name:literal == $expected:expr $(,)?) => {
        $crate::assert_check_matches(
            &mut $driver,
            $name,
            $crate::__private::to_json($expected),
            true,
        )
    };
    ($driver:expr, $name:literal != $expected:expr $(,)?) => {
        $crate::assert_check_matches(
            &mut $driver,
            $name,
            $crate::__private::to_json($expected),
            false,
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::Target;

    #[test]
    fn the_image_size_comes_from_the_status_entry_with_the_same_path() {
        let status = json!({"screenshots_saved": [
            {"path": "a.png", "image_size": [4, 3], "region": null, "clipped": false},
            {"path": "b.png", "image_size": [800, 600], "region": null, "clipped": false},
            {"path": "a.png", "image_size": [10, 20], "region": null, "clipped": false},
        ]});
        assert_eq!(saved_image_size(&status, "b.png"), Some([800, 600]));
        assert_eq!(saved_image_size(&status, "a.png"), Some([10, 20]));
        assert_eq!(saved_image_size(&status, "c.png"), None);
        assert_eq!(saved_image_size(&json!({}), "a.png"), None);
    }

    #[test]
    fn numbers_match_by_value_and_other_values_exactly() {
        assert!(values_match(&json!(20), &json!(20.0)));
        assert!(!values_match(&json!(20), &json!(21)));
        assert!(values_match(&json!("Playing"), &json!("Playing")));
        assert!(!values_match(&json!("1"), &json!(1)));
    }

    #[test]
    fn big_integers_match_exactly() {
        assert!(!values_match(
            &json!(9_007_199_254_740_992_u64),
            &json!(9_007_199_254_740_993_u64)
        ));
        assert!(!values_match(&json!(-1), &json!(u64::MAX)));
        assert!(values_match(&json!(u64::MAX), &json!(u64::MAX)));
        assert!(values_match(&json!(1), &json!(1.0)));
        assert!(!values_match(&json!(1), &json!(1.5)));
        assert!(!values_match(
            &json!(9_007_199_254_740_993_u64),
            &json!(9_007_199_254_740_992.0)
        ));
        assert!(values_match(
            &json!(9_007_199_254_740_992.0),
            &json!(9_007_199_254_740_992_u64)
        ));
        assert!(!values_match(&json!(1), &json!(1e300)));
    }

    #[test]
    fn send_refuses_an_invalid_command_before_any_connection() {
        let port = pick_free_port().expect("a free port");
        let mut driver = Driver {
            rpc: Rpc::new(port, DEFAULT_CALL_TIMEOUT),
            process: None,
            own_folder: None,
            next_index: 0,
            screenshot_count: 0,
            last_screenshot: None,
            quit_sent: false,
        };
        let error = driver
            .send(Command::Click(Target::pixel(f32::NAN, 0.0)))
            .expect_err("NaN is refused");
        assert!(
            matches!(error, DriverError::InvalidCommand { .. }),
            "{error}"
        );
        assert_eq!(driver.next_index, 0);
    }

    fn offline_driver() -> Driver {
        let port = pick_free_port().expect("a free port");
        Driver {
            rpc: Rpc::new(port, DEFAULT_CALL_TIMEOUT),
            process: None,
            own_folder: None,
            next_index: 0,
            screenshot_count: 0,
            last_screenshot: None,
            quit_sent: false,
        }
    }

    #[test]
    fn send_and_check_with_refuse_a_nan_inside_a_value() {
        let mut driver = offline_driver();
        let check = Check::new("speed").equals(vec![f64::NAN]);
        let error = driver
            .wait_for(check, Duration::from_secs(1))
            .expect_err("NaN is refused");
        assert_eq!(
            error.to_string(),
            "invalid command: wait_until equals is NaN at [0]; numbers must be finite"
        );
        let error = driver
            .check_with("hp_of", vec![f64::INFINITY])
            .expect_err("infinity is refused");
        assert_eq!(
            error.to_string(),
            "invalid command: check_with arguments is inf at [0]; numbers must be finite"
        );
        assert_eq!(driver.next_index, 0);
    }

    #[test]
    #[should_panic(expected = "the expected value is NaN")]
    fn assert_check_fails_for_a_nan_expected_value() {
        let mut driver = offline_driver();
        crate::assert_check!(driver, "speed" == f64::NAN);
    }

    fn failed_result(message: &str) -> FinishedCommand {
        FinishedCommand {
            id: 4,
            outcome: Outcome::Failed,
            message: Some(message.to_owned()),
            value: None,
        }
    }

    #[test]
    fn a_failed_wait_until_becomes_check_timed_out() {
        let check = Check::new("state").equals("Playing");
        let wait = WaitContext {
            check: check.name().to_owned(),
            condition: check.condition_text(),
            timeout: Duration::from_secs(5),
        };
        let finished = failed_result(
            r#"wait_until state == "Playing": timed out after 5s; last value "Menu""#,
        );
        let error = Driver::output_of(3, "wait_until".to_owned(), Some(&wait), finished)
            .expect_err("the wait failed");
        assert_eq!(
            error.to_string(),
            "check \"state\" did not equal \"Playing\" within 5s; last value \"Menu\""
        );
        assert!(matches!(
            error,
            DriverError::CheckTimedOut {
                last_value: Some(_),
                ..
            }
        ));
    }

    #[test]
    fn other_failures_stay_command_failed() {
        let wait = WaitContext {
            check: "state".to_owned(),
            condition: "return a value".to_owned(),
            timeout: Duration::from_secs(5),
        };
        let unknown = failed_result("wait_until state: no check named \"state\"");
        let error = Driver::output_of(3, "wait_until".to_owned(), Some(&wait), unknown)
            .expect_err("the wait failed");
        assert!(
            matches!(error, DriverError::CommandFailed { index: 3, .. }),
            "{error}"
        );
        let click = failed_result("no entity named \"x\"");
        let error = Driver::output_of(2, "click \"x\"".to_owned(), None, click)
            .expect_err("the click failed");
        assert!(
            matches!(error, DriverError::CommandFailed { index: 2, .. }),
            "{error}"
        );
    }

    #[test]
    fn launching_without_the_remote_port_is_refused_before_any_spawn() {
        let error = Driver::launch(Launch::binary("definitely/not/a/real/game").without_remote())
            .expect_err("a driver needs the port");
        let text = error.to_string();
        // A spawn attempt would say "could not run"; the refusal comes first.
        assert!(
            matches!(&error, DriverError::Launch { .. }) && !text.contains("could not run"),
            "{text}"
        );
        assert!(text.contains("without_remote()"), "{text}");
        assert!(text.contains("GameProcess"), "{text}");
    }

    #[test]
    fn an_unreachable_port_is_a_connection_error() {
        let port = pick_free_port().expect("a free port");
        let error = Driver::connect(port).expect_err("nothing listens there");
        assert!(matches!(error, DriverError::Connection { .. }), "{error}");
    }
}
