//! The error type every client call returns.

use std::fmt;
use std::time::Duration;

use crate::exit::GameExit;

/// Why a client call failed.
///
/// Every text names what went wrong and, where the caller can act on it, what to look at next.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum DriverError {
    /// The game could not be started, or never became ready.
    Launch {
        /// What went wrong, in plain words.
        reason: String,
        /// The last lines of the game's log, empty when there is none.
        log_tail: String,
    },
    /// The game ran a command and it failed, was skipped, or was refused.
    CommandFailed {
        /// How many commands this driver sent before this one, counting from 0 and counting
        /// failed ones.
        index: usize,
        /// The command in a short readable form.
        command: String,
        /// The game's message.
        reason: String,
    },
    /// The game process ended while the client was talking to it.
    GameExited {
        /// How the game ended: its exit code or signal, and whether this client killed it.
        exit: GameExit,
        /// The last lines of the game's log, empty when there is none.
        log_tail: String,
    },
    /// Something did not finish in time.
    Timeout {
        /// What the client was waiting for.
        what: String,
        /// How long it waited.
        after: Duration,
    },
    /// The game could not be reached over HTTP.
    Connection {
        /// The port the client tried.
        port: u16,
        /// What the HTTP library reported.
        reason: String,
        /// True when the driver came from `Driver::connect`, which makes the message ask
        /// whether the game runs with `--drive-port`.
        attached: bool,
    },
    /// A check did not hold within the time `wait_for` or `Command::WaitUntil` allowed.
    CheckTimedOut {
        /// The check's name.
        check: String,
        /// What the check had to do, in words that follow "did not", such as `equal "Playing"`.
        condition: String,
        /// The last value the check returned, when the game reported one.
        last_value: Option<serde_json::Value>,
        /// How long the game waited.
        after: Duration,
        /// What the game said about the last attempt when there was no value, such as
        /// `last error: not ready`.
        note: Option<String>,
    },
    /// The game answered with something this client does not understand.
    Protocol {
        /// What was wrong with the answer.
        reason: String,
    },
    /// A check's value is not of the type the caller asked for.
    WrongType {
        /// The check's name.
        check: String,
        /// The type that was asked for, such as `a whole number`.
        expected: &'static str,
        /// The value the check returned, with its type, such as `a string "high"`.
        actual: String,
    },
    /// The command cannot work as built, such as a non-finite number or a wait time the game
    /// does not allow. Returned before anything is sent to the game.
    InvalidCommand {
        /// What is wrong and what to use instead.
        reason: String,
    },
}

impl DriverError {
    pub(crate) fn launch(reason: impl Into<String>) -> Self {
        Self::Launch {
            reason: reason.into(),
            log_tail: String::new(),
        }
    }

    pub(crate) fn protocol(reason: impl Into<String>) -> Self {
        Self::Protocol {
            reason: reason.into(),
        }
    }
}

fn write_log_tail(formatter: &mut fmt::Formatter<'_>, log_tail: &str) -> fmt::Result {
    if log_tail.trim().is_empty() {
        Ok(())
    } else {
        write!(formatter, "\nlast lines of the game's log:\n{log_tail}")
    }
}

/// Seconds with one decimal, such as `5.0s`.
pub(crate) fn format_seconds(duration: Duration) -> String {
    format!("{:.1}s", duration.as_secs_f64())
}

/// Seconds without a decimal when whole, such as `5s`, else one decimal, such as `1.5s`.
fn format_plain_seconds(duration: Duration) -> String {
    if duration.subsec_nanos() == 0 {
        format!("{}s", duration.as_secs())
    } else {
        format_seconds(duration)
    }
}

impl fmt::Display for DriverError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Launch { reason, log_tail } => {
                write!(formatter, "the game could not be started: {reason}")?;
                write_log_tail(formatter, log_tail)
            }
            Self::CommandFailed {
                index,
                command,
                reason,
            } => write!(formatter, "command {index} ({command}) failed: {reason}"),
            Self::GameExited { exit, log_tail } => {
                write!(formatter, "the game {exit}")?;
                write_log_tail(formatter, log_tail)
            }
            Self::Timeout { what, after } => write!(
                formatter,
                "timed out after {} while {what}",
                format_seconds(*after)
            ),
            Self::Connection {
                port,
                reason,
                attached,
            } => {
                write!(
                    formatter,
                    "could not reach the game on port {port}: {reason}"
                )?;
                if *attached {
                    write!(formatter, ". Is the game running with --drive-port {port}?")?;
                }
                Ok(())
            }
            Self::CheckTimedOut {
                check,
                condition,
                last_value,
                after,
                note,
            } => {
                write!(
                    formatter,
                    "check \"{check}\" did not {condition} within {}",
                    format_plain_seconds(*after)
                )?;
                match (last_value, note) {
                    (Some(value), _) => write!(formatter, "; last value {value}"),
                    (None, Some(note)) => write!(formatter, "; {note}"),
                    (None, None) => Ok(()),
                }
            }
            Self::Protocol { reason } => write!(
                formatter,
                "the game sent a reply this client does not understand: {reason}"
            ),
            Self::WrongType {
                check,
                expected,
                actual,
            } => write!(
                formatter,
                "check \"{check}\" holds {actual}, but {expected} was asked for"
            ),
            Self::InvalidCommand { reason } => write!(formatter, "invalid command: {reason}"),
        }
    }
}

