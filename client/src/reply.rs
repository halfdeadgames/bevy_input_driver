//! Parsing of the game's JSON-RPC replies. Pure functions, so they test without a game.

use serde::Deserialize;
use serde_json::Value;

/// Why one JSON-RPC call did not give a result.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RpcFailure {
    /// The HTTP request itself failed.
    Connection(String),
    /// The game did not answer in time. It may be slow rather than gone.
    TimedOut,
    /// The body was not a JSON-RPC 2.0 reply.
    Protocol(String),
    /// The game answered with a JSON-RPC error.
    Remote { code: i64, message: String },
}

#[derive(Deserialize)]
struct Envelope {
    result: Option<Value>,
    error: Option<ErrorBody>,
}

#[derive(Deserialize)]
struct ErrorBody {
    code: i64,
    message: String,
}

/// The `result` of a JSON-RPC reply body.
pub(crate) fn parse_reply(body: &str) -> Result<Value, RpcFailure> {
    let envelope: Envelope = serde_json::from_str(body).map_err(|problem| {
        RpcFailure::Protocol(format!(
            "the body is not a JSON-RPC reply ({problem}): {body}"
        ))
    })?;
    match (envelope.result, envelope.error) {
        (_, Some(error)) => Err(RpcFailure::Remote {
            code: error.code,
            message: error.message,
        }),
        (Some(result), None) => Ok(result),
        (None, None) => Err(RpcFailure::Protocol(format!(
            "the reply has neither a result nor an error: {body}"
        ))),
    }
}

/// The command ids of a `drive/send` reply.
pub(crate) fn parse_queued_ids(result: &Value) -> Result<Vec<u64>, String> {
    let ids = result
        .get("ids")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("drive/send replied without an ids list: {result}"))?;
    ids.iter()
        .map(|id| {
            id.as_u64()
                .ok_or_else(|| format!("drive/send replied with an id that is not a number: {id}"))
        })
        .collect()
}

/// How one command ended, as the game reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Ok,
    Failed,
    Skipped,
}

/// One entry of the `results` of a `drive/wait` reply.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct FinishedCommand {
    pub(crate) id: u64,
    pub(crate) outcome: Outcome,
    #[serde(default)]
    pub(crate) message: Option<String>,
    #[serde(default)]
    pub(crate) value: Option<Value>,
}

/// What a `drive/wait` reply says about one command.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum WaitReply {
    /// The command has not finished; ask again.
    Pending,
    /// The command finished.
    Finished(FinishedCommand),
    /// The game no longer has, or never had, a result for the id.
    Missing(String),
}

/// Reads a `drive/wait` reply for the command with this id.
pub(crate) fn parse_wait_reply(result: &Value, id: u64) -> Result<WaitReply, String> {
    let results = result
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("drive/wait replied without a results list: {result}"))?;
    for entry in results {
        let finished: FinishedCommand =
            serde_json::from_value(entry.clone()).map_err(|problem| {
                format!("drive/wait replied with a result that did not parse ({problem}): {entry}")
            })?;
        if finished.id == id {
            return Ok(WaitReply::Finished(finished));
        }
    }
    let missing = result
        .get("missing")
        .and_then(Value::as_array)
        .and_then(|entries| {
            entries
                .iter()
                .find(|entry| entry["id"].as_u64() == Some(id))
        });
    if let Some(entry) = missing {
        let reason = entry["reason"].as_str().unwrap_or("no reason given");
        return Ok(WaitReply::Missing(reason.to_owned()));
    }
    Ok(WaitReply::Pending)
}

/// What a failed `wait_until` result says about the last attempt.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct WaitTimeout {
    /// The last value the check returned, when the message holds one.
    pub(crate) last_value: Option<Value>,
    /// The rest of the game's text when there is no value, such as `last error: not ready`.
    pub(crate) note: Option<String>,
}

/// Reads the message of a failed `wait_until`, which the game words as
/// `wait_until <check>: timed out after <n>s; last value <json>`. None when the message is
/// about something else, such as an unknown check name.
///
/// The game keeps no structured value on a failed command, so the value is read from the text.
/// A message the game shortened gives no value.
pub(crate) fn parse_wait_timeout(message: &str) -> Option<WaitTimeout> {
    let (_, after_marker) = message.split_once(": timed out after ")?;
    let (_, detail) = after_marker.split_once("; ")?;
    match detail
        .strip_prefix("last value ")
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
    {
        Some(value) => Some(WaitTimeout {
            last_value: Some(value),
            note: None,
        }),
        None => Some(WaitTimeout {
            last_value: None,
            note: Some(detail.to_owned()),
        }),
    }
}

