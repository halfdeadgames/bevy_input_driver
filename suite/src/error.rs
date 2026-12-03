//! The error for a suite that cannot run at all.

use std::fmt;

/// Something stopped the whole suite from running, such as a missing folder or a bad
/// `suite.toml`. The message says what to do. `main` prints it after `drive-suite: ` and exits
/// with code 2.
#[derive(Debug)]
pub struct SuiteError(String);

impl SuiteError {
    /// Wraps a message that is ready to show to the caller.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for SuiteError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for SuiteError {}
