mod common;

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

use newapi_keyhub::collect::model::{BatchStatus, JobStatus};
use newapi_keyhub::collect::runner::recover_orphans;
use newapi_keyhub::collect::settings::CollectSettings;
use newapi_keyhub::model::{ApiKey, KeyStatus};
use newapi_keyhub::store::KeyFilter;

use common::{TestApp, body_of, call, call_text, spawn_app};

const EVENTS: &str = "/api/agent/v1/events";
const SEND: &str = "/api/agent/v1/send";

fn events_body(action: &str, timeout_ms: u64, subscriptions: Option<&[&str]>) -> String {
    let mut value = json!({
        "protocol": 2,
        "action": action,
    });
    if action == "poll" {
        value["timeout_ms"] = json!(timeout_ms);
    }
    if let Some(subscriptions) = subscriptions {
        value["subscriptions"] = json!(subscriptions);
    }
    value.to_string()
}

fn parse_response(response: &str) -> Value {
    serde_json::from_str(response)
        .unwrap_or_else(|error| panic!("response is not JSON: {error}; body={response}"))
}

async fn create_client(app: &TestApp, slug: &str, name: &str) -> (i64, String) {
    let (status, body) = call(
        app,
        Method::POST,
        "/api/admin/collect/clients",
        Some(app.admin_token),
        Some(json!({"slug": slug, "name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create client failed: {body}");
    let data = body_of(&body);
    let client_id = data["client"]["id"].as_i64().expect("client id");
    let token = data["token"].as_str().expect("client token").to_string();
    (client_id, token)
}

async fn report_subscriptions(app: &TestApp, token: &str, subscriptions: &[&str]) {
    let body = events_body("poll", 0, Some(subscriptions));
    let (status, response) = call_text(app, EVENTS, token, &body).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "subscription report failed: {response}"
    );
}

async fn enable_subscription(app: &TestApp, client_id: i64, subscription: &str, models: &[&str]) {
    let (status, body) = call(
        app,
        Method::GET,
        &format!("/api/admin/collect/clients/{client_id}/subscriptions"),
        Some(app.admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list subscriptions failed: {body}");
    let subscription_id = body_of(&body)
        .as_array()
        .expect("subscriptions")
        .iter()
        .find(|row| row["name"] == subscription)
        .and_then(|row| row["id"].as_i64())
        .expect("subscription id");
    let path = format!("/api/admin/collect/clients/{client_id}/subscriptions/{subscription_id}");
    let (status, body) = call(
        app,
        Method::PUT,
        &path,
        Some(app.admin_token),
        Some(json!({"enabled": true, "models": models})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "enable subscription failed: {body}");
}

async fn create_batch(app: &TestApp, client_ids: &[i64]) -> i64 {
    let (status, body) = call(
        app,
        Method::POST,
        "/api/admin/collect/batches",
        Some(app.admin_token),
        Some(json!({"label": "incident", "client_ids": client_ids})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create batch failed: {body}");
    let data = body_of(&body);
    assert_eq!(data["batch"]["status"], "queued");
    assert_eq!(
        data["jobs"].as_array().map(Vec::len),
        Some(client_ids.len())
    );
    data["batch"]["id"].as_i64().expect("batch id")
}

async fn poll_collect(app: &TestApp, token: &str, subscriptions: &[&str]) -> Value {
    let body = events_body("poll", 5000, Some(subscriptions));
    let (status, response) = call_text(app, EVENTS, token, &body).await;
    assert_eq!(status, StatusCode::OK, "poll failed: {response}");
    let poll = parse_response(&response);
    assert_eq!(
        poll["action"], "collect",
        "poll did not return a job: {response}"
    );
    poll
}

fn job_uid(poll: &Value) -> String {
    poll["job_uid"].as_str().expect("poll job_uid").to_string()
}

async fn send_result(
    app: &TestApp,
    token: &str,
    job_uid: &str,
    subscription: &str,
    key: &str,
) -> (StatusCode, String) {
    let body = json!({
        "protocol": 2,
        "job_uid": job_uid,
        "items": [{
            "subscription": subscription,
            "status": "ok",
            "key": key,
        }],
    })
    .to_string();
    call_text(app, SEND, token, &body).await
}

fn active_keys(app: &TestApp) -> Vec<ApiKey> {
    app.state
        .db
        .list_keys(&KeyFilter {
            status: Some(KeyStatus::Active),
            limit: 50,
            ..Default::default()
        })
        .expect("list keys")
        .0
}

async fn collect_once(app: &TestApp, slug: &str) -> (i64, i64, String) {
    let (client_id, token) = create_client(app, slug, "Agent").await;
    report_subscriptions(app, &token, &["cli_a/claude"]).await;
    enable_subscription(app, client_id, "cli_a/claude", &["claude-sonnet"]).await;
    let batch_id = create_batch(app, &[client_id]).await;
    let poll = poll_collect(app, &token, &["cli_a/claude"]).await;
    let uid = job_uid(&poll);
    let (status, body) = send_result(app, &token, &uid, "cli_a/claude", "sk-live-1").await;
    assert_eq!(status, StatusCode::OK, "send failed: {body}");
    assert_eq!(parse_response(&body)["action"], "ok");
    let job_id = app.state.db.collect_batch_jobs(batch_id).expect("jobs")[0].id;
    (batch_id, job_id, token)
}

#[tokio::test(flavor = "multi_thread")]
async fn manual_batch_collects_and_pushes() {
    let app = spawn_app().await;
    let admin = app.admin_token;

    // 2. Create the client and save its token.
    let (client_id, client_token) = create_client(&app, "cli_a", "Agent A").await;

    // 3. Report the local subscription. The client is idle.
    let (status, body) = call_text(
        &app,
        EVENTS,
        &client_token,
        &events_body("poll", 0, Some(&["cli_a/claude"])),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(parse_response(&body)["action"], "idle");

    // 4. Enable the subscription and set the server models.
    enable_subscription(&app, client_id, "cli_a/claude", &["claude-sonnet"]).await;

    // 5. Queue one manual batch.
    let (status, created) = call(
        &app,
        Method::POST,
        "/api/admin/collect/batches",
        Some(admin),
        Some(json!({"label": "incident", "client_ids": [client_id]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let batch_id = body_of(&created)["batch"]["id"].as_i64().expect("batch id");
    assert_eq!(body_of(&created)["batch"]["status"], "queued");
    assert_eq!(body_of(&created)["jobs"].as_array().expect("jobs").len(), 1);

    // 6. The next poll receives the job.
    let (status, poll) = call_text(
        &app,
        EVENTS,
        &client_token,
        &events_body("poll", 5000, Some(&["cli_a/claude"])),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let poll = parse_response(&poll);
    assert_eq!(poll["action"], "collect", "unexpected poll body: {poll}");
    assert_eq!(poll["subscriptions"][0]["name"], "cli_a/claude");
    assert_eq!(poll["subscriptions"][0]["timeout_ms"], 5000);
    let uid = job_uid(&poll);

    // 7. Send one result.
    let (status, body) = send_result(&app, &client_token, &uid, "cli_a/claude", "sk-live-1").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(parse_response(&body)["action"], "ok");

    // 8. The key is active under the client subscription.
    let keys = active_keys(&app);
    let key = keys
        .iter()
        .find(|record| record.key == "sk-live-1")
        .expect("collected key must be active");
    assert_eq!(key.subscription, "cli_a/claude");
    assert_eq!(key.models, vec!["claude-sonnet".to_string()]);

    // 9. The batch and job are successful.
    let (status, detail) = call(
        &app,
        Method::GET,
        &format!("/api/admin/collect/batches/{batch_id}"),
        Some(admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let data = body_of(&detail);
    assert_eq!(data["batch"]["status"], "success");
    assert_eq!(data["jobs"][0]["job"]["status"], "succeeded");
    assert_eq!(data["jobs"][0]["items"][0]["status"], "success");

    // 10. Add a rule for the collected subscription.
    let (status, rule) = call(
        &app,
        Method::POST,
        "/api/admin/rules",
        Some(admin),
        Some(json!({
            "subscription": "cli_a/claude",
            "model": "claude-sonnet",
            "channel_id": 1,
            "key_mode": "replace",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rule}");

    // 11. Approve the channel for the mock host.
    let (status, approval) = call(
        &app,
        Method::PUT,
        "/api/admin/channels/1/approval",
        Some(admin),
        Some(json!({
            "expected_host": app.mock.base_url(),
            "expected_key_mode": "replace",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{approval}");

    // 12. The preview has at least one matching channel.
    let (status, preview) = call(
        &app,
        Method::GET,
        "/api/admin/push/preview",
        Some(admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let channels = body_of(&preview)["channels"]
        .as_array()
        .expect("preview channels");
    assert!(
        channels
            .iter()
            .any(|channel| { channel["matching_key_count"].as_i64().unwrap_or(0) > 0 }),
        "the preview has no matching channel: {preview}"
    );

    // 13. Push the batch. NewAPI receives one PUT.
    let (status, pushed) = call(
        &app,
        Method::POST,
        &format!("/api/admin/collect/batches/{batch_id}/push"),
        Some(admin),
        Some(json!({"confirm_partial": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pushed}");
    let puts = app.mock.put_requests();
    assert!(!puts.is_empty(), "NewAPI did not receive a PUT");
    let put_body = puts[0].body.to_string();
    assert!(
        put_body.contains("sk-live-1"),
        "the push body does not contain the collected key: {put_body}"
    );

    // 14. The existing ingest API still works.
    let (status, ingest) = call(
        &app,
        Method::POST,
        "/api/v1/keys",
        Some(app.ingest_token),
        Some(json!({"key": "sk-direct", "subscription": "direct", "model": ["gpt-4o"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ingest}");
}

#[tokio::test(flavor = "multi_thread")]
async fn batch_waits_for_the_client_to_report_the_requested_subscription() {
    let app = spawn_app().await;
    let (client_id, token) = create_client(&app, "cli_a", "Agent A").await;
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/admin/collect/clients/{client_id}/subscriptions"),
        Some(app.admin_token),
        Some(json!({
            "name": "cli_a/max",
            "models": ["claude-sonnet"],
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "add subscription failed: {body}");
    let batch_id = create_batch(&app, &[client_id]).await;

    // The client reports a different subscription. The job must stay queued
    // and must not record the requested subscription as skipped.
    report_subscriptions(&app, &token, &["cli_a/other"]).await;
    let jobs = app.state.db.collect_batch_jobs(batch_id).expect("jobs");
    assert_eq!(jobs[0].status, JobStatus::Queued);
    assert!(
        app.state
            .db
            .collect_job_items(jobs[0].id)
            .expect("items")
            .is_empty()
    );

    // The client reports the requested subscription. The waiting job is
    // delivered and the batch succeeds without a new batch.
    let poll = poll_collect(&app, &token, &["cli_a/max"]).await;
    let uid = job_uid(&poll);
    let (status, body) = send_result(&app, &token, &uid, "cli_a/max", "sk-live-1").await;
    assert_eq!(status, StatusCode::OK, "send failed: {body}");

    let (status, detail) = call(
        &app,
        Method::GET,
        &format!("/api/admin/collect/batches/{batch_id}"),
        Some(app.admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let data = body_of(&detail);
    assert_eq!(data["batch"]["status"], "success");
    assert_eq!(data["jobs"][0]["job"]["status"], "succeeded");
    assert_eq!(data["jobs"][0]["items"][0]["status"], "success");
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_token_returns_401() {
    let app = spawn_app().await;

    let (status, body) =
        call_text(&app, EVENTS, "wrong-token", &events_body("poll", 0, None)).await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(parse_response(&body)["error"], "unauthorized");
}

#[tokio::test(flavor = "multi_thread")]
async fn revoked_token_returns_401() {
    let app = spawn_app().await;
    let (client_id, token) = create_client(&app, "cli_a", "Agent A").await;

    let (status, response) = call(
        &app,
        Method::POST,
        &format!("/api/admin/collect/clients/{client_id}/revoke"),
        Some(app.admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");

    let (status, body) = call_text(&app, EVENTS, &token, &events_body("poll", 0, None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(parse_response(&body)["error"], "unauthorized");
}

#[tokio::test(flavor = "multi_thread")]
async fn disabled_client_returns_403() {
    let app = spawn_app().await;
    let (client_id, token) = create_client(&app, "cli_a", "Agent A").await;

    let (status, response) = call(
        &app,
        Method::PATCH,
        &format!("/api/admin/collect/clients/{client_id}"),
        Some(app.admin_token),
        Some(json!({"status": "disabled"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");

    let (status, body) = call_text(&app, EVENTS, &token, &events_body("poll", 0, None)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(parse_response(&body)["error"], "disabled");
}

#[tokio::test(flavor = "multi_thread")]
async fn result_for_another_client_is_rejected() {
    let app = spawn_app().await;
    let (client_a, token_a) = create_client(&app, "cli_a", "Agent A").await;
    let (_client_b, token_b) = create_client(&app, "cli_b", "Agent B").await;
    report_subscriptions(&app, &token_a, &["cli_a/claude"]).await;
    enable_subscription(&app, client_a, "cli_a/claude", &["claude-sonnet"]).await;
    let batch_id = create_batch(&app, &[client_a]).await;
    let poll = poll_collect(&app, &token_a, &["cli_a/claude"]).await;
    let uid = job_uid(&poll);

    let (status, body) = send_result(&app, &token_b, &uid, "cli_a/claude", "sk-live-1").await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(parse_response(&body)["error"], "bad_request");
    let jobs = app.state.db.collect_batch_jobs(batch_id).expect("jobs");
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].status, JobStatus::Delivered);
    let keys = active_keys(&app);
    assert!(
        !keys.iter().any(|key| key.subscription == "cli_a/claude"),
        "a key must not be written for the victim subscription"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn disabled_subscription_is_not_requested() {
    let app = spawn_app().await;
    let (client_id, token) = create_client(&app, "cli_a", "Agent A").await;
    report_subscriptions(&app, &token, &["cli_a/claude", "cli_a/codex"]).await;
    enable_subscription(&app, client_id, "cli_a/claude", &["claude-sonnet"]).await;
    let _batch_id = create_batch(&app, &[client_id]).await;

    let poll = poll_collect(&app, &token, &["cli_a/claude", "cli_a/codex"]).await;

    let names: Vec<&str> = poll["subscriptions"]
        .as_array()
        .expect("poll subscriptions")
        .iter()
        .map(|subscription| subscription["name"].as_str().expect("subscription name"))
        .collect();
    assert_eq!(names, vec!["cli_a/claude"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn oversized_poll_and_result_return_413() {
    let app = spawn_app().await;
    let (_client_id, token) = create_client(&app, "cli_a", "Agent A").await;

    let poll = format!(
        r#"{{"protocol":2,"action":"poll","timeout_ms":0,"subscriptions":["cli_a/{}"]}}"#,
        "x".repeat(9_000)
    );
    let (status, body) = call_text(&app, EVENTS, &token, &poll).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(parse_response(&body)["error"], "bad_request");

    let result = "x".repeat(140_000);
    let (status, body) = call_text(&app, SEND, &token, &result).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(parse_response(&body)["error"], "bad_request");
}

#[tokio::test(flavor = "multi_thread")]
async fn audit_detail_has_no_key() {
    let app = spawn_app().await;
    let (batch_id, job_id, _token) = collect_once(&app, "cli_a").await;

    let jobs = app.state.db.collect_batch_jobs(batch_id).expect("jobs");
    assert_eq!(jobs.len(), 1);
    let items = app.state.db.collect_job_items(job_id).expect("items");
    assert_eq!(items.len(), 1);
    let fingerprint = items[0]
        .key_fingerprint
        .as_deref()
        .expect("key fingerprint");
    assert_eq!(fingerprint.len(), 8);
    assert!(!fingerprint.contains("sk-live-1"));

    for event in app.state.db.list_collect_events(200).expect("events") {
        assert!(
            !event.detail.contains("sk-live-1"),
            "audit detail leaked the key: {}",
            event.detail
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn check_does_not_claim_job() {
    let app = spawn_app().await;
    let (client_id, token) = create_client(&app, "cli_a", "Agent A").await;
    report_subscriptions(&app, &token, &["cli_a/claude"]).await;
    enable_subscription(&app, client_id, "cli_a/claude", &["claude-sonnet"]).await;
    let batch_id = create_batch(&app, &[client_id]).await;

    let (status, body) = call_text(
        &app,
        EVENTS,
        &token,
        &events_body("check", 0, Some(&["cli_a/claude"])),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    let body = parse_response(&body);
    assert_eq!(body["action"], "check");
    assert_eq!(body["client"]["slug"], "cli_a");
    assert_eq!(body["client"]["status"], "active");
    let jobs = app.state.db.collect_batch_jobs(batch_id).expect("jobs");
    assert_eq!(jobs[0].status, JobStatus::Queued);
}

#[tokio::test(flavor = "multi_thread")]
async fn recovery_marks_delivered_failed() {
    let app = spawn_app().await;
    let (client_id, token) = create_client(&app, "cli_a", "Agent A").await;
    report_subscriptions(&app, &token, &["cli_a/claude"]).await;
    enable_subscription(&app, client_id, "cli_a/claude", &["claude-sonnet"]).await;
    let batch_id = create_batch(&app, &[client_id]).await;
    let _poll = poll_collect(&app, &token, &["cli_a/claude"]).await;

    let settings = CollectSettings::load(&app.state.db).expect("settings");
    let recovered = recover_orphans(&app.state.db, &settings, newapi_keyhub::now_ms())
        .expect("recover orphans");

    assert!(recovered.contains(&batch_id));
    let jobs = app.state.db.collect_batch_jobs(batch_id).expect("jobs");
    assert_eq!(jobs[0].status, JobStatus::Failed);
    assert_eq!(jobs[0].error_code.as_deref(), Some("server_restart"));
    let batch = app
        .state
        .db
        .collect_batch(batch_id)
        .expect("batch lookup")
        .expect("batch");
    assert_eq!(batch.status, BatchStatus::Failed);
}

#[tokio::test(flavor = "multi_thread")]
async fn scheduled_run_now_applies_batch_parameters() {
    let app = spawn_app().await;
    let (client_id, token) = create_client(&app, "cli_a", "Agent A").await;
    report_subscriptions(&app, &token, &["cli_a/claude"]).await;
    enable_subscription(&app, client_id, "cli_a/claude", &["claude-sonnet"]).await;

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/admin/collect/schedules",
        Some(app.admin_token),
        Some(json!({
            "label": "每 30 分钟",
            "client_ids": [client_id],
            "subscription_names": ["cli_a/claude"],
            "subscription_timeout_ms": 7000,
            "budget_ms": 50000,
            "job_deadline_secs": 300,
            "expression": "0 */30 * * * *",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create schedule failed: {body}");
    let schedule_id = body_of(&body)["id"].as_i64().expect("schedule id");

    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/admin/collect/schedules/{schedule_id}/run"),
        Some(app.admin_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "run schedule failed: {body}");
    let created = body_of(&body);
    assert_eq!(created["batch"]["trigger"], "schedule");
    assert_eq!(created["batch"]["schedule_id"], json!(schedule_id));

    let poll = poll_collect(&app, &token, &["cli_a/claude"]).await;
    assert_eq!(poll["budget_ms"], 50000);
    assert_eq!(poll["subscriptions"][0]["name"], "cli_a/claude");
    assert_eq!(poll["subscriptions"][0]["timeout_ms"], 7000);
}
