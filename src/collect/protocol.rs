use serde::Deserialize;
use serde_json::json;

use crate::collect::subscription::validate_subscription_name;
use crate::validation::MAX_KEY_LEN;

/// Protocol version for the JSON agent API.
pub const PROTOCOL_VERSION: u64 = 2;

const MAX_AGENT_VERSION_LEN: usize = 64;
const MAX_JOB_UID_LEN: usize = 128;
const MAX_ITEMS: usize = 8;
const MAX_SUBSCRIPTIONS_PER_POLL: usize = 32;

const ITEM_ERROR_CODES: [&str; 10] = [
    "not_found",
    "permission_denied",
    "timeout",
    "too_large",
    "bad_format",
    "command_failed",
    "unavailable",
    "multiple_keys",
    "missing_item",
    "internal",
];

/// One protocol parse error.
///
/// The `code` is short. The `message` tells what went wrong.
/// The protocol module does not map errors to HTTP status codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolError {
    pub code: &'static str,
    pub message: String,
}

impl std::fmt::Display for ProtocolError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ProtocolError {}

fn error(code: &'static str, message: impl Into<String>) -> ProtocolError {
    ProtocolError {
        code,
        message: message.into(),
    }
}

fn parse_json<T: for<'de> Deserialize<'de>>(input: &str) -> Result<T, ProtocolError> {
    serde_json::from_str(input)
        .map_err(|cause| error("bad_request", format!("invalid JSON: {cause}")))
}

fn check_protocol(protocol: u64) -> Result<(), ProtocolError> {
    if protocol == PROTOCOL_VERSION {
        return Ok(());
    }
    Err(error(
        "protocol_unsupported",
        format!("protocol must be {PROTOCOL_VERSION}"),
    ))
}

fn contains_control(value: &str) -> bool {
    value.chars().any(char::is_control)
}

fn validate_token(value: &str, max_len: usize, field: &str) -> Result<(), ProtocolError> {
    if value.is_empty() {
        return Err(error("bad_request", format!("{field} must not be empty")));
    }
    if value.chars().count() > max_len {
        return Err(error(
            "bad_request",
            format!("{field} must be at most {max_len} characters"),
        ));
    }
    if value.chars().any(char::is_whitespace) || contains_control(value) {
        return Err(error(
            "bad_request",
            format!("{field} must not contain whitespace or control characters"),
        ));
    }
    Ok(())
}

fn is_item_error_code(code: &str) -> bool {
    ITEM_ERROR_CODES.contains(&code)
}

fn validate_key_value(value: &str) -> Result<(), ProtocolError> {
    if value.is_empty() {
        return Err(error("bad_request", "key must not be empty"));
    }
    if value.chars().count() > MAX_KEY_LEN {
        return Err(error(
            "bad_request",
            format!("key must be at most {MAX_KEY_LEN} characters"),
        ));
    }
    if contains_control(value) {
        return Err(error(
            "bad_request",
            "key must not contain control characters",
        ));
    }
    Ok(())
}

