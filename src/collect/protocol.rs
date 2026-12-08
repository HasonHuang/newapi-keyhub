use crate::collect::subscription::validate_subscription_key;
use crate::validation::{MAX_KEY_LEN, MAX_MODEL_LEN, MAX_MODELS};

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

/// Split the request into body lines.
///
/// The function ignores empty lines. It removes one trailing `\r` per line.
/// It checks the `PROTOCOL 1` header and the final `END`.
fn envelope_lines(input: &str) -> Result<Vec<&str>, ProtocolError> {
    let lines: Vec<&str> = input
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .filter(|line| !line.is_empty())
        .collect();

    if lines.is_empty() {
        return Err(error(
            "bad_request",
            "request must start with PROTOCOL 1 and end with END",
        ));
    }
    if lines[0] != "PROTOCOL 1" {
        let code = if lines[0].starts_with("PROTOCOL ") {
            "protocol_unsupported"
        } else {
            "bad_request"
        };
        return Err(error(code, "first line must be PROTOCOL 1"));
    }
    if lines.len() < 2 || lines[lines.len() - 1] != "END" {
        return Err(error("bad_request", "last line must be END"));
    }

    let body = &lines[1..lines.len() - 1];
    if body.contains(&"END") {
        return Err(error("bad_request", "END must be the last line"));
    }
    Ok(body.to_vec())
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

pub fn parse_poll_request(input: &str) -> Result<PollRequest, ProtocolError> {
    let body = envelope_lines(input)?;
    let mut mode = None;
    let mut wait_ms = 0_u64;
    let mut agent_version = None;
    let mut subscriptions = None;

    for line in body {
        let (verb, rest) = match line.split_once(' ') {
            Some((verb, rest)) => (verb, Some(rest)),
            None => (line, None),
        };

        match verb {
            "POLL" => {
                if mode.is_some() {
                    return Err(error(
                        "bad_request",
                        "POLL or CHECK must appear exactly once",
                    ));
                }
                let Some(value) = rest else {
                    return Err(error("bad_request", "POLL needs a wait in milliseconds"));
                };
                if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err(error(
                        "bad_request",
                        "POLL wait must be an unsigned decimal",
                    ));
                }
                wait_ms = value
                    .parse::<u64>()
                    .map_err(|_| error("bad_request", "POLL wait is too large"))?;
                mode = Some(PollMode::Poll);
            }
            "CHECK" => {
                if mode.is_some() {
                    return Err(error(
                        "bad_request",
                        "POLL or CHECK must appear exactly once",
                    ));
                }
                if rest.is_some() {
                    return Err(error("bad_request", "CHECK takes no arguments"));
                }
                mode = Some(PollMode::Check);
            }
            "AGENT_VERSION" => {
                if agent_version.is_some() {
                    return Err(error(
                        "bad_request",
                        "AGENT_VERSION must appear at most once",
                    ));
                }
                let Some(value) = rest else {
                    return Err(error("bad_request", "AGENT_VERSION needs a value"));
                };
                validate_token(value, MAX_AGENT_VERSION_LEN, "AGENT_VERSION")?;
                agent_version = Some(value.to_string());
            }
            "SUBSCRIPTIONS" => {
                if subscriptions.is_some() {
                    return Err(error(
                        "bad_request",
                        "SUBSCRIPTIONS must appear at most once",
                    ));
                }
                let keys = match rest {
                    None => Vec::new(),
                    Some(rest) => {
                        let mut keys: Vec<String> = Vec::new();
                        for key in rest.split(' ') {
                            validate_subscription_key(key).map_err(|cause| {
                                error("bad_request", format!("invalid SUBSCRIPTIONS key: {cause}"))
                            })?;
                            if !keys.iter().any(|known| known == key) {
                                if keys.len() >= MAX_SUBSCRIPTIONS_PER_POLL {
                                    return Err(error(
                                        "bad_request",
                                        format!(
                                            "at most {MAX_SUBSCRIPTIONS_PER_POLL} SUBSCRIPTIONS keys are allowed"
                                        ),
                                    ));
                                }
                                keys.push(key.to_string());
                            }
                        }
                        keys
                    }
                };
                subscriptions = Some(keys);
            }
            _ => {
                return Err(error("bad_request", format!("unknown field line: {line}")));
            }
        }
    }

    let Some(mode) = mode else {
        return Err(error("bad_request", "POLL or CHECK is required"));
    };

    Ok(PollRequest {
        mode,
        wait_ms,
        agent_version,
        subscriptions,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobSubscription {
    pub subscription_key: String,
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckSubscription {
    pub subscription_key: String,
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
    let mut output = String::from("PROTOCOL 1\n");
    match response {
        PollResponse::Idle => output.push_str("IDLE\n"),
        PollResponse::Collect {
            batch_id,
            job_uid,
            budget_ms,
            deadline_ms,
            subscriptions,
        } => {
            output.push_str(&format!(
                "COLLECT {batch_id} {job_uid} {budget_ms} {deadline_ms}\n"
            ));
            for subscription in subscriptions {
                output.push_str(&format!(
                    "SUBSCRIPTION {} {}\n",
                    subscription.subscription_key, subscription.timeout_ms
                ));
            }
        }
        PollResponse::Check {
            client_slug,
            status,
            subscriptions,
        } => {
            output.push_str(&format!("OK {client_slug} {status}\n"));
            for subscription in subscriptions {
                let state = if subscription.available {
                    "available"
                } else {
                    "missing"
                };
                output.push_str(&format!(
                    "SUBSCRIPTION {} {state}\n",
                    subscription.subscription_key
                ));
            }
        }
        PollResponse::Error { code } => output.push_str(&format!("ERROR {code}\n")),
    }
    output.push_str("END\n");
    output
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResultItemStatus {
    Ok,
    Error { code: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultItem {
    pub subscription_key: String,
    pub status: ResultItemStatus,
    pub key: Option<String>,
    pub models: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultRequest {
    pub job_uid: String,
    pub items: Vec<ResultItem>,
}

pub fn parse_result_request(input: &str) -> Result<ResultRequest, ProtocolError> {
    let body = envelope_lines(input)?;
    let mut job_uid: Option<String> = None;
    let mut items: Vec<ResultItem> = Vec::new();
    let mut current: Option<ResultItem> = None;
    let mut has_key = false;
    let mut has_models = false;

    for line in body {
        if line.starts_with("ITEM ") {
            let item = parse_item_line(line)?;

            if let Some(previous) = current.take() {
                finish_item(&previous, has_key)?;
                items.push(previous);
            }
            if items.len() >= MAX_ITEMS {
                return Err(error(
                    "bad_request",
                    format!("at most {MAX_ITEMS} ITEM lines are allowed"),
                ));
            }
            if items
                .iter()
                .any(|known| known.subscription_key == item.subscription_key)
            {
                return Err(error(
                    "bad_request",
                    format!("duplicate ITEM {}", item.subscription_key),
                ));
            }
            current = Some(item);
            has_key = false;
            has_models = false;
            continue;
        }

        if line == "RESULT" || line.starts_with("RESULT ") {
            if job_uid.is_some() {
                return Err(error("bad_request", "RESULT must appear exactly once"));
            }
            if current.is_some() || !items.is_empty() {
                return Err(error("bad_request", "RESULT must come before ITEM"));
            }
            let Some(value) = line.strip_prefix("RESULT ") else {
                return Err(error("bad_request", "RESULT needs a job uid"));
            };
            validate_token(value, MAX_JOB_UID_LEN, "RESULT")?;
            job_uid = Some(value.to_string());
            continue;
        }

        if let Some(value) = line.strip_prefix("KEY\t") {
            let Some(item) = current.as_mut() else {
                return Err(error("bad_request", "KEY must follow an OK ITEM"));
            };
            if matches!(&item.status, ResultItemStatus::Error { .. }) {
                return Err(error("bad_request", "ERROR item must not have KEY"));
            }
            if has_key {
                return Err(error("bad_request", "ITEM must have exactly one KEY"));
            }
            validate_key_value(value)?;
            item.key = Some(value.to_string());
            has_key = true;
            continue;
        }

        if let Some(value) = line.strip_prefix("MODELS\t") {
            let Some(item) = current.as_mut() else {
                return Err(error("bad_request", "MODELS must follow an OK ITEM"));
            };
            if matches!(&item.status, ResultItemStatus::Error { .. }) {
                return Err(error("bad_request", "ERROR item must not have MODELS"));
            }
            if has_models {
                return Err(error("bad_request", "ITEM must have at most one MODELS"));
            }
            item.models = parse_models(value)?;
            has_models = true;
            continue;
        }

        return Err(error("bad_request", format!("unknown field line: {line}")));
    }

    if let Some(item) = current.take() {
        finish_item(&item, has_key)?;
        items.push(item);
    }

    let Some(job_uid) = job_uid else {
        return Err(error("bad_request", "RESULT is required"));
    };

    Ok(ResultRequest { job_uid, items })
}

fn parse_item_line(line: &str) -> Result<ResultItem, ProtocolError> {
    let Some(rest) = line.strip_prefix("ITEM ") else {
        return Err(error("bad_request", "malformed ITEM line"));
    };
    let parts: Vec<&str> = rest.split(' ').collect();
    let Some(subscription_key) = parts.first().copied() else {
        return Err(error("bad_request", "ITEM needs a subscription key"));
    };
    validate_subscription_key(subscription_key).map_err(|cause| {
        error(
            "bad_request",
            format!("invalid ITEM subscription key: {cause}"),
        )
    })?;

    let status = match parts.get(1).copied() {
        Some("OK") if parts.len() == 2 => ResultItemStatus::Ok,
        Some("ERROR") if parts.len() == 3 => {
            let code = parts[2];
            if !is_item_error_code(code) {
                return Err(error(
                    "bad_request",
                    format!("unknown item error code: {code}"),
                ));
            }
            ResultItemStatus::Error {
                code: code.to_string(),
            }
        }
        _ => {
            return Err(error(
                "bad_request",
                "ITEM must be `ITEM <subscription_key> OK` or `ITEM <subscription_key> ERROR <code>`",
            ));
        }
    };

    Ok(ResultItem {
        subscription_key: subscription_key.to_string(),
        status,
        key: None,
        models: Vec::new(),
    })
}

fn finish_item(item: &ResultItem, has_key: bool) -> Result<(), ProtocolError> {
    if matches!(&item.status, ResultItemStatus::Ok) && !has_key {
        return Err(error("bad_request", "OK item must have exactly one KEY"));
    }
    Ok(())
}

fn validate_key_value(value: &str) -> Result<(), ProtocolError> {
    if value.is_empty() {
        return Err(error("bad_request", "KEY must not be empty"));
    }
    if value.chars().count() > MAX_KEY_LEN {
        return Err(error(
            "bad_request",
            format!("KEY must be at most {MAX_KEY_LEN} characters"),
        ));
    }
    if contains_control(value) {
        return Err(error(
            "bad_request",
            "KEY must not contain control characters",
        ));
    }
    Ok(())
}

fn parse_models(value: &str) -> Result<Vec<String>, ProtocolError> {
    let mut models: Vec<String> = Vec::new();
    for raw in value.split(',') {
        let model = raw.trim();
        if model.is_empty() {
            return Err(error("bad_request", "MODELS values must not be empty"));
        }
        if model.chars().count() > MAX_MODEL_LEN {
            return Err(error(
                "bad_request",
                format!("each MODELS value must be at most {MAX_MODEL_LEN} characters"),
            ));
        }
        if contains_control(model) {
            return Err(error(
                "bad_request",
                "MODELS values must not contain control characters",
            ));
        }
        if !models.iter().any(|known| known == model) {
            models.push(model.to_string());
        }
    }
    if models.len() > MAX_MODELS {
        return Err(error(
            "bad_request",
            format!("MODELS must have at most {MAX_MODELS} values"),
        ));
    }
    Ok(models)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResultResponse {
    Ok,
    Error { code: String },
}

pub fn render_result_response(response: &ResultResponse) -> String {
    let mut output = String::from("PROTOCOL 1\n");
    match response {
        ResultResponse::Ok => output.push_str("OK\n"),
        ResultResponse::Error { code } => output.push_str(&format!("ERROR {code}\n")),
    }
    output.push_str("END\n");
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_poll_and_check() {
        let poll = parse_poll_request(
            "PROTOCOL 1\nPOLL 25000\nAGENT_VERSION 0.1.0\nSUBSCRIPTIONS a b\nEND\n",
        )
        .unwrap();
        assert_eq!(poll.mode, PollMode::Poll);
        assert_eq!(poll.wait_ms, 25000);
        assert_eq!(poll.subscriptions.unwrap(), vec!["a", "b"]);
        let check = parse_poll_request("PROTOCOL 1\nCHECK\nSUBSCRIPTIONS a\nEND\n").unwrap();
        assert_eq!(check.mode, PollMode::Check);
    }

    #[test]
    fn rejects_missing_protocol_end_and_unknown_verb() {
        assert!(parse_poll_request("POLL 0\nEND\n").is_err());
        assert!(parse_poll_request("PROTOCOL 1\nPOLL 0\n").is_err());
        assert!(parse_poll_request("PROTOCOL 1\nWAT\nEND\n").is_err());
    }

    #[test]
    fn parses_result_and_requires_key_for_ok() {
        let req = parse_result_request(
            "PROTOCOL 1\nRESULT job_1\nITEM a OK\nKEY\tsk-1\nMODELS\tm1,m2\nITEM b ERROR not_found\nEND\n",
        )
        .unwrap();
        assert_eq!(req.items.len(), 2);
        assert_eq!(req.items[0].key.as_deref(), Some("sk-1"));
        assert_eq!(req.items[0].models, vec!["m1", "m2"]);
        assert!(parse_result_request("PROTOCOL 1\nRESULT job_1\nITEM a OK\nEND\n").is_err());
    }

    #[test]
    fn rejects_control_chars_and_duplicate_items() {
        assert!(
            parse_result_request("PROTOCOL 1\nRESULT j\nITEM a OK\nKEY\tsk\r1\nEND\n").is_err()
        );
        assert!(
            parse_result_request(
                "PROTOCOL 1\nRESULT j\nITEM a OK\nKEY\tsk\nITEM a OK\nKEY\tsk\nEND\n"
            )
            .is_err()
        );
    }

    #[test]
    fn renders_poll_responses_exactly() {
        assert_eq!(
            render_poll_response(&PollResponse::Idle),
            "PROTOCOL 1\nIDLE\nEND\n"
        );
        assert_eq!(
            render_poll_response(&PollResponse::Collect {
                batch_id: 12,
                job_uid: "job_01J8Z3M9".into(),
                budget_ms: 54321,
                deadline_ms: 1795888015601,
                subscriptions: vec![
                    JobSubscription {
                        subscription_key: "claude-main".into(),
                        timeout_ms: 5000,
                    },
                    JobSubscription {
                        subscription_key: "codex-main".into(),
                        timeout_ms: 5000,
                    },
                ],
            }),
            "PROTOCOL 1\nCOLLECT 12 job_01J8Z3M9 54321 1795888015601\nSUBSCRIPTION claude-main 5000\nSUBSCRIPTION codex-main 5000\nEND\n"
        );
        assert_eq!(
            render_poll_response(&PollResponse::Check {
                client_slug: "cli_ab12".into(),
                status: "active".into(),
                subscriptions: vec![
                    CheckSubscription {
                        subscription_key: "claude-main".into(),
                        available: true,
                    },
                    CheckSubscription {
                        subscription_key: "codex-main".into(),
                        available: false,
                    },
                ],
            }),
            "PROTOCOL 1\nOK cli_ab12 active\nSUBSCRIPTION claude-main available\nSUBSCRIPTION codex-main missing\nEND\n"
        );
        assert_eq!(
            render_poll_response(&PollResponse::Error {
                code: "bad_request".into()
            }),
            "PROTOCOL 1\nERROR bad_request\nEND\n"
        );
    }

    #[test]
    fn renders_result_responses_exactly() {
        assert_eq!(
            render_result_response(&ResultResponse::Ok),
            "PROTOCOL 1\nOK\nEND\n"
        );
        assert_eq!(
            render_result_response(&ResultResponse::Error {
                code: "bad_request".into()
            }),
            "PROTOCOL 1\nERROR bad_request\nEND\n"
        );
    }

    #[test]
    fn subscriptions_are_deduplicated_in_order() {
        let request =
            parse_poll_request("PROTOCOL 1\nCHECK\nSUBSCRIPTIONS b a b c a\nEND\n").unwrap();
        assert_eq!(request.subscriptions.unwrap(), vec!["b", "a", "c"]);

        let empty = parse_poll_request("PROTOCOL 1\nCHECK\nSUBSCRIPTIONS\nEND\n").unwrap();
        assert_eq!(empty.subscriptions.unwrap(), Vec::<String>::new());
    }

    #[test]
    fn subscriptions_with_invalid_key_are_rejected() {
        assert!(parse_poll_request("PROTOCOL 1\nCHECK\nSUBSCRIPTIONS a/b\nEND\n").is_err());
        assert!(parse_poll_request("PROTOCOL 1\nCHECK\nSUBSCRIPTIONS ok ../x\nEND\n").is_err());
    }

    #[test]
    fn poll_rejects_too_many_subscriptions() {
        let keys: Vec<String> = (0..=MAX_SUBSCRIPTIONS_PER_POLL)
            .map(|index| format!("s{index}"))
            .collect();
        let body = format!("PROTOCOL 1\nCHECK\nSUBSCRIPTIONS {}\nEND\n", keys.join(" "));

        let error = parse_poll_request(&body).unwrap_err();

        assert_eq!(error.code, "bad_request");
    }

    #[test]
    fn poll_and_check_conflict_and_cannot_repeat() {
        assert!(parse_poll_request("PROTOCOL 1\nPOLL 0\nCHECK\nEND\n").is_err());
        assert!(parse_poll_request("PROTOCOL 1\nPOLL 0\nPOLL 0\nEND\n").is_err());
        assert!(parse_poll_request("PROTOCOL 1\nCHECK\nCHECK\nEND\n").is_err());
        assert!(parse_poll_request("PROTOCOL 1\nEND\n").is_err());
    }

    #[test]
    fn poll_rejects_signed_and_non_numeric_waits() {
        assert!(parse_poll_request("PROTOCOL 1\nPOLL -1\nEND\n").is_err());
        assert!(parse_poll_request("PROTOCOL 1\nPOLL abc\nEND\n").is_err());
        assert!(parse_poll_request("PROTOCOL 1\nPOLL 18446744073709551616\nEND\n").is_err());
    }

    #[test]
    fn rejects_bad_envelopes() {
        assert!(parse_poll_request("PROTOCOL 1\nCHECK\n").is_err());
        assert!(parse_poll_request("CHECK\nEND\n").is_err());
        assert!(parse_poll_request("PROTOCOL 2\nCHECK\nEND\n").is_err());
        assert!(parse_poll_request("PROTOCOL 1\nCHECK\nEND\nWAT\n").is_err());
    }

    #[test]
    fn result_rejects_unknown_body_verb() {
        assert!(parse_result_request("PROTOCOL 1\nRESULT j\nWAT\nEND\n").is_err());
        assert!(parse_result_request("PROTOCOL 1\nITEM a OK\nKEY\tsk\nEND\n").is_err());
    }

    #[test]
    fn error_item_rejects_key_and_models() {
        assert!(
            parse_result_request("PROTOCOL 1\nRESULT j\nITEM a ERROR timeout\nKEY\tsk\nEND\n")
                .is_err()
        );
        assert!(
            parse_result_request("PROTOCOL 1\nRESULT j\nITEM a ERROR timeout\nMODELS\tm1\nEND\n")
                .is_err()
        );
    }

    #[test]
    fn result_rejects_unknown_error_code() {
        assert!(parse_result_request("PROTOCOL 1\nRESULT j\nITEM a ERROR nope\nEND\n").is_err());
        assert!(parse_result_request("PROTOCOL 1\nRESULT j\nITEM a ERROR MIXED\nEND\n").is_err());
    }

    #[test]
    fn result_accepts_at_most_max_models() {
        let accepted = (0..MAX_MODELS)
            .map(|index| format!("m{index}"))
            .collect::<Vec<_>>()
            .join(",");
        let line = format!("PROTOCOL 1\nRESULT j\nITEM a OK\nKEY\tsk\nMODELS\t{accepted}\nEND\n");
        assert_eq!(
            parse_result_request(&line).unwrap().items[0].models.len(),
            MAX_MODELS
        );

        let rejected = (0..=MAX_MODELS)
            .map(|index| format!("m{index}"))
            .collect::<Vec<_>>()
            .join(",");
        let line = format!("PROTOCOL 1\nRESULT j\nITEM a OK\nKEY\tsk\nMODELS\t{rejected}\nEND\n");
        assert!(parse_result_request(&line).is_err());
    }

    #[test]
    fn result_deduplicates_models_before_limit() {
        let models = (0..MAX_MODELS)
            .map(|index| format!("m{index}"))
            .collect::<Vec<_>>()
            .join(",");
        let doubled = format!("{models},{models}");
        let line = format!("PROTOCOL 1\nRESULT j\nITEM a OK\nKEY\tsk\nMODELS\t{doubled}\nEND\n");
        let parsed = parse_result_request(&line).unwrap();
        assert_eq!(parsed.items[0].models.len(), MAX_MODELS);
    }

    #[test]
    fn result_rejects_key_longer_than_max() {
        let key = "x".repeat(MAX_KEY_LEN + 1);
        let line = format!("PROTOCOL 1\nRESULT j\nITEM a OK\nKEY\t{key}\nEND\n");
        assert!(parse_result_request(&line).is_err());

        let key = "x".repeat(MAX_KEY_LEN);
        let line = format!("PROTOCOL 1\nRESULT j\nITEM a OK\nKEY\t{key}\nEND\n");
        assert!(parse_result_request(&line).is_ok());
    }

    #[test]
    fn result_rejects_model_longer_than_max() {
        let model = "m".repeat(MAX_MODEL_LEN + 1);
        let line = format!("PROTOCOL 1\nRESULT j\nITEM a OK\nKEY\tsk\nMODELS\t{model}\nEND\n");
        assert!(parse_result_request(&line).is_err());
    }

    #[test]
    fn result_rejects_duplicate_result_header() {
        assert!(
            parse_result_request("PROTOCOL 1\nRESULT j\nRESULT j\nITEM a OK\nKEY\tsk\nEND\n")
                .is_err()
        );
        assert!(
            parse_result_request("PROTOCOL 1\nRESULT j\nITEM a OK\nKEY\tsk\nRESULT j\nEND\n")
                .is_err()
        );
    }

    #[test]
    fn result_rejects_more_than_eight_items() {
        let mut body = String::from("PROTOCOL 1\nRESULT j\n");
        for index in 0..=8 {
            body.push_str(&format!("ITEM s{index} ERROR timeout\n"));
        }
        body.push_str("END\n");
        assert!(parse_result_request(&body).is_err());

        let mut body = String::from("PROTOCOL 1\nRESULT j\n");
        for index in 0..8 {
            body.push_str(&format!("ITEM s{index} ERROR timeout\n"));
        }
        body.push_str("END\n");
        assert!(parse_result_request(&body).is_ok());
    }

    #[test]
    fn version_mismatch_uses_its_own_code() {
        assert_eq!(
            parse_poll_request("PROTOCOL 2\nCHECK\nEND\n")
                .unwrap_err()
                .code,
            "protocol_unsupported"
        );
        assert_eq!(
            parse_result_request("PROTOCOL 0\nRESULT j\nEND\n")
                .unwrap_err()
                .code,
            "protocol_unsupported"
        );
    }

    #[test]
    fn envelope_errors_use_bad_request() {
        assert_eq!(
            parse_poll_request("CHECK\nEND\n").unwrap_err().code,
            "bad_request"
        );
        assert_eq!(
            parse_poll_request("PROTOCOL 1\nCHECK\n").unwrap_err().code,
            "bad_request"
        );
        assert_eq!(
            parse_poll_request("PROTOCOL 1\nCHECK\nEND\nWAT\n")
                .unwrap_err()
                .code,
            "bad_request"
        );
        assert_eq!(
            parse_poll_request("PROTOCOL 1\nCHECK\nEND\nEND\n")
                .unwrap_err()
                .code,
            "bad_request"
        );
    }

    #[test]
    fn field_errors_use_bad_request() {
        assert_eq!(
            parse_poll_request("PROTOCOL 1\nPOLL 0\nAGENT_VERSION a\nAGENT_VERSION b\nEND\n")
                .unwrap_err()
                .code,
            "bad_request"
        );
        assert_eq!(
            parse_poll_request("PROTOCOL 1\nCHECK\nSUBSCRIPTIONS a\nSUBSCRIPTIONS b\nEND\n")
                .unwrap_err()
                .code,
            "bad_request"
        );
        assert_eq!(
            parse_result_request("PROTOCOL 1\nRESULT bad uid\nITEM a OK\nKEY\tsk\nEND\n")
                .unwrap_err()
                .code,
            "bad_request"
        );
        assert_eq!(
            parse_result_request("PROTOCOL 1\nRESULT j\nITEM a OK\nKEY\tsk\nKEY\tsk2\nEND\n")
                .unwrap_err()
                .code,
            "bad_request"
        );
    }

    #[test]
    fn unknown_key_like_field_is_an_unknown_field() {
        let error =
            parse_result_request("PROTOCOL 1\nRESULT j\nITEM a OK\nKEYBOARD x\nKEY\tsk\nEND\n")
                .unwrap_err();
        assert!(error.message.contains("unknown field line"));
    }

    #[test]
    fn poll_zero_is_valid() {
        let request = parse_poll_request("PROTOCOL 1\nPOLL 0\nEND\n").unwrap();
        assert_eq!(request.mode, PollMode::Poll);
        assert_eq!(request.wait_ms, 0);
    }
}
