//! Starting the game as a child process, and stopping it again.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::error::DriverError;
use crate::exit::GameExit;

/// How long `Launch` waits for the game to draw its first frame unless told otherwise.
const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
/// How often `GameProcess::wait_timeout` looks at the child.
const POLL_INTERVAL: Duration = Duration::from_millis(20);
/// How much of the end of the log is read for an error message.
const LOG_TAIL_BYTES: u64 = 64 * 1024;
/// How many lines of the log an error message shows.
const LOG_TAIL_LINES: usize = 25;

/// How to start the game: the program, its flags, and how long to wait for it.
///
/// ```
/// use std::time::Duration;
/// use bevy_input_driver_client::Launch;
///
/// let launch = Launch::binary("target/debug/my_game")
///     .offscreen()
///     .seed(42)
///     .fixed_time_step(Duration::from_millis(16))
///     .port(0)
///     .startup_timeout(Duration::from_secs(30));
/// ```
#[derive(Debug, Clone)]
#[must_use]
pub struct Launch {
    pub(crate) binary: PathBuf,
    pub(crate) arguments: Vec<OsString>,
    pub(crate) on_screen: bool,
    pub(crate) seed: Option<u64>,
    pub(crate) fixed_time_step: Option<Duration>,
    pub(crate) port: u16,
    pub(crate) remote: bool,
    pub(crate) window_size: Option<(u32, u32)>,
    pub(crate) startup_timeout: Duration,
    pub(crate) working_dir: Option<PathBuf>,
    pub(crate) log_file: Option<PathBuf>,
}

impl Launch {
    /// Starts a description of how to run this program. The game starts off screen, on a free
    /// port, with a 30 second startup timeout, until you say otherwise.
    pub fn binary(path: impl AsRef<Path>) -> Self {
        Self {
            binary: path.as_ref().to_path_buf(),
            arguments: Vec::new(),
            on_screen: false,
            seed: None,
            fixed_time_step: None,
            port: 0,
            remote: true,
            window_size: None,
            startup_timeout: DEFAULT_STARTUP_TIMEOUT,
            working_dir: None,
            log_file: None,
        }
    }

    /// Adds one more command-line argument after the driver's own flags.
    pub fn arg(mut self, argument: impl AsRef<OsStr>) -> Self {
        self.arguments.push(argument.as_ref().to_owned());
        self
    }

    /// Adds several command-line arguments after the driver's own flags.
    pub fn args<I, S>(mut self, arguments: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.arguments.extend(
            arguments
                .into_iter()
                .map(|argument| argument.as_ref().to_owned()),
        );
        self
    }

    /// Runs the game without showing its window (`--drive-off-screen`). This is the default.
    pub fn offscreen(mut self) -> Self {
        self.on_screen = false;
        self
    }

    /// Shows the game's window (`--drive-on-screen`).
    pub fn onscreen(mut self) -> Self {
        self.on_screen = true;
        self
    }

    /// Seeds the game's random numbers (`--seed`).
    pub fn seed(mut self, seed: u64) -> Self {
        self.seed = Some(seed);
        self
    }

    /// Makes every frame advance game time by exactly this much, once the game is ready.
    pub fn fixed_time_step(mut self, step: Duration) -> Self {
        self.fixed_time_step = Some(step);
        self
    }

    /// The port the game listens on. 0, the default, picks a free port.
    pub fn port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    /// Sets the game window's size (`--drive-window-size`), in logical pixels. The game also runs
    /// with scale factor 1, so screenshots are exactly `width` by `height` pixels on every
    /// machine. Each side must be from 1 to 8192, or the game reports an error and fails.
    pub fn window_size(mut self, width: u32, height: u32) -> Self {
        self.window_size = Some((width, height));
        self
    }

    /// Starts the game without its remote-control port (`--drive-port off`). Use it for
    /// script-only runs with [`GameProcess`]. `Driver::launch` refuses such a launch, because a
    /// driver talks to the game over that port.
    pub fn without_remote(mut self) -> Self {
        self.remote = false;
        self
    }

    /// How long `Driver::launch` waits for the game's first drawn frame.
    pub fn startup_timeout(mut self, timeout: Duration) -> Self {
        self.startup_timeout = timeout;
        self
    }

    /// The folder the game runs in. Default: the folder of the test that starts it.
    pub fn working_dir(mut self, folder: impl AsRef<Path>) -> Self {
        self.working_dir = Some(folder.as_ref().to_path_buf());
        self
    }

