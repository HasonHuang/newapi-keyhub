use std::collections::BTreeMap;
use std::time::Duration;

use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::model::KeyMode;

const ACCEPT_HEADER: &str = "application/json, text/plain, */*";
const RESPONSE_SNIPPET_CHARS: usize = 800;

#[derive(Clone)]
pub struct NewApiClient {
    http: reqwest::Client,
    base_url: String,
    token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateOutcome {
    pub http_status: u16,
    pub response_snippet: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelInfo {
    pub id: i64,
    pub name: String,
    #[serde(rename = "type", default)]
    pub channel_type: Option<i64>,
    #[serde(default)]
    pub status: Option<i64>,
    #[serde(default)]
    pub channel_info: Option<ChannelRuntimeInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelRuntimeInfo {
    #[serde(default)]
    pub is_multi_key: bool,
    #[serde(default)]
    pub multi_key_size: Option<i64>,
    #[serde(default)]
    pub multi_key_mode: Option<String>,
    /// NewAPI stores only non-default key statuses here. Each entry is a
    /// disabled key. The map key is the key index.
    #[serde(default)]
    pub multi_key_status_list: Option<BTreeMap<String, i64>>,
}

impl ChannelInfo {
    /// Returns `None` when NewAPI did not return channel runtime metadata.
    pub fn multi_key_state(&self) -> Option<bool> {
        self.channel_info.as_ref().map(|info| info.is_multi_key)
    }

    /// Number of keys with a stored non-enabled status.
    ///
    /// Returns `None` when NewAPI did not return the status list.
    pub fn disabled_key_count(&self) -> Option<i64> {
        self.channel_info
            .as_ref()
            .and_then(|info| info.multi_key_status_list.as_ref())
            .map(|list| list.values().filter(|status| **status != 1).count() as i64)
    }
}

#[derive(Debug, Error)]
pub enum NewApiError {
    #[error("NewAPI is not configured")]
    NotConfigured,
    #[error("cannot read NewAPI settings: {0}")]
    Configuration(String),
    #[error("refusing to send an empty key list")]
    EmptyKeys,
    #[error("invalid key list: {0}")]
    InvalidKeys(String),
    #[error("network error: {0}")]
    Network(String),
    #[error("HTTP {status}: {body}")]
    Http {
        status: u16,
        body: String,
        retry_after_secs: Option<u64>,
    },
    #[error("NewAPI rejected the request: {0}")]
    Rejected(String),
    #[error("invalid NewAPI response: {0}")]
    InvalidResponse(String),
}

impl NewApiError {
    pub fn retryable(&self) -> bool {
        match self {
            Self::Network(_) => true,
            Self::Http { status, .. } => *status == 408 || *status == 429 || *status >= 500,
            Self::NotConfigured
            | Self::Configuration(_)
            | Self::EmptyKeys
            | Self::InvalidKeys(_)
            | Self::Rejected(_)
            | Self::InvalidResponse(_) => false,
        }
    }

    pub fn http_status(&self) -> Option<u16> {
        match self {
            Self::Http { status, .. } => Some(*status),
            _ => None,
        }
    }

    pub fn retry_after_secs(&self) -> Option<u64> {
        match self {
            Self::Http {
                retry_after_secs, ..
            } => *retry_after_secs,
            _ => None,
        }
    }
}

impl NewApiClient {
    pub fn new(host: &str, token: &str, timeout_secs: u64) -> Result<Self, NewApiError> {
        let base_url = host.trim().trim_end_matches('/').to_string();
        if base_url.is_empty() || token.trim().is_empty() {
            return Err(NewApiError::NotConfigured);
        }
        if !base_url.starts_with("http://") && !base_url.starts_with("https://") {
            return Err(NewApiError::InvalidResponse(
                "NewAPI host must start with http:// or https://".into(),
            ));
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(timeout_secs.max(1)))
            .redirect(Policy::none())
            .user_agent(concat!("newapi-keyhub/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|error| NewApiError::Network(error.to_string()))?;
        Ok(Self {
            http,
            base_url,
            token: token.trim().to_string(),
        })
    }

    pub async fn update_channel_keys(
        &self,
        channel_id: i64,
        keys: &[String],
        mode: KeyMode,
    ) -> Result<UpdateOutcome, NewApiError> {
        let keys = normalize_keys(keys)?;
        let payload = serde_json::json!({
            "id": channel_id,
            "key": keys.join("\n"),
            "key_mode": mode.as_str(),
        });
        let response = self
            .http
            .put(format!("{}/api/channel/", self.base_url))
            .header(reqwest::header::ACCEPT, ACCEPT_HEADER)
            .bearer_auth(&self.token)
            .json(&payload)
            .send()
            .await
            .map_err(|error| NewApiError::Network(error.to_string()))?;
        let status = response.status();
        let retry_after = retry_after_secs(response.headers());
        let body = response
            .text()
            .await
            .map_err(|error| NewApiError::Network(error.to_string()))?;

        ensure_success(status.as_u16(), &body, retry_after, &keys, Some(channel_id))?;
        Ok(UpdateOutcome {
            http_status: status.as_u16(),
            response_snippet: snippet(&redact(&body, &keys)),
        })
    }

    /// Clear every stored multi-key status on one channel.
    ///
    /// This enables manual and automatic disabled keys. NewAPI also restores
    /// the channel when all keys were disabled.
    pub async fn enable_all_keys(&self, channel_id: i64) -> Result<UpdateOutcome, NewApiError> {
        let payload = serde_json::json!({
            "channel_id": channel_id,
            "action": "enable_all_keys",
        });
        let response = self
            .http
            .post(format!("{}/api/channel/multi_key/manage", self.base_url))
            .header(reqwest::header::ACCEPT, ACCEPT_HEADER)
            .bearer_auth(&self.token)
            .json(&payload)
            .send()
            .await
            .map_err(|error| NewApiError::Network(error.to_string()))?;
        let status = response.status();
        let retry_after = retry_after_secs(response.headers());
        let body = response
            .text()
            .await
            .map_err(|error| NewApiError::Network(error.to_string()))?;

        ensure_success(status.as_u16(), &body, retry_after, &[], None)?;
        Ok(UpdateOutcome {
            http_status: status.as_u16(),
            response_snippet: snippet(&redact(&body, &[])),
        })
    }

    pub async fn get_channel(&self, channel_id: i64) -> Result<ChannelInfo, NewApiError> {
        let response = self
            .http
            .get(format!("{}/api/channel/{channel_id}", self.base_url))
            .header(reqwest::header::ACCEPT, ACCEPT_HEADER)
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|error| NewApiError::Network(error.to_string()))?;
        let status = response.status();
        let retry_after = retry_after_secs(response.headers());
        let body = response
            .text()
            .await
            .map_err(|error| NewApiError::Network(error.to_string()))?;
        let value = ensure_success(status.as_u16(), &body, retry_after, &[], None)?;
        let channel: ChannelInfo = serde_json::from_value(
            value
                .get("data")
                .cloned()
                .ok_or_else(|| NewApiError::InvalidResponse("missing data field".into()))?,
        )
        .map_err(|error| NewApiError::InvalidResponse(error.to_string()))?;
        if channel.id != channel_id {
            return Err(NewApiError::InvalidResponse(format!(
                "asked for channel {channel_id}, got channel {}",
                channel.id
            )));
        }
        Ok(channel)
    }

    pub async fn list_channels(&self) -> Result<Vec<ChannelInfo>, NewApiError> {
        const PAGE_SIZE: u32 = 100;
        const MAX_PAGES: u32 = 100;
        let mut channels = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut page = 1u32;

        loop {
            let response = self
                .http
                .get(format!("{}/api/channel/", self.base_url))
                .query(&[
                    ("p", page.to_string()),
                    ("page_size", PAGE_SIZE.to_string()),
                ])
                .header(reqwest::header::ACCEPT, ACCEPT_HEADER)
                .bearer_auth(&self.token)
                .send()
                .await
                .map_err(|error| NewApiError::Network(error.to_string()))?;
            let status = response.status();
            let retry_after = retry_after_secs(response.headers());
            let body = response
                .text()
                .await
                .map_err(|error| NewApiError::Network(error.to_string()))?;
            let value = ensure_success(status.as_u16(), &body, retry_after, &[], None)?;

            let data = value.get("data");
            let items_value = data
                .and_then(|data| data.get("items"))
                .or_else(|| data.filter(|data| data.is_array()))
                .cloned()
                .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
            let items: Vec<ChannelInfo> = serde_json::from_value(items_value)
                .map_err(|error| NewApiError::InvalidResponse(error.to_string()))?;
            let total = data
                .and_then(|data| data.get("total"))
                .and_then(|total| total.as_i64())
                .unwrap_or(i64::MAX);
            let received_empty = items.is_empty();
            for item in items {
                if seen.insert(item.id) {
                    channels.push(item);
                }
            }
            if received_empty || (channels.len() as i64) >= total || page >= MAX_PAGES {
                break;
            }
            page += 1;
        }
        Ok(channels)
    }
}

fn normalize_keys(keys: &[String]) -> Result<Vec<String>, NewApiError> {
    let mut normalized = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for raw in keys {
        let key = raw.trim();
        if key.is_empty() {
            continue;
        }
        if key.chars().any(char::is_control) {
            return Err(NewApiError::InvalidKeys(
                "keys must not contain newlines or control characters".into(),
            ));
        }
        if seen.insert(key.to_string()) {
            normalized.push(key.to_string());
        }
    }
    if normalized.is_empty() {
        return Err(NewApiError::EmptyKeys);
    }
    Ok(normalized)
}

fn ensure_success(
    status: u16,
    body: &str,
    retry_after: Option<u64>,
    keys: &[String],
    expected_id: Option<i64>,
) -> Result<serde_json::Value, NewApiError> {
    let safe_body = redact(body, keys);
    if !(200..300).contains(&status) {
        return Err(NewApiError::Http {
            status,
            body: snippet(&safe_body),
            retry_after_secs: retry_after,
        });
    }
    let value: serde_json::Value = serde_json::from_str(body).map_err(|_| {
        NewApiError::InvalidResponse(format!(
            "expected a JSON object, got: {}",
            snippet(&safe_body)
        ))
    })?;
    match value.get("success") {
        Some(serde_json::Value::Bool(true)) => {}
        Some(serde_json::Value::Bool(false)) => {
            let message = value
                .get("message")
                .and_then(|message| message.as_str())
                .filter(|message| !message.trim().is_empty())
                .map(|message| redact(message, keys))
                .unwrap_or_else(|| "NewAPI returned success=false".to_string());
            return Err(NewApiError::Rejected(message));
        }
        _ => {
            return Err(NewApiError::InvalidResponse(
                "response does not contain a boolean success field".to_string(),
            ));
        }
    }
    if let Some(expected_id) = expected_id
        && let Some(id_value) = value.pointer("/data/id")
    {
        let actual_id = id_value
            .as_i64()
            .or_else(|| id_value.as_str().and_then(|id| id.parse::<i64>().ok()));
        match actual_id {
            Some(actual_id) if actual_id == expected_id => {}
            Some(actual_id) => {
                return Err(NewApiError::InvalidResponse(format!(
                    "asked for channel {expected_id}, got channel {actual_id}"
                )));
            }
            None => {
                return Err(NewApiError::InvalidResponse(
                    "data.id is not an integer".to_string(),
                ));
            }
        }
    }
    Ok(value)
}

fn retry_after_secs(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn redact(text: &str, keys: &[String]) -> String {
    let mut redacted = text.to_string();
    for key in keys {
        if key.len() >= 4 {
            redacted = redacted.replace(key, "***redacted***");
        }
    }
    redacted
}

fn snippet(value: &str) -> String {
    let mut out: String = value.chars().take(RESPONSE_SNIPPET_CHARS).collect();
    if value.chars().count() > RESPONSE_SNIPPET_CHARS {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::body::Bytes;
    use axum::extract::State;
    use axum::http::header::{HeaderName, HeaderValue};
    use axum::http::{HeaderMap, Method, StatusCode, Uri};
    use axum::response::{IntoResponse, Response};
    use axum::routing::any;
    use serde_json::{Value, json};

    use super::*;

    #[derive(Debug, Clone)]
    struct CapturedRequest {
        method: Method,
        uri: Uri,
        headers: HeaderMap,
        body: Value,
    }

    #[derive(Debug, Clone)]
    struct MockResponse {
        status: StatusCode,
        body: String,
        headers: Vec<(String, String)>,
    }

    #[derive(Clone)]
    struct MockState {
        requests: Arc<Mutex<Vec<CapturedRequest>>>,
        responses: Arc<Mutex<VecDeque<MockResponse>>>,
    }

    async fn mock_handler(
        State(state): State<MockState>,
        method: Method,
        uri: Uri,
        headers: HeaderMap,
        body: Bytes,
    ) -> Response {
        let parsed = serde_json::from_slice(&body).unwrap_or(Value::Null);
        state.requests.lock().unwrap().push(CapturedRequest {
            method,
            uri,
            headers,
            body: parsed,
        });
        let response = state
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(MockResponse {
                status: StatusCode::OK,
                body: r#"{"success":true}"#.to_string(),
                headers: Vec::new(),
            });
        let mut http_response = (response.status, response.body).into_response();
        for (name, value) in &response.headers {
            if let (Ok(name), Ok(value)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                http_response.headers_mut().insert(name, value);
            }
        }
        http_response
    }

    async fn mock_server(
        responses: Vec<(StatusCode, &str)>,
    ) -> (String, Arc<Mutex<Vec<CapturedRequest>>>) {
        let headers = vec![Vec::new(); responses.len()];
        let with_headers = responses
            .into_iter()
            .zip(headers)
            .map(|((status, body), headers)| (status, body, headers))
            .collect();
        mock_server_with_headers(with_headers).await
    }

    #[allow(clippy::type_complexity)]
    async fn mock_server_with_headers(
        responses: Vec<(StatusCode, &str, Vec<(&str, &str)>)>,
    ) -> (String, Arc<Mutex<Vec<CapturedRequest>>>) {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let state = MockState {
            requests: requests.clone(),
            responses: Arc::new(Mutex::new(
                responses
                    .into_iter()
                    .map(|(status, body, headers)| MockResponse {
                        status,
                        body: body.to_string(),
                        headers: headers
                            .into_iter()
                            .map(|(name, value)| (name.to_string(), value.to_string()))
                            .collect(),
                    })
                    .collect(),
            )),
        };
        let app = Router::new().fallback(any(mock_handler)).with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{address}"), requests)
    }

    fn client(host: &str) -> NewApiClient {
        NewApiClient::new(host, "test-token", 5).unwrap()
    }

    #[tokio::test]
    async fn sends_the_documented_update_request() {
        let (host, requests) = mock_server(vec![(StatusCode::OK, r#"{"success":true}"#)]).await;
        let outcome = client(&host)
            .update_channel_keys(7, &["key-a".into(), "key-b".into()], KeyMode::Replace)
            .await
            .unwrap();

        assert_eq!(outcome.http_status, 200);
        let captured = requests.lock().unwrap();
        assert_eq!(captured.len(), 1);
        let request = &captured[0];
        assert_eq!(request.method, Method::PUT);
        assert_eq!(request.uri.path(), "/api/channel/");
        assert_eq!(
            request
                .headers
                .get("authorization")
                .unwrap()
                .to_str()
                .unwrap(),
            "Bearer test-token"
        );
        assert!(
            request
                .headers
                .get("accept")
                .unwrap()
                .to_str()
                .unwrap()
                .contains("application/json")
        );
        assert_eq!(
            request.body,
            json!({"id": 7, "key": "key-a\nkey-b", "key_mode": "replace"})
        );
    }

    #[tokio::test]
    async fn sends_append_key_mode() {
        let (host, requests) = mock_server(vec![(StatusCode::OK, r#"{"success":true}"#)]).await;
        client(&host)
            .update_channel_keys(7, &["key-a".into()], KeyMode::Append)
            .await
            .unwrap();
        assert_eq!(requests.lock().unwrap()[0].body["key_mode"], "append");
    }

    #[test]
    fn missing_channel_info_reports_unknown_mode() {
        let info: ChannelInfo = serde_json::from_value(json!({"id": 9, "name": "x"})).unwrap();
        assert_eq!(info.multi_key_state(), None);
    }

    #[tokio::test]
    async fn refuses_to_send_an_empty_key_list() {
        let (host, requests) = mock_server(vec![]).await;
        let error = client(&host)
            .update_channel_keys(7, &[], KeyMode::Replace)
            .await
            .unwrap_err();
        assert!(matches!(error, NewApiError::EmptyKeys));
        assert!(requests.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn treats_success_false_as_a_rejection() {
        let (host, _) = mock_server(vec![(
            StatusCode::OK,
            r#"{"success":false,"message":"channel does not exist"}"#,
        )])
        .await;
        let error = client(&host)
            .update_channel_keys(7, &["key-a".into()], KeyMode::Replace)
            .await
            .unwrap_err();
        assert!(matches!(error, NewApiError::Rejected(_)));
        assert!(error.to_string().contains("channel does not exist"));
        assert!(!error.retryable());
    }

    #[tokio::test]
    async fn classifies_server_and_rate_limit_errors_as_retryable() {
        for (status, retryable) in [
            (StatusCode::INTERNAL_SERVER_ERROR, true),
            (StatusCode::BAD_GATEWAY, true),
            (StatusCode::TOO_MANY_REQUESTS, true),
            (StatusCode::BAD_REQUEST, false),
            (StatusCode::UNAUTHORIZED, false),
            (StatusCode::FOUND, false),
        ] {
            let (host, _) =
                mock_server(vec![(status, r#"{"success":false,"message":"nope"}"#)]).await;
            let error = client(&host)
                .update_channel_keys(7, &["key-a".into()], KeyMode::Replace)
                .await
                .unwrap_err();
            assert_eq!(error.retryable(), retryable, "status {status}");
            assert_eq!(error.http_status(), Some(status.as_u16()));
        }
    }

    #[tokio::test]
    async fn does_not_follow_redirects() {
        let (host, requests) = mock_server(vec![(
            StatusCode::TEMPORARY_REDIRECT,
            r#"{"success":true}"#,
        )])
        .await;
        let error = client(&host)
            .update_channel_keys(7, &["key-a".into()], KeyMode::Replace)
            .await
            .unwrap_err();
        assert_eq!(error.http_status(), Some(307));
        assert_eq!(requests.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn lists_channels_for_the_admin_picker() {
        let body = json!({
            "success": true,
            "data": {
                "items": [
                    {"id": 2, "name": "Anthropic", "type": 14, "status": 1},
                    {"id": 3, "name": "OpenAI", "type": 1, "status": 1}
                ],
                "total": 2
            }
        })
        .to_string();
        let (host, requests) = mock_server(vec![(StatusCode::OK, &body)]).await;
        let channels = client(&host).list_channels().await.unwrap();
        assert_eq!(channels.len(), 2);
        assert_eq!(channels[0].id, 2);
        assert_eq!(channels[0].name, "Anthropic");
        assert_eq!(channels[0].channel_type, Some(14));

        let captured = requests.lock().unwrap();
        assert_eq!(captured[0].method, Method::GET);
        assert_eq!(captured[0].uri.path(), "/api/channel/");
        assert!(captured[0].uri.query().unwrap().contains("page_size=100"));
    }

    #[tokio::test]
    async fn rejects_an_unconfigured_client() {
        assert!(matches!(
            NewApiClient::new("", "token", 5),
            Err(NewApiError::NotConfigured)
        ));
        assert!(matches!(
            NewApiClient::new("http://localhost:3000", " ", 5),
            Err(NewApiError::NotConfigured)
        ));
        assert!(matches!(
            NewApiClient::new("localhost:3000", "token", 5),
            Err(NewApiError::InvalidResponse(_))
        ));
    }

    #[tokio::test]
    async fn trims_host_trailing_slashes() {
        let (host, requests) = mock_server(vec![]).await;
        let client = NewApiClient::new(&format!("{host}/"), "token", 5).unwrap();
        client
            .update_channel_keys(1, &["key-a".into()], KeyMode::Replace)
            .await
            .unwrap();
        assert_eq!(requests.lock().unwrap()[0].uri.path(), "/api/channel/");
    }

    #[tokio::test]
    async fn requires_an_explicit_success_true() {
        for body in [r#"{"message":"ok"}"#, "not json at all"] {
            let (host, _) = mock_server(vec![(StatusCode::OK, body)]).await;
            let error = client(&host)
                .update_channel_keys(7, &["key-a".into()], KeyMode::Replace)
                .await
                .unwrap_err();
            assert!(
                matches!(error, NewApiError::InvalidResponse(_)),
                "body {body:?} returned {error:?}"
            );
        }
    }

    #[tokio::test]
    async fn normalizes_and_deduplicates_keys_before_sending() {
        let (host, requests) = mock_server(vec![]).await;
        client(&host)
            .update_channel_keys(
                7,
                &[" key-a ".into(), "".into(), "key-a".into(), "key-b".into()],
                KeyMode::Replace,
            )
            .await
            .unwrap();
        let captured = requests.lock().unwrap();
        assert_eq!(captured[0].body["key"], "key-a\nkey-b");
    }

    #[tokio::test]
    async fn rejects_keys_that_contain_control_characters() {
        let (host, requests) = mock_server(vec![]).await;
        let error = client(&host)
            .update_channel_keys(7, &["key-a\nkey-b".into()], KeyMode::Replace)
            .await
            .unwrap_err();
        assert!(matches!(error, NewApiError::InvalidKeys(_)));
        assert!(requests.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn redacts_keys_from_success_and_error_bodies() {
        let leaked = "sk-secret-value";
        let body = json!({"success": true, "data": {"id": 7, "key": leaked}}).to_string();
        let (host, _) = mock_server(vec![(StatusCode::OK, &body)]).await;
        let outcome = client(&host)
            .update_channel_keys(7, &[leaked.to_string()], KeyMode::Replace)
            .await
            .unwrap();
        assert!(!outcome.response_snippet.contains(leaked));
        assert!(outcome.response_snippet.contains("redacted"));
    }

    #[tokio::test]
    async fn fetches_one_channel_with_multi_key_metadata() {
        let body = json!({
            "success": true,
            "data": {
                "id": 7,
                "name": "Multi",
                "type": 1,
                "status": 1,
                "channel_info": {
                    "is_multi_key": true,
                    "multi_key_size": 2,
                    "multi_key_mode": "polling"
                }
            }
        })
        .to_string();
        let (host, requests) = mock_server(vec![(StatusCode::OK, &body)]).await;
        let channel = client(&host).get_channel(7).await.unwrap();
        assert_eq!(channel.multi_key_state(), Some(true));
        assert_eq!(
            channel.channel_info.as_ref().unwrap().multi_key_size,
            Some(2)
        );
        assert_eq!(requests.lock().unwrap()[0].uri.path(), "/api/channel/7");
    }

    #[tokio::test]
    async fn paginates_the_channel_list() {
        let page_one = json!({
            "success": true,
            "data": {"items": [{"id": 1, "name": "one"}], "total": 2}
        })
        .to_string();
        let page_two = json!({
            "success": true,
            "data": {"items": [{"id": 2, "name": "two"}], "total": 2}
        })
        .to_string();
        let (host, requests) = mock_server(vec![
            (StatusCode::OK, &page_one),
            (StatusCode::OK, &page_two),
        ])
        .await;
        let channels = client(&host).list_channels().await.unwrap();
        assert_eq!(channels.len(), 2);
        let captured = requests.lock().unwrap();
        assert_eq!(captured.len(), 2);
        assert!(captured[0].uri.query().unwrap().contains("p=1"));
        assert!(captured[1].uri.query().unwrap().contains("p=2"));
    }

    #[tokio::test]
    async fn carries_retry_after_on_rate_limit() {
        let (host, _) = mock_server_with_headers(vec![(
            StatusCode::TOO_MANY_REQUESTS,
            "",
            vec![("Retry-After", "7")],
        )])
        .await;
        let error = client(&host)
            .update_channel_keys(7, &["key-a".into()], KeyMode::Replace)
            .await
            .unwrap_err();
        assert!(error.retryable());
        assert_eq!(error.retry_after_secs(), Some(7));
    }

    #[tokio::test]
    async fn rejects_a_response_for_a_different_channel() {
        let body = r#"{"success":true,"data":{"id":99,"name":"other"}}"#;
        let (host, _) = mock_server(vec![(StatusCode::OK, body)]).await;
        let error = client(&host)
            .update_channel_keys(7, &["key-a".into()], KeyMode::Replace)
            .await
            .unwrap_err();
        assert!(matches!(error, NewApiError::InvalidResponse(_)));
    }

    #[tokio::test]
    async fn enables_all_keys_through_multi_key_manage() {
        let body = r#"{"success":true,"data":null,"message":"Enabled 1 keys"}"#;
        let (host, requests) = mock_server(vec![(StatusCode::OK, body)]).await;

        let outcome = client(&host).enable_all_keys(46).await.unwrap();

        assert_eq!(outcome.http_status, 200);
        let captured = requests.lock().unwrap();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].method, Method::POST);
        assert_eq!(captured[0].uri.path(), "/api/channel/multi_key/manage");
        assert_eq!(
            captured[0].body,
            json!({"channel_id": 46, "action": "enable_all_keys"})
        );
    }

    #[test]
    fn counts_disabled_multi_keys() {
        let info: ChannelInfo = serde_json::from_value(json!({
            "id": 46,
            "name": "multi",
            "channel_info": {
                "is_multi_key": true,
                "multi_key_size": 3,
                "multi_key_status_list": {"0": 3, "2": 2}
            }
        }))
        .unwrap();

        assert_eq!(info.disabled_key_count(), Some(2));
    }
}
