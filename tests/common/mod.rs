// Each integration test crate uses a different subset of these helpers.
#![allow(dead_code)]

use axum::Router;
use axum::body::Body;
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

use newapi_keyhub::api::router;
use newapi_keyhub::collect::settings::CollectSettings;
use newapi_keyhub::config::Config;
use newapi_keyhub::credentials;
use newapi_keyhub::state::AppState;
use newapi_keyhub::store::{Db, SETTING_NEWAPI_HOST, SETTING_NEWAPI_TOKEN};
use newapi_keyhub::test_support::MockNewApi;

pub struct TestApp {
    pub state: AppState,
    pub router: Router,
    pub admin_token: &'static str,
    pub ingest_token: &'static str,
    pub mock: MockNewApi,
}

/// Build one app with an in-memory database and a mock NewAPI server.
pub async fn spawn_app() -> TestApp {
    let mock = MockNewApi::start().await;
    let db = Db::in_memory().expect("in-memory db");
    db.set_setting(
        credentials::SETTING_ADMIN_TOKEN_HASH,
        &credentials::hash_token("admin-token"),
    )
    .expect("admin token hash");
    db.set_setting(credentials::SETTING_INGEST_TOKEN, "ingest-token")
        .expect("ingest token");
    db.set_setting(SETTING_NEWAPI_HOST, mock.base_url())
        .expect("newapi host");
    db.set_setting(SETTING_NEWAPI_TOKEN, "newapi-token")
        .expect("newapi token");
    let config = Config {
        bind_addr: "127.0.0.1:0".into(),
        base_path: String::new(),
        database_path: ":memory:".into(),
        push_schedules: vec!["00:00:00".into()],
        newapi_timeout_secs: 5,
        push_max_attempts: 2,
        push_retry_delay_ms: 1,
    };
    let state = AppState::new(config, db).expect("app state");
    CollectSettings {
        enabled: true,
        allow_new_subscriptions: true,
        ..Default::default()
    }
    .save(&state.db)
    .expect("collect settings");
    let router = router(state.clone());
    TestApp {
        state,
        router,
        admin_token: "admin-token",
        ingest_token: "ingest-token",
        mock,
    }
}

/// Send one JSON request to the app and return the status and body.
pub async fn call(
    app: &TestApp,
    method: Method,
    path: &str,
    token: Option<&str>,
    json: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        builder = builder.header(AUTHORIZATION, format!("Bearer {token}"));
    }
    let body = match json {
        Some(value) => {
            builder = builder.header(CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(&value).expect("json body"))
        }
        None => Body::empty(),
    };
    let response = app
        .router
        .clone()
        .oneshot(builder.body(body).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or_else(|error| {
        panic!(
            "response is not JSON: {error}; status={status}; body={}",
            String::from_utf8_lossy(&bytes)
        )
    });
    (status, value)
}

/// Send one agent protocol request as JSON text.
pub async fn call_text(app: &TestApp, path: &str, token: &str, body: &str) -> (StatusCode, String) {
    let request = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(AUTHORIZATION, format!("Bearer {token}"))
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .expect("request");
    let response = app.router.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// Return the `data` member of one success envelope.
pub fn body_of(value: &Value) -> &Value {
    &value["data"]
}