    /// Where the game's output goes. Default: a file in the per-launch temp folder. A file you
    /// name is never deleted.
    pub fn log_file(mut self, path: impl AsRef<Path>) -> Self {
        self.log_file = Some(path.as_ref().to_path_buf());
        self
    }
}

/// The game's command line for this launch, without the program name.
pub(crate) fn game_arguments(launch: &Launch, port: Option<u16>) -> Vec<OsString> {
    let port_text = port.map_or_else(|| "off".to_owned(), |port| port.to_string());
    let mut arguments: Vec<OsString> = vec!["--drive-port".into(), port_text.into()];
    if let Some((width, height)) = launch.window_size {
        arguments.push("--drive-window-size".into());
        arguments.push(format!("{width}x{height}").into());
    }
    if let Some(seed) = launch.seed {
        arguments.push("--seed".into());
        arguments.push(seed.to_string().into());
    }
    arguments.push(
        if launch.on_screen {
            "--drive-on-screen"
        } else {
            "--drive-off-screen"
        }
        .into(),
    );
    arguments.extend(launch.arguments.iter().cloned());
    arguments
}

/// Asks the operating system for a free port on 127.0.0.1.
///
/// Another program could take the port before the game binds it, which is why a launch tries
/// once more on a new port.
pub(crate) fn pick_free_port() -> Result<u16, DriverError> {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|problem| DriverError::launch(format!("could not find a free port: {problem}")))?;
    listener
        .local_addr()
        .map(|address| address.port())
        .map_err(|problem| DriverError::launch(format!("could not find a free port: {problem}")))
}

/// The moment `duration` from now. A duration too large for the clock gives a far deadline
/// instead of an overflow panic.
pub(crate) fn deadline_after(duration: Duration) -> Instant {
    const FAR_AWAY: Duration = Duration::from_secs(100 * 365 * 24 * 60 * 60);
    let now = Instant::now();
    now.checked_add(duration)
        .or_else(|| now.checked_add(FAR_AWAY))
        .unwrap_or(now)
}

/// The last `count` lines of `text`, joined with newlines.
pub(crate) fn tail_lines(text: &str, count: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(count);
    lines[start..].join("\n")
}

/// `text` without ANSI control sequences (`ESC [`, then parameters, then one final letter), the
/// codes loggers use for colors. A game can ignore `NO_COLOR`, so the tail is cleaned anyway.
pub(crate) fn without_escape_codes(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\u{1b}' && characters.peek() == Some(&'[') {
            characters.next();
            for sequence_character in characters.by_ref() {
                if ('\u{40}'..='\u{7e}').contains(&sequence_character) {
                    break;
                }
            }
        } else {
            clean.push(character);
        }
    }
    clean
}

static FOLDER_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A folder this client created for one launch. It is removed on drop, except while a panic is
/// unwinding, so a failed test leaves the log behind.
#[derive(Debug)]
pub(crate) struct TempFolder {
    path: PathBuf,
}

