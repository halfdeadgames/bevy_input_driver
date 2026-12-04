//! JSON-RPC 2.0 over HTTP POST to the game's BRP server on 127.0.0.1.

use std::time::Duration;

use serde_json::{Value, json};
use ureq::Agent;

use crate::reply::{RpcFailure, parse_reply};

/// How long one HTTP call may take unless a caller asks for less. Far above the half second a
/// `drive/wait` call lasts, so only a game that hangs reaches it.
pub(crate) const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// A connection to one game's BRP server.
pub(crate) struct Rpc {
    port: u16,
    url: String,
    agent: Agent,
    next_id: u64,
}

impl Rpc {
    /// A client whose calls give up after `timeout`. Nothing is sent yet.
    pub(crate) fn new(port: u16, timeout: Duration) -> Self {
        // `proxy(None)`: a proxy from the environment must never carry loopback traffic.
        let config = Agent::config_builder()
            .timeout_global(Some(timeout))
            .proxy(None)
            .build();
        Self {
            port,
            url: format!("http://127.0.0.1:{port}/"),
            agent: Agent::new_with_config(config),
            next_id: 1,
        }
    }

    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    /// Calls one BRP method and returns its `result`.
    pub(crate) fn call(&mut self, method: &str, parameters: Value) -> Result<Value, RpcFailure> {
        let mut request = json!({
            "jsonrpc": "2.0",
            "id": self.next_id,
            "method": method,
        });
        if !parameters.is_null() {
            request["params"] = parameters;
        }
        self.next_id += 1;
        let mut response = self
            .agent
            .post(&self.url)
            .header("Content-Type", "application/json")
            .send(request.to_string().as_str())
            .map_err(failure_of)?;
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(body_failure_of)?;
        parse_reply(&body)
    }
}

fn body_failure_of(problem: ureq::Error) -> RpcFailure {
    match problem {
        ureq::Error::BodyExceedsLimit(limit) => RpcFailure::Protocol(format!(
            "the game's reply was larger than the limit of {limit} bytes"
        )),
        other => failure_of(other),
    }
}

fn failure_of(problem: ureq::Error) -> RpcFailure {
    match problem {
        ureq::Error::Timeout(_) => RpcFailure::TimedOut,
        other => RpcFailure::Connection(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_over_the_limit_is_a_protocol_failure() {
        let failure = body_failure_of(ureq::Error::BodyExceedsLimit(10_485_760));
        assert!(
            matches!(&failure, RpcFailure::Protocol(reason)
                if reason == "the game's reply was larger than the limit of 10485760 bytes"),
            "{failure:?}"
        );
    }
}
