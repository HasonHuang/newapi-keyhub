mod common;

use axum::http::{Method, StatusCode};
use serde_json::json;

use common::{body_of, call, spawn_app};

#[tokio::test(flavor = "multi_thread")]
async fn host_round_trip_keeps_channel_approvals() {
    let app = spawn_app().await;

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/v1/keys",
        Some(app.ingest_token),
        Some(json!({"key": "sk-a", "subscription": "src", "model": ["m1"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/admin/rules",
        Some(app.admin_token),
        Some(json!({
            "subscription": "src",
            "model": "m1",
            "channel_id": 2,
            "key_mode": "replace",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = call(
        &app,
        Method::PUT,
        "/api/admin/channels/2/approval",
        Some(app.admin_token),
        Some(json!({
            "expected_host": app.mock.base_url(),
            "expected_key_mode": "replace",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, _) = call(
        &app,
        Method::PUT,
        "/api/admin/settings",
        Some(app.admin_token),
        Some(json!({"newapi_host": "http://127.0.0.1:9"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = call(
        &app,
        Method::GET,
        "/api/admin/channels/authorizations",
        Some(app.admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let item = body_of(&body)["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["channel_id"] == 2)
        .expect("channel 2 must be listed");
    assert_eq!(item["approved"], false);

    let (status, _) = call(
        &app,
        Method::PUT,
        "/api/admin/settings",
        Some(app.admin_token),
        Some(json!({"newapi_host": app.mock.base_url()})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = call(
        &app,
        Method::GET,
        "/api/admin/channels/authorizations",
        Some(app.admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let item = body_of(&body)["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["channel_id"] == 2)
        .expect("channel 2 must be listed");
    assert_eq!(item["approved"], true);

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/admin/push",
        Some(app.admin_token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body_of(&body)["run"]["status"], "success");
    assert_eq!(app.mock.put_requests().len(), 1);
}