impl TempFolder {
    pub(crate) fn create() -> Result<Self, DriverError> {
        let nanoseconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let name = format!(
            "bevy_input_driver_client_{}_{}_{nanoseconds}",
            std::process::id(),
            FOLDER_COUNTER.fetch_add(1, Ordering::Relaxed),
        );
        let path = std::env::temp_dir().join(name);
        fs::create_dir_all(&path).map_err(|problem| {
            DriverError::launch(format!(
                "could not create the temp folder {}: {problem}",
                path.display()
            ))
        })?;
        Ok(Self { path })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        if !thread::panicking() {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// A running game process, started but not yet talked to.
///
/// Dropping it kills the game if it still runs, and removes its temp folder unless a panic is
/// unwinding.
///
/// ```no_run
/// use std::time::Duration;
/// use bevy_input_driver_client::{GameProcess, Launch};
///
/// # fn main() -> Result<(), bevy_input_driver_client::DriverError> {
/// let mut game = GameProcess::spawn(&Launch::binary("target/debug/my_game"))?;
/// if let Some(exit) = game.wait_timeout(Duration::from_secs(60))? {
///     println!("the game {exit}");
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct GameProcess {
    child: Child,
    port: Option<u16>,
    log_path: PathBuf,
    exit_code: Option<GameExit>,
    folder: TempFolder,
}

impl GameProcess {
    /// Starts the game and returns at once, without waiting for it to be ready. The game's
    /// output goes to the log file.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::Launch`] when no free port is found, the temp folder or log file
    /// cannot be created, or the program cannot be started.
    pub fn spawn(launch: &Launch) -> Result<Self, DriverError> {
        let port = if !launch.remote {
            None
        } else if launch.port == 0 {
            Some(pick_free_port()?)
        } else {
            Some(launch.port)
        };
        Self::spawn_on_port(launch, port)
    }

    pub(crate) fn spawn_on_port(launch: &Launch, port: Option<u16>) -> Result<Self, DriverError> {
        let folder = TempFolder::create()?;
        let log_path = launch
            .log_file
            .clone()
            .unwrap_or_else(|| folder.path().join("game.log"));
        if let Some(parent) = log_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent).map_err(|problem| {
                DriverError::launch(format!(
                    "could not create the folder for the log file {}: {problem}",
                    log_path.display()
                ))
            })?;
        }
        let log_error = |problem: std::io::Error| {
            DriverError::launch(format!(
                "could not create the log file {}: {problem}",
                log_path.display()
            ))
        };
        let log = File::create(&log_path).map_err(log_error)?;
        let error_log = log.try_clone().map_err(log_error)?;
        // On Unix a relative program path with a folder part is looked up from the new working
        // folder, not from ours, so it is made absolute first.
        let binary = if launch.working_dir.is_some()
            && launch.binary.is_relative()
            && launch.binary.components().count() > 1
        {
            std::path::absolute(&launch.binary).map_err(|problem| {
                DriverError::launch(format!(
                    "could not make the path {} absolute: {problem}",
                    launch.binary.display()
                ))
            })?
        } else {
            launch.binary.clone()
        };
        let mut command = Command::new(&binary);
        command
            .args(game_arguments(launch, port))
            // Bevy's logger honors NO_COLOR, so game.log holds plain text instead of color codes.
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(error_log));
        if let Some(working_dir) = &launch.working_dir {
            command.current_dir(working_dir);
        }
        let child = command.spawn().map_err(|problem| {
            DriverError::launch(format!(
                "could not run {}: {problem}. Check that the file exists and is the game's \
                 binary",
                launch.binary.display()
            ))
        })?;
        Ok(Self {
            child,
            port,
            log_path,
            exit_code: None,
            folder,
        })
    }

    /// The operating system's process id.
    #[must_use]
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// The port the game was told to listen on, or `None` for a launch made
    /// [`without_remote`](Launch::without_remote).
    #[must_use]
    pub fn port(&self) -> Option<u16> {
        self.port
    }

    /// The file that holds the game's output.
    #[must_use]
    pub fn log_path(&self) -> &Path {
        &self.log_path
    }

    /// The last 25 lines of the game's log, or an empty string when it cannot be read. Terminal
    /// escape codes (log colors) are removed.
    #[must_use]
    pub fn log_tail(&self) -> String {
        self.log_tail_lines(LOG_TAIL_LINES)
    }

    /// The last `count` lines of the game's log, or an empty string when it cannot be read.
    /// Terminal escape codes (log colors) are removed.
    ///
    /// The tail is read from the last 64 KiB of the log, so a large `count` can return fewer
    /// lines than asked for.
    #[must_use]
    pub fn log_tail_lines(&self, count: usize) -> String {
        let Ok(mut file) = File::open(&self.log_path) else {
            return String::new();
        };
        let length = file.metadata().map_or(0, |metadata| metadata.len());
        if file
            .seek(SeekFrom::Start(length.saturating_sub(LOG_TAIL_BYTES)))
            .is_err()
        {
            return String::new();
        }
        let mut bytes = Vec::new();
        if file.read_to_end(&mut bytes).is_err() {
            return String::new();
        }
        let text = without_escape_codes(&String::from_utf8_lossy(&bytes));
        tail_lines(&text, count)
    }

    /// The temp folder for this launch, where screenshots go.
    pub(crate) fn folder(&self) -> &Path {
        self.folder.path()
    }

