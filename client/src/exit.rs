//! How a game process ended.

use std::fmt;
use std::process::ExitStatus;

/// How the game process ended.
///
/// Read the cause with [`GameExit::code`] and [`GameExit::signal`]. Check
/// [`GameExit::was_killed`] before you call an exit a crash: on Windows a kill and a crash both
/// look like plain exit codes, so the client records for itself when it ended the game.
///
/// ```
/// use bevy_input_driver_client::GameExit;
///
/// fn describe(exit: GameExit) -> String {
///     if exit.was_killed() {
///         "the driver stopped the game".to_owned()
///     } else if exit.success() {
///         "the game finished".to_owned()
///     } else {
///         format!("the game {exit}")
///     }
/// }
/// # let _ = describe;
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GameExit {
    code: Option<i32>,
    signal: Option<i32>,
    killed: bool,
}

impl GameExit {
    pub(crate) fn from_status(status: ExitStatus, killed: bool) -> Self {
        Self {
            code: status.code(),
            signal: signal_of(status),
            killed,
        }
    }

    /// The exit code, or `None` when the game was ended by a signal.
    #[must_use]
    pub fn code(&self) -> Option<i32> {
        self.code
    }

    /// The signal that ended the game. Always `None` off Unix.
    #[must_use]
    pub fn signal(&self) -> Option<i32> {
        self.signal
    }

    /// True when this client ended the game with `GameProcess::kill`, including a kill during
    /// `Driver::quit`. On Windows a kill and a crash both look like plain exit codes, so this
    /// is the only way to tell them apart.
    #[must_use]
    pub fn was_killed(&self) -> bool {
        self.killed
    }

    /// True when the game exited with code 0 and was not killed.
    #[must_use]
    pub fn success(&self) -> bool {
        self.code == Some(0) && !self.killed
    }
}

impl fmt::Display for GameExit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.killed {
            write!(formatter, "was killed by the driver")
        } else if let Some(code) = self.code {
            write!(formatter, "exited with code {code}")
        } else if let Some(signal) = self.signal {
            write!(formatter, "was ended by signal {signal}")
        } else {
            write!(formatter, "exited without an exit code")
        }
    }
}

#[cfg(unix)]
fn signal_of(status: ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt;
    status.signal()
}

#[cfg(not(unix))]
fn signal_of(_status: ExitStatus) -> Option<i32> {
    None
}

#[cfg(test)]
impl GameExit {
    pub(crate) fn for_test(code: Option<i32>, signal: Option<i32>, killed: bool) -> Self {
        Self {
            code,
            signal,
            killed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_uses_plain_words() {
        assert_eq!(
            GameExit::for_test(Some(0), None, false).to_string(),
            "exited with code 0"
        );
        assert_eq!(
            GameExit::for_test(Some(101), None, false).to_string(),
            "exited with code 101"
        );
        assert_eq!(
            GameExit::for_test(Some(1), None, true).to_string(),
            "was killed by the driver"
        );
        assert_eq!(
            GameExit::for_test(None, Some(9), false).to_string(),
            "was ended by signal 9"
        );
    }

    #[test]
    fn success_needs_code_zero_and_no_kill() {
        assert!(GameExit::for_test(Some(0), None, false).success());
        assert!(!GameExit::for_test(Some(0), None, true).success());
        assert!(!GameExit::for_test(Some(1), None, false).success());
        assert!(!GameExit::for_test(None, Some(9), false).success());
    }
}
