//! A typed Rust client for `bevy_input_driver`: launch a game from a `cargo test`, send it
//! commands, and read its checks.
//!
//! The crate has no Bevy dependency. It starts the game as a child process, talks to it with
//! JSON-RPC over HTTP on 127.0.0.1, and shuts it down when the [`Driver`] is dropped.
//!
//! ```no_run
//! use std::time::Duration;
//! use bevy_input_driver_client::{Check, Command, Driver, DriverError, Key, Launch, Target};
//!
//! # fn main() -> Result<(), DriverError> {
//! let mut driver = Driver::launch(
//!     Launch::binary("target/debug/my_game")
//!         .offscreen()
//!         .seed(42)
//!         .startup_timeout(Duration::from_secs(30)),
//! )?;
//! driver.send(Command::WaitForFirstFrame)?;
//! driver.send(Command::Click(Target::named("New Game")))?;
//! driver.send(Command::PressKey(Key::Enter))?;
//! driver.wait_for(Check::new("state").equals("Playing"), Duration::from_secs(5))?;
//! # Ok(())
//! # }
//! ```
//!
//! With the `client` feature of `bevy_input_driver` the same items are at
//! `bevy_input_driver::client`.

#![warn(missing_docs)]
// `DriverError` carries plain fields so callers can `match` on them; boxing it to shrink the
// `Result` would cost that, and every fallible call already waits on HTTP, so the size is moot.
#![allow(clippy::result_large_err)]

mod command;
mod driver;
mod error;
mod exit;
mod key;
mod non_finite;
mod process;
mod reply;
mod rpc;
mod value;

pub use command::{Check, Command, Target};
pub use driver::Driver;
// Used by the `assert_check!` macro. Not public API: hidden from the docs, and it may change.
#[doc(hidden)]
pub use driver::assert_check_matches;
pub use error::DriverError;
pub use exit::GameExit;
pub use key::Key;
pub use process::{GameProcess, Launch};
pub use value::{CheckValue, CommandOutput, Screenshot};

/// Support for the `assert_check!` macro and for this repository's own tests. Not part of the
/// public API: hidden from the docs, and it may change without notice.
#[doc(hidden)]
pub mod __private {
    use serde_json::Value;

    use crate::Command;

    /// The JSON the game receives for a command. Used by the parser round-trip test.
    #[must_use]
    pub fn command_json(command: &Command) -> Value {
        command.to_json()
    }

    /// Turns the expected value of an `assert_check!` into JSON. A NaN, an infinity, or a value
    /// that cannot be serialized gives the problem as text, which the macro reports.
    ///
    /// # Errors
    ///
    /// Returns the problem as a sentence when the value holds a non-finite number or cannot be
    /// turned into JSON.
    pub fn to_json(value: impl serde::Serialize) -> Result<Value, String> {
        match crate::non_finite::checked_value("the expected value", &value) {
            (json, None) => Ok(json),
            (_, Some(problem)) => Err(format!("{} {}", problem.field, problem.detail)),
        }
    }
}