impl std::error::Error for DriverError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_failed_names_index_command_and_reason() {
        let error = DriverError::CommandFailed {
            index: 9,
            command: "click \"Nonexistent Button\"".to_owned(),
            reason: "no entity named \"Nonexistent Button\"".to_owned(),
        };
        assert_eq!(
            error.to_string(),
            "command 9 (click \"Nonexistent Button\") failed: no entity named \"Nonexistent \
             Button\""
        );
    }

    #[test]
    fn check_timed_out_names_the_condition_and_the_last_value() {
        let error = DriverError::CheckTimedOut {
            check: "state".to_owned(),
            condition: "equal \"Playing\"".to_owned(),
            last_value: Some(serde_json::json!("Menu")),
            after: Duration::from_secs(5),
            note: None,
        };
        assert_eq!(
            error.to_string(),
            "check \"state\" did not equal \"Playing\" within 5s; last value \"Menu\""
        );
        let without_value = DriverError::CheckTimedOut {
            check: "hp".to_owned(),
            condition: "return a value".to_owned(),
            last_value: None,
            after: Duration::from_millis(1500),
            note: Some("last error: not ready".to_owned()),
        };
        assert_eq!(
            without_value.to_string(),
            "check \"hp\" did not return a value within 1.5s; last error: not ready"
        );
    }

    #[test]
    fn invalid_command_text() {
        let error = DriverError::InvalidCommand {
            reason: "click x is NaN".to_owned(),
        };
        assert_eq!(error.to_string(), "invalid command: click x is NaN");
    }

    #[test]
    fn game_exited_shows_code_and_log_tail() {
        let error = DriverError::GameExited {
            exit: GameExit::for_test(Some(3), None, false),
            log_tail: "panicked at main.rs".to_owned(),
        };
        assert_eq!(
            error.to_string(),
            "the game exited with code 3\nlast lines of the game's log:\npanicked at main.rs"
        );
    }

    #[test]
    fn game_exited_without_log_is_one_line() {
        let error = DriverError::GameExited {
            exit: GameExit::for_test(None, Some(9), false),
            log_tail: String::new(),
        };
        assert_eq!(error.to_string(), "the game was ended by signal 9");
        let killed = DriverError::GameExited {
            exit: GameExit::for_test(Some(1), None, true),
            log_tail: String::new(),
        };
        assert_eq!(killed.to_string(), "the game was killed by the driver");
    }

    #[test]
    fn launch_timeout_connection_protocol_and_wrong_type_texts() {
        assert_eq!(
            DriverError::launch("the file is missing").to_string(),
            "the game could not be started: the file is missing"
        );
        let timeout = DriverError::Timeout {
            what: "waiting for the first frame".to_owned(),
            after: Duration::from_secs(5),
        };
        assert_eq!(
            timeout.to_string(),
            "timed out after 5.0s while waiting for the first frame"
        );
        let connection = DriverError::Connection {
            port: 15702,
            reason: "connection refused".to_owned(),
            attached: true,
        };
        assert_eq!(
            connection.to_string(),
            "could not reach the game on port 15702: connection refused. Is the game running \
             with --drive-port 15702?"
        );
        let launched = DriverError::Connection {
            port: 15702,
            reason: "connection refused".to_owned(),
            attached: false,
        };
        assert_eq!(
            launched.to_string(),
            "could not reach the game on port 15702: connection refused"
        );
        assert_eq!(
            DriverError::protocol("no result").to_string(),
            "the game sent a reply this client does not understand: no result"
        );
        let wrong = DriverError::WrongType {
            check: "player_hp".to_owned(),
            expected: "a whole number",
            actual: "a string \"high\"".to_owned(),
        };
        assert_eq!(
            wrong.to_string(),
            "check \"player_hp\" holds a string \"high\", but a whole number was asked for"
        );
    }
}