fn validate_subscriptions(values: Vec<String>) -> Result<Vec<String>, ProtocolError> {
    let mut keys: Vec<String> = Vec::new();
    for key in values {
        validate_subscription_name(&key)
            .map_err(|cause| error("bad_request", format!("invalid subscription name: {cause}")))?;
        if keys.iter().any(|known| known == &key) {
            continue;
        }
        if keys.len() >= MAX_SUBSCRIPTIONS_PER_POLL {
            return Err(error(
                "bad_request",
                format!("at most {MAX_SUBSCRIPTIONS_PER_POLL} subscriptions are allowed"),
            ));
        }
        keys.push(key);
    }
    Ok(keys)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PollMode {
    Poll,
    Check,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollRequest {
    pub mode: PollMode,
    pub wait_ms: u64,
    pub agent_version: Option<String>,
    pub subscriptions: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PollRequestJson {
    protocol: u64,
    action: PollActionJson,
    #[serde(default)]
    agent_version: Option<String>,
    #[serde(default)]
    timeout_ms: Option<u64>,
    #[serde(default)]
    subscriptions: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum PollActionJson {
    Poll,
    Check,
}

pub fn parse_poll_request(input: &str) -> Result<PollRequest, ProtocolError> {
    let request: PollRequestJson = parse_json(input)?;
    check_protocol(request.protocol)?;

    if let Some(version) = request.agent_version.as_deref() {
        validate_token(version, MAX_AGENT_VERSION_LEN, "agent_version")?;
    }
    let subscriptions = match request.subscriptions {
        Some(values) => Some(validate_subscriptions(values)?),
        None => None,
    };
    let (mode, wait_ms) = match request.action {
        PollActionJson::Poll => (PollMode::Poll, request.timeout_ms.unwrap_or(0)),
        PollActionJson::Check => (PollMode::Check, 0),
    };

    Ok(PollRequest {
        mode,
        wait_ms,
        agent_version: request.agent_version,
        subscriptions,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobSubscription {
    pub name: String,
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckSubscription {
    pub name: String,
    pub available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollResponse {
    Idle,
    Collect {
        batch_id: i64,
        job_uid: String,
        budget_ms: u64,
        deadline_ms: i64,
        subscriptions: Vec<JobSubscription>,
    },
    Check {
        client_slug: String,
        status: String,
        subscriptions: Vec<CheckSubscription>,
    },
    Error {
        code: String,
    },
}

pub fn render_poll_response(response: &PollResponse) -> String {
    let value = match response {
        PollResponse::Idle => json!({
            "protocol": PROTOCOL_VERSION,
            "action": "idle",
        }),
        PollResponse::Collect {
            batch_id,
            job_uid,
            budget_ms,
            deadline_ms,
            subscriptions,
        } => json!({
            "protocol": PROTOCOL_VERSION,
            "action": "collect",
            "batch_id": batch_id,
            "job_uid": job_uid,
            "budget_ms": budget_ms,
            "deadline_ms": deadline_ms,
            "subscriptions": subscriptions
                .iter()
                .map(|subscription| json!({
                    "name": subscription.name,
                    "timeout_ms": subscription.timeout_ms,
                }))
                .collect::<Vec<_>>(),
        }),
        PollResponse::Check {
            client_slug,
            status,
            subscriptions,
        } => json!({
            "protocol": PROTOCOL_VERSION,
            "action": "check",
            "client": {
                "slug": client_slug,
                "status": status,
            },
            "subscriptions": subscriptions
                .iter()
                .map(|subscription| json!({
                    "name": subscription.name,
                    "state": if subscription.available { "available" } else { "missing" },
                }))
                .collect::<Vec<_>>(),
        }),
        PollResponse::Error { code } => json!({
            "protocol": PROTOCOL_VERSION,
            "error": code,
        }),
    };
    value.to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResultItemStatus {
    Ok,
    Error { code: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultItem {
    pub name: String,
    pub status: ResultItemStatus,
    pub key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultRequest {
    pub job_uid: String,
    pub items: Vec<ResultItem>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SendRequestJson {
    protocol: u64,
    job_uid: String,
    items: Vec<ResultItemJson>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResultItemJson {
    subscription: String,
    status: ResultItemStatusJson,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ResultItemStatusJson {
    Ok,
    Error,
}

pub fn parse_result_request(input: &str) -> Result<ResultRequest, ProtocolError> {
    let request: SendRequestJson = parse_json(input)?;
    check_protocol(request.protocol)?;
    validate_token(&request.job_uid, MAX_JOB_UID_LEN, "job_uid")?;
    if request.items.len() > MAX_ITEMS {
        return Err(error(
            "bad_request",
            format!("at most {MAX_ITEMS} items are allowed"),
        ));
    }

    let mut items: Vec<ResultItem> = Vec::with_capacity(request.items.len());
    for item in request.items {
        validate_subscription_name(&item.subscription)
            .map_err(|cause| error("bad_request", format!("invalid subscription name: {cause}")))?;
        if items.iter().any(|known| known.name == item.subscription) {
            return Err(error(
                "bad_request",
                format!("duplicate item {}", item.subscription),
            ));
        }

        let (status, key) = match item.status {
            ResultItemStatusJson::Ok => {
                if item.error.is_some() {
                    return Err(error("bad_request", "ok item must not have error"));
                }
                let Some(key) = item.key else {
                    return Err(error("bad_request", "ok item must have key"));
                };
                validate_key_value(&key)?;
                (ResultItemStatus::Ok, Some(key))
            }
            ResultItemStatusJson::Error => {
                if item.key.is_some() {
                    return Err(error("bad_request", "error item must not have key"));
                }
                let Some(code) = item.error else {
                    return Err(error("bad_request", "error item must have error"));
                };
                if !is_item_error_code(&code) {
                    return Err(error(
                        "bad_request",
                        format!("unknown item error code: {code}"),
                    ));
                }
                (ResultItemStatus::Error { code }, None)
            }
        };

        items.push(ResultItem {
            name: item.subscription,
            status,
            key,
        });
    }

    Ok(ResultRequest {
        job_uid: request.job_uid,
        items,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportRequest {
    pub subscription: String,
    pub key: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportRequestJson {
    protocol: u64,
    subscription: String,
    key: String,
}

pub fn parse_report_request(input: &str) -> Result<ReportRequest, ProtocolError> {
    let request: ReportRequestJson = parse_json(input)?;
    check_protocol(request.protocol)?;
    validate_subscription_name(&request.subscription)
        .map_err(|cause| error("bad_request", format!("invalid subscription name: {cause}")))?;
    validate_key_value(&request.key)?;
    Ok(ReportRequest {
        subscription: request.subscription,
        key: request.key,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResultResponse {
    Ok,
    Error { code: String },
}

pub fn render_result_response(response: &ResultResponse) -> String {
    let value = match response {
        ResultResponse::Ok => json!({
            "protocol": PROTOCOL_VERSION,
            "action": "ok",
        }),
        ResultResponse::Error { code } => json!({
            "protocol": PROTOCOL_VERSION,
            "error": code,
        }),
    };
    value.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn parse(value: &str) -> Value {
        serde_json::from_str(value).unwrap()
    }

    #[test]
    fn parses_poll_and_check() {
        let poll = parse_poll_request(
            r#"{"protocol":2,"action":"poll","agent_version":"0.4.0","timeout_ms":25000,"subscriptions":["cli_a/a","cli_a/b"]}"#,
        )
        .unwrap();
        assert_eq!(poll.mode, PollMode::Poll);
        assert_eq!(poll.wait_ms, 25000);
        assert_eq!(poll.agent_version.as_deref(), Some("0.4.0"));
        assert_eq!(poll.subscriptions.unwrap(), vec!["cli_a/a", "cli_a/b"]);

        let check =
            parse_poll_request(r#"{"protocol":2,"action":"check","subscriptions":["cli_a/a"]}"#)
                .unwrap();
        assert_eq!(check.mode, PollMode::Check);
        assert_eq!(check.wait_ms, 0);
        assert_eq!(check.subscriptions.unwrap(), vec!["cli_a/a"]);
    }

    #[test]
    fn rejects_bad_protocol_json_and_fields() {
        assert_eq!(
            parse_poll_request(r#"{"protocol":1,"action":"poll"}"#)
                .unwrap_err()
                .code,
            "protocol_unsupported"
        );
        assert_eq!(
            parse_poll_request("PROTOCOL 1\nCHECK\nEND\n")
                .unwrap_err()
                .code,
            "bad_request"
        );
        assert_eq!(
            parse_poll_request(r#"{"protocol":2,"action":"wat"}"#)
                .unwrap_err()
                .code,
            "bad_request"
        );
        assert_eq!(
            parse_poll_request(r#"{"protocol":2,"action":"check","extra":1}"#)
                .unwrap_err()
                .code,
            "bad_request"
        );
    }

    #[test]
    fn subscriptions_are_deduplicated_and_limited() {
        let request = parse_poll_request(
            r#"{"protocol":2,"action":"check","subscriptions":["cli_a/b","cli_a/a","cli_a/b","cli_a/c","cli_a/a"]}"#,
        )
        .unwrap();
        assert_eq!(
            request.subscriptions.unwrap(),
            vec!["cli_a/b", "cli_a/a", "cli_a/c"]
        );

        let values: Vec<String> = (0..=MAX_SUBSCRIPTIONS_PER_POLL)
            .map(|index| format!("cli_a/s{index}"))
            .collect();
        let body = json!({
            "protocol": 2,
            "action": "check",
            "subscriptions": values,
        })
        .to_string();
        assert_eq!(parse_poll_request(&body).unwrap_err().code, "bad_request");
    }

    #[test]
    fn invalid_subscription_names_are_rejected() {
        assert_eq!(
            parse_poll_request(r#"{"protocol":2,"action":"check","subscriptions":["cli_a/a/b"]}"#)
                .unwrap_err()
                .code,
            "bad_request"
        );
        assert_eq!(
            parse_poll_request(r#"{"protocol":2,"action":"check","subscriptions":["../x"]}"#)
                .unwrap_err()
                .code,
            "bad_request"
        );
    }

    #[test]
    fn parses_result_and_requires_key_for_ok() {
        let request = parse_result_request(
            r#"{"protocol":2,"job_uid":"job_1","items":[{"subscription":"cli_a/a","status":"ok","key":"sk-1"},{"subscription":"cli_a/b","status":"error","error":"not_found"}]}"#,
        )
        .unwrap();
        assert_eq!(request.items.len(), 2);
        assert_eq!(request.items[0].key.as_deref(), Some("sk-1"));
        assert_eq!(
            request.items[1].status,
            ResultItemStatus::Error {
                code: "not_found".into()
            }
        );

        assert_eq!(
            parse_result_request(
                r#"{"protocol":2,"job_uid":"job_1","items":[{"subscription":"cli_a/a","status":"ok"}]}"#
            )
            .unwrap_err()
            .code,
            "bad_request"
        );
        assert_eq!(
            parse_result_request(
                r#"{"protocol":2,"job_uid":"job_1","items":[{"subscription":"cli_a/a","status":"error","key":"sk"}]}"#
            )
            .unwrap_err()
            .code,
            "bad_request"
        );
    }

    #[test]
    fn result_rejects_duplicates_bad_codes_and_control_chars() {
        assert_eq!(
            parse_result_request(
                r#"{"protocol":2,"job_uid":"job_1","items":[{"subscription":"cli_a/a","status":"error","error":"timeout"},{"subscription":"cli_a/a","status":"error","error":"timeout"}]}"#
            )
            .unwrap_err()
            .code,
            "bad_request"
        );
        assert_eq!(
            parse_result_request(
                r#"{"protocol":2,"job_uid":"job_1","items":[{"subscription":"cli_a/a","status":"error","error":"nope"}]}"#
            )
            .unwrap_err()
            .code,
            "bad_request"
        );
        assert_eq!(
            parse_result_request(
                r#"{"protocol":2,"job_uid":"job_1","items":[{"subscription":"cli_a/a","status":"ok","key":"sk\n1"}]}"#
            )
            .unwrap_err()
            .code,
            "bad_request"
        );
    }

    #[test]
    fn result_rejects_more_than_eight_items() {
        let items: Vec<Value> = (0..=MAX_ITEMS)
            .map(|index| {
                json!({
                    "subscription": format!("cli_a/s{index}"),
                    "status": "error",
                    "error": "timeout",
                })
            })
            .collect();
        let body = json!({
            "protocol": 2,
            "job_uid": "job_1",
            "items": items,
        })
        .to_string();
        assert_eq!(parse_result_request(&body).unwrap_err().code, "bad_request");
    }

    #[test]
    fn parses_report_request() {
        let request =
            parse_report_request(r#"{"protocol":2,"subscription":"cli_a/a","key":"sk-1"}"#)
                .unwrap();
        assert_eq!(request.subscription, "cli_a/a");
        assert_eq!(request.key, "sk-1");

        assert_eq!(
            parse_report_request(r#"{"protocol":1,"subscription":"cli_a/a","key":"sk-1"}"#)
                .unwrap_err()
                .code,
            "protocol_unsupported"
        );
        assert_eq!(
            parse_report_request(r#"{"protocol":2,"subscription":"bad","key":"sk-1"}"#)
                .unwrap_err()
                .code,
            "bad_request"
        );
        assert_eq!(
            parse_report_request(r#"{"protocol":2,"subscription":"cli_a/a"}"#)
                .unwrap_err()
                .code,
            "bad_request"
        );
    }

    #[test]
    fn renders_poll_responses_as_json() {
        let idle = parse(&render_poll_response(&PollResponse::Idle));
        assert_eq!(idle["protocol"], 2);
        assert_eq!(idle["action"], "idle");

        let collect = parse(&render_poll_response(&PollResponse::Collect {
            batch_id: 12,
            job_uid: "job_01J8Z3M9".into(),
            budget_ms: 54321,
            deadline_ms: 1_795_888_015_601,
            subscriptions: vec![
                JobSubscription {
                    name: "cli_ab12/claude-main".into(),
                    timeout_ms: 5000,
                },
                JobSubscription {
                    name: "cli_ab12/codex-main".into(),
                    timeout_ms: 4000,
                },
            ],
        }));
        assert_eq!(collect["protocol"], 2);
        assert_eq!(collect["action"], "collect");
        assert_eq!(collect["batch_id"], 12);
        assert_eq!(collect["job_uid"], "job_01J8Z3M9");
        assert_eq!(collect["budget_ms"], 54321);
        assert_eq!(collect["deadline_ms"], 1_795_888_015_601_i64);
        assert_eq!(collect["subscriptions"][0]["name"], "cli_ab12/claude-main");
        assert_eq!(collect["subscriptions"][0]["timeout_ms"], 5000);
        assert_eq!(collect["subscriptions"][1]["timeout_ms"], 4000);

        let check = parse(&render_poll_response(&PollResponse::Check {
            client_slug: "cli_ab12".into(),
            status: "active".into(),
            subscriptions: vec![
                CheckSubscription {
                    name: "cli_ab12/claude-main".into(),
                    available: true,
                },
                CheckSubscription {
                    name: "cli_ab12/codex-main".into(),
                    available: false,
                },
            ],
        }));
        assert_eq!(check["action"], "check");
        assert_eq!(check["client"]["slug"], "cli_ab12");
        assert_eq!(check["client"]["status"], "active");
        assert_eq!(check["subscriptions"][0]["state"], "available");
        assert_eq!(check["subscriptions"][1]["state"], "missing");

        let error = parse(&render_poll_response(&PollResponse::Error {
            code: "bad_request".into(),
        }));
        assert_eq!(error["protocol"], 2);
        assert_eq!(error["error"], "bad_request");
    }

    #[test]
    fn renders_result_responses_as_json() {
        let ok = parse(&render_result_response(&ResultResponse::Ok));
        assert_eq!(ok["protocol"], 2);
        assert_eq!(ok["action"], "ok");

        let error = parse(&render_result_response(&ResultResponse::Error {
            code: "bad_request".into(),
        }));
        assert_eq!(error["protocol"], 2);
        assert_eq!(error["error"], "bad_request");
    }
}
