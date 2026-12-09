use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

#[derive(Debug, Clone)]
pub struct RecordedRequest {
    pub method: Method,
    pub path: String,
    pub query: Option<String>,
    pub headers: HeaderMap,
    pub body: Value,
}

#[derive(Debug, Clone)]
pub struct MockReply {
    pub status: StatusCode,
    pub body: String,
    pub headers: Vec<(String, String)>,
}

impl MockReply {
    pub fn ok(body: impl Into<String>) -> Self {
        Self {
            status: StatusCode::OK,
            body: body.into(),
            headers: Vec::new(),
        }
    }

    pub fn status(status: StatusCode) -> Self {
        Self {
            status,
            body: String::new(),
            headers: Vec::new(),
        }
    }

    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }
}

struct MockState {
    requests: Mutex<Vec<RecordedRequest>>,
    put_replies: Mutex<VecDeque<MockReply>>,
    channel_replies: Mutex<VecDeque<MockReply>>,
    list_replies: Mutex<VecDeque<MockReply>>,
    manage_replies: Mutex<VecDeque<MockReply>>,
    multi_key: AtomicBool,
    multi_key_status: Mutex<Value>,
}

pub struct MockNewApi {
    base_url: String,
    state: Arc<MockState>,
    handle: JoinHandle<()>,
}

impl Drop for MockNewApi {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl MockNewApi {
    pub async fn start() -> Self {
        let state = Arc::new(MockState {
            requests: Mutex::new(Vec::new()),
            put_replies: Mutex::new(VecDeque::new()),
            channel_replies: Mutex::new(VecDeque::new()),
            list_replies: Mutex::new(VecDeque::new()),
            manage_replies: Mutex::new(VecDeque::new()),
            multi_key: AtomicBool::new(true),
            multi_key_status: Mutex::new(json!({})),
        });
        let app = Router::new()
            .route("/api/channel/", any(collection_handler))
            .route("/api/channel/multi_key/manage", any(manage_handler))
            .route("/api/channel/{id}", any(item_handler))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            base_url: format!("http://{address}"),
            state,
            handle,
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn set_multi_key(&self, value: bool) {
        self.state.multi_key.store(value, Ordering::SeqCst);
    }

    pub fn set_multi_key_status(&self, value: Value) {
        *self.state.multi_key_status.lock().unwrap() = value;
    }

    pub fn queue_manage(&self, reply: MockReply) {
        self.state.manage_replies.lock().unwrap().push_back(reply);
    }

    pub fn queue_put(&self, reply: MockReply) {
        self.state.put_replies.lock().unwrap().push_back(reply);
    }

    pub fn queue_channel(&self, reply: MockReply) {
        self.state.channel_replies.lock().unwrap().push_back(reply);
    }

    pub fn queue_list(&self, reply: MockReply) {
        self.state.list_replies.lock().unwrap().push_back(reply);
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.state.requests.lock().unwrap().clone()
    }

    pub fn put_requests(&self) -> Vec<RecordedRequest> {
        self.requests()
            .into_iter()
            .filter(|request| request.method == Method::PUT)
            .collect()
    }

    pub fn manage_requests(&self) -> Vec<RecordedRequest> {
        self.requests()
            .into_iter()
            .filter(|request| request.path == "/api/channel/multi_key/manage")
            .collect()
    }

    pub fn reset_requests(&self) {
        self.state.requests.lock().unwrap().clear();
    }
}

async fn collection_handler(
    State(state): State<Arc<MockState>>,
    method: Method,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let parsed = serde_json::from_slice(&body).unwrap_or(Value::Null);
    state.requests.lock().unwrap().push(RecordedRequest {
        method: method.clone(),
        path: uri.path().to_string(),
        query: uri.query().map(ToOwned::to_owned),
        headers,
        body: parsed.clone(),
    });

    match method {
        Method::PUT => {
            if let Some(reply) = state.put_replies.lock().unwrap().pop_front() {
                return render(reply);
            }
            let id = parsed.get("id").cloned().unwrap_or(Value::Null);
            json_response(json!({"success": true, "data": {"id": id}}))
        }
        Method::GET => {
            if let Some(reply) = state.list_replies.lock().unwrap().pop_front() {
                return render(reply);
            }
            let multi = state.multi_key.load(Ordering::SeqCst);
            json_response(json!({
                "success": true,
                "data": {
                    "items": [
                        {"id": 1, "name": "Mock One", "type": 1, "status": 1,
                         "channel_info": {"is_multi_key": multi, "multi_key_size": 1}},
                        {"id": 2, "name": "Mock Two", "type": 14, "status": 1,
                         "channel_info": {"is_multi_key": multi, "multi_key_size": 1}}
                    ],
                    "total": 2
                }
            }))
        }
        _ => status_response(StatusCode::METHOD_NOT_ALLOWED, "method not allowed"),
    }
}

async fn item_handler(
    State(state): State<Arc<MockState>>,
    Path(id): Path<i64>,
    method: Method,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let parsed = serde_json::from_slice(&body).unwrap_or(Value::Null);
    state.requests.lock().unwrap().push(RecordedRequest {
        method: method.clone(),
        path: uri.path().to_string(),
        query: uri.query().map(ToOwned::to_owned),
        headers,
        body: parsed,
    });

    if method != Method::GET {
        return status_response(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    if let Some(reply) = state.channel_replies.lock().unwrap().pop_front() {
        return render(reply);
    }
    let multi = state.multi_key.load(Ordering::SeqCst);
    let status = state.multi_key_status.lock().unwrap().clone();
    json_response(json!({
        "success": true,
        "data": {
            "id": id,
            "name": format!("Mock Channel {id}"),
            "type": 1,
            "status": 1,
            "channel_info": {
                "is_multi_key": multi,
                "multi_key_size": 2,
                "multi_key_mode": "polling",
                "multi_key_status_list": status
            }
        }
    }))
}

async fn manage_handler(
    State(state): State<Arc<MockState>>,
    method: Method,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let parsed = serde_json::from_slice(&body).unwrap_or(Value::Null);
    state.requests.lock().unwrap().push(RecordedRequest {
        method: method.clone(),
        path: uri.path().to_string(),
        query: uri.query().map(ToOwned::to_owned),
        headers,
        body: parsed,
    });

    if method != Method::POST {
        return status_response(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    if let Some(reply) = state.manage_replies.lock().unwrap().pop_front() {
        return render(reply);
    }
    json_response(json!({
        "success": true,
        "data": null,
        "message": "Enabled 1 keys"
    }))
}

fn render(reply: MockReply) -> Response {
    let mut response = (reply.status, reply.body).into_response();
    for (name, value) in reply.headers {
        if let (Ok(name), Ok(value)) = (
            axum::http::header::HeaderName::from_bytes(name.as_bytes()),
            axum::http::header::HeaderValue::from_str(&value),
        ) {
            response.headers_mut().insert(name, value);
        }
    }
    response
}

fn json_response(value: Value) -> Response {
    (StatusCode::OK, serde_json::to_string(&value).unwrap()).into_response()
}

fn status_response(status: StatusCode, body: &str) -> Response {
    (status, body.to_string()).into_response()
}