    /// Waits up to `timeout` for the game to exit. Returns how it ended, or `None` when it
    /// still runs. A zero timeout only looks.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::Launch`] when the operating system cannot say whether the process
    /// ended.
    pub fn wait_timeout(&mut self, timeout: Duration) -> Result<Option<GameExit>, DriverError> {
        if let Some(exit) = self.exit_code {
            return Ok(Some(exit));
        }
        let deadline = deadline_after(timeout);
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    let exit = GameExit::from_status(status, false);
                    self.exit_code = Some(exit);
                    return Ok(Some(exit));
                }
                Ok(None) => {}
                Err(problem) => {
                    return Err(DriverError::launch(format!(
                        "could not check whether the game is still running: {problem}"
                    )));
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            thread::sleep(remaining.min(POLL_INTERVAL));
        }
    }

    /// Ends the game at once and waits until it is gone. Does nothing when it already exited.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::Launch`] when the operating system refuses to end the process.
    pub fn kill(&mut self) -> Result<(), DriverError> {
        if self.exit_code.is_some() {
            return Ok(());
        }
        // A game that already ended on its own was not killed, even if nobody had asked yet.
        if let Ok(Some(status)) = self.child.try_wait() {
            self.exit_code = Some(GameExit::from_status(status, false));
            return Ok(());
        }
        // A kill fails when the game ends between the check above and here; then it was not
        // killed, and the wait below finds its own exit.
        let kill_result = self.child.kill();
        match self.child.wait() {
            Ok(status) => {
                self.exit_code = Some(GameExit::from_status(status, kill_result.is_ok()));
                Ok(())
            }
            Err(problem) => Err(DriverError::launch(format!(
                "could not end the game process: {problem} ({})",
                kill_result
                    .err()
                    .map_or_else(String::new, |error| error.to_string())
            ))),
        }
    }
}

impl Drop for GameProcess {
    fn drop(&mut self) {
        if self.exit_code.is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_huge_duration_gives_a_deadline_without_panicking() {
        let deadline = deadline_after(Duration::MAX);
        assert!(deadline > Instant::now());
    }

    #[test]
    fn game_arguments_follow_the_launch() {
        let launch = Launch::binary("game")
            .seed(42)
            .onscreen()
            .arg("--extra")
            .args(["a", "b"]);
        let arguments: Vec<String> = game_arguments(&launch, Some(4000))
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            arguments,
            [
                "--drive-port",
                "4000",
                "--seed",
                "42",
                "--drive-on-screen",
                "--extra",
                "a",
                "b"
            ]
        );
    }

    #[test]
    fn the_default_launch_is_off_screen_without_a_seed() {
        let arguments = game_arguments(&Launch::binary("game"), Some(5));
        assert_eq!(arguments, ["--drive-port", "5", "--drive-off-screen"]);
    }

    #[test]
    fn a_window_size_becomes_one_width_by_height_flag() {
        let launch = Launch::binary("game").window_size(1280, 720);
        let arguments = game_arguments(&launch, Some(5));
        assert_eq!(
            arguments,
            [
                "--drive-port",
                "5",
                "--drive-window-size",
                "1280x720",
                "--drive-off-screen"
            ]
        );
    }

    #[test]
    fn without_remote_turns_the_port_off() {
        let launch = Launch::binary("game").without_remote();
        assert!(!launch.remote);
        let arguments = game_arguments(&launch, None);
        assert_eq!(arguments, ["--drive-port", "off", "--drive-off-screen"]);
    }

    #[test]
    fn offscreen_after_onscreen_turns_the_window_off_again() {
        let launch = Launch::binary("game").onscreen().offscreen();
        assert!(!launch.on_screen);
    }

    #[test]
    fn a_free_port_can_be_picked_twice() {
        let first = pick_free_port().expect("a free port");
        let second = pick_free_port().expect("a free port");
        assert_ne!(first, 0);
        assert_ne!(second, 0);
    }

    #[test]
    fn the_log_tail_keeps_the_last_lines() {
        assert_eq!(tail_lines("a\nb\nc\nd", 2), "c\nd");
        assert_eq!(tail_lines("a\nb", 5), "a\nb");
        assert_eq!(tail_lines("", 3), "");
    }

    #[test]
    fn color_codes_are_removed_from_log_text() {
        let colored = "\u{1b}[2m2026-12-03T16:32:34Z\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m ready";
        assert_eq!(
            without_escape_codes(colored),
            "2026-12-03T16:32:34Z  INFO ready"
        );
        assert_eq!(
            without_escape_codes("\u{1b}[1;31mred\u{1b}[0m\nnext"),
            "red\nnext"
        );
    }

    #[test]
    fn text_without_control_sequences_is_kept_whole() {
        assert_eq!(
            without_escape_codes("a [32m b, ünïcode"),
            "a [32m b, ünïcode"
        );
        assert_eq!(
            without_escape_codes("lone \u{1b} escape"),
            "lone \u{1b} escape"
        );
        assert_eq!(without_escape_codes(""), "");
    }

    #[test]
    fn a_missing_program_is_a_launch_error() {
        let error = GameProcess::spawn(&Launch::binary("definitely/not/a/real/game"))
            .expect_err("the program does not exist");
        assert!(
            matches!(&error, DriverError::Launch { reason, .. } if reason.contains("could not run")),
            "{error}"
        );
    }
}