/// True when `drive/status` shows the game with this process id has drawn its first frame.
pub(crate) fn status_is_ready(status: &Value, process_id: u32) -> bool {
    status["pid"].as_u64() == Some(u64::from(process_id))
        && status["render_ready"].as_bool() == Some(true)
        && status["render_frame_count"].as_u64().unwrap_or(0) >= 1
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_result_reply_gives_the_result() {
        let body = r#"{"jsonrpc":"2.0","id":1,"result":{"queued":1,"queue_length":1,"ids":[4]}}"#;
        let result = parse_reply(body).expect("a result");
        assert_eq!(parse_queued_ids(&result), Ok(vec![4]));
    }

    #[test]
    fn an_error_reply_keeps_code_and_message() {
        let body = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"command 0: no check named \"x\""}}"#;
        assert_eq!(
            parse_reply(body),
            Err(RpcFailure::Remote {
                code: -32602,
                message: "command 0: no check named \"x\"".to_owned()
            })
        );
    }

    #[test]
    fn a_body_that_is_not_json_rpc_is_a_protocol_failure() {
        assert!(matches!(
            parse_reply("<html>"),
            Err(RpcFailure::Protocol(_))
        ));
        assert!(matches!(
            parse_reply(r#"{"jsonrpc":"2.0","id":1}"#),
            Err(RpcFailure::Protocol(_))
        ));
    }

    #[test]
    fn queued_ids_must_be_numbers() {
        assert!(parse_queued_ids(&json!({"queued": 0})).is_err());
        assert!(parse_queued_ids(&json!({"ids": ["a"]})).is_err());
        assert_eq!(parse_queued_ids(&json!({"ids": []})), Ok(vec![]));
    }

    #[test]
    fn a_finished_command_carries_its_value() {
        let reply = json!({
            "done": true,
            "results": [{
                "id": 7, "source": "drive/send", "line": null, "text": "{}",
                "outcome": "ok", "message": null, "value": 20
            }],
            "pending": [], "missing": []
        });
        assert_eq!(
            parse_wait_reply(&reply, 7),
            Ok(WaitReply::Finished(FinishedCommand {
                id: 7,
                outcome: Outcome::Ok,
                message: None,
                value: Some(json!(20)),
            }))
        );
    }

    #[test]
    fn a_failed_command_carries_its_message() {
        let reply = json!({
            "done": true,
            "results": [{"id": 8, "outcome": "failed", "message": "no entity named \"x\""}],
            "pending": [], "missing": []
        });
        let Ok(WaitReply::Finished(finished)) = parse_wait_reply(&reply, 8) else {
            panic!("expected a finished command");
        };
        assert_eq!(finished.outcome, Outcome::Failed);
        assert_eq!(finished.message.as_deref(), Some("no entity named \"x\""));
    }

    #[test]
    fn a_pending_command_has_no_result_yet() {
        let reply = json!({"done": false, "results": [], "pending": [9], "missing": []});
        assert_eq!(parse_wait_reply(&reply, 9), Ok(WaitReply::Pending));
    }

    #[test]
    fn a_missing_command_gives_the_games_reason() {
        let reply = json!({
            "done": true, "results": [], "pending": [],
            "missing": [{"id": 3, "reason": "its result is no longer kept"}]
        });
        assert_eq!(
            parse_wait_reply(&reply, 3),
            Ok(WaitReply::Missing(
                "its result is no longer kept".to_owned()
            ))
        );
    }

    #[test]
    fn a_wait_reply_without_results_is_an_error() {
        assert!(parse_wait_reply(&json!({"done": true}), 1).is_err());
    }

    #[test]
    fn a_recorded_wait_until_timeout_gives_the_last_value() {
        let message =
            r#"wait_until state == "Playing": timed out after 5s; last value "NameEntry""#;
        assert_eq!(
            parse_wait_timeout(message),
            Some(WaitTimeout {
                last_value: Some(json!("NameEntry")),
                note: None
            })
        );
    }

    #[test]
    fn a_wait_until_timeout_without_a_value_keeps_the_games_text() {
        let message = "wait_until state: timed out after 5s; last error: no such check";
        assert_eq!(
            parse_wait_timeout(message),
            Some(WaitTimeout {
                last_value: None,
                note: Some("last error: no such check".to_owned())
            })
        );
        assert_eq!(
            parse_wait_timeout("wait_until hp: timed out after 1s; the check never ran")
                .and_then(|timeout| timeout.note)
                .as_deref(),
            Some("the check never ran")
        );
    }

    #[test]
    fn other_failure_messages_are_not_wait_timeouts() {
        assert_eq!(parse_wait_timeout("no check named \"x\""), None);
        assert_eq!(
            parse_wait_timeout("wait_until x: no check named \"x\""),
            None
        );
    }

    #[test]
    fn readiness_needs_pid_render_ready_and_a_frame() {
        let ready = json!({"pid": 55, "render_ready": true, "render_frame_count": 2});
        assert!(status_is_ready(&ready, 55));
        assert!(!status_is_ready(&ready, 56));
        let blank = json!({"pid": 55, "render_ready": true, "render_frame_count": 0});
        assert!(!status_is_ready(&blank, 55));
        let compiling = json!({"pid": 55, "render_ready": false, "render_frame_count": 3});
        assert!(!status_is_ready(&compiling, 55));
        assert!(!status_is_ready(
            &json!({"pid": 55, "render_ready": true}),
            55
        ));
    }
}
