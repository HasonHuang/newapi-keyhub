mod common;

use axum::http::{Method, StatusCode};
use serde_json::json;

use newapi_keyhub::collect::model::{BatchStatus, JobStatus};
use newapi_keyhub::collect::runner::recover_orphans;
use newapi_keyhub::collect::settings::CollectSettings;
use newapi_keyhub::model::{ApiKey, KeyStatus};
use newapi_keyhub::store::KeyFilter;

use common::{TestApp, body_of, call, call_text, spawn_app};

const EVENTS: &str = "/api/agent/v1/events";
const SEND: &str = "/api/agent/v1/send";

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

async fn report_sources(app: &TestApp, token: &str, sources: &str) {
    let body = format!("PROTOCOL 1\nPOLL 0\nSOURCES {sources}\nEND\n");
    let (status, response) = call_text(app, EVENTS, token, &body).await;
    assert_eq!(status, StatusCode::OK, "source report failed: {response}");
}

async fn enable_source(app: &TestApp, client_id: i64, source: &str, models: &[&str]) {
    let path = format!("/api/admin/collect/clients/{client_id}/sources/{source}");
    let (status, body) = call(
        app,
        Method::PUT,
        &path,
        Some(app.admin_token),
        Some(json!({"enabled": true, "models": models})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "enable source failed: {body}");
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

async fn poll_collect(app: &TestApp, token: &str, sources: &str) -> String {
    let body = format!("PROTOCOL 1\nPOLL 5000\nSOURCES {sources}\nEND\n");
    let (status, response) = call_text(app, EVENTS, token, &body).await;
    assert_eq!(status, StatusCode::OK, "poll failed: {response}");
    assert!(
        response.starts_with("PROTOCOL 1\nCOLLECT "),
        "poll did not return a job: {response}"
    );
    response
}

fn job_uid(poll: &str) -> String {
    poll.lines()
        .find(|line| line.starts_with("COLLECT "))
        .expect("COLLECT line")
        .split(' ')
        .nth(2)
        .expect("job uid")
        .to_string()
}

async fn send_result(
    app: &TestApp,
    token: &str,
    job_uid: &str,
    source: &str,
    key: &str,
    models: &str,
) -> (StatusCode, String) {
    let body = format!(
        "PROTOCOL 1\nRESULT {job_uid}\nITEM {source} OK\nKEY\t{key}\nMODELS\t{models}\nEND\n"
    );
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
    report_sources(app, &token, "claude").await;
    enable_source(app, client_id, "claude", &["claude-sonnet"]).await;
    let batch_id = create_batch(app, &[client_id]).await;
    let poll = poll_collect(app, &token, "claude").await;
    let uid = job_uid(&poll);
    let (status, body) =
        send_result(app, &token, &uid, "claude", "sk-live-1", "claude-sonnet").await;
    assert_eq!(status, StatusCode::OK, "send failed: {body}");
    assert_eq!(body, "PROTOCOL 1\nOK\nEND\n");
    let job_id = app.state.db.collect_batch_jobs(batch_id).expect("jobs")[0].id;
    (batch_id, job_id, token)
}

#[tokio::test(flavor = "multi_thread")]
async fn manual_batch_collects_and_pushes() {
    let app = spawn_app().await;
    let admin = app.admin_token;

    // 2. Create the client and save its token.
    let (client_id, client_token) = create_client(&app, "cli_a", "Agent A").await;

    // 3. Report the local source. The client is idle.
    let (status, body) = call_text(
        &app,
        EVENTS,
        &client_token,
        "PROTOCOL 1\nPOLL 0\nSOURCES claude\nEND\n",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "PROTOCOL 1\nIDLE\nEND\n");

    // 4. Enable the source and set the server models.
    let source_path = format!("/api/admin/collect/clients/{client_id}/sources/claude");
    let (status, response) = call(
        &app,
        Method::PUT,
        &source_path,
        Some(admin),
        Some(json!({"enabled": true, "models": ["claude-sonnet"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");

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
        "PROTOCOL 1\nPOLL 5000\nSOURCES claude\nEND\n",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        poll.starts_with("PROTOCOL 1\nCOLLECT "),
        "unexpected poll body: {poll}"
    );
    assert!(
        poll.contains("\nSOURCE claude 5000\n"),
        "missing source line: {poll}"
    );
    let uid = job_uid(&poll);

    // 7. Send one result.
    let result = format!(
        "PROTOCOL 1\nRESULT {uid}\nITEM claude OK\nKEY\tsk-live-1\nMODELS\tclaude-sonnet\nEND\n"
    );
    let (status, body) = call_text(&app, SEND, &client_token, &result).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, "PROTOCOL 1\nOK\nEND\n");

    // 8. The key is active under the client source.
    let keys = active_keys(&app);
    let key = keys
        .iter()
        .find(|record| record.key == "sk-live-1")
        .expect("collected key must be active");
    assert_eq!(key.source, "cli_a/claude");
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

    // 10. Add a rule for the collected source.
    let (status, rule) = call(
        &app,
        Method::POST,
        "/api/admin/rules",
        Some(admin),
        Some(json!({
            "source": "cli_a/claude",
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
        Some(json!({"key": "sk-direct", "source": "direct", "model": ["gpt-4o"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ingest}");
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_token_returns_401() {
    let app = spawn_app().await;

    let (status, body) = call_text(&app, EVENTS, "wrong-token", "PROTOCOL 1\nPOLL 0\nEND\n").await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, "PROTOCOL 1\nERROR unauthorized\nEND\n");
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

    let (status, body) = call_text(&app, EVENTS, &token, "PROTOCOL 1\nPOLL 0\nEND\n").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, "PROTOCOL 1\nERROR unauthorized\nEND\n");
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

    let (status, body) = call_text(&app, EVENTS, &token, "PROTOCOL 1\nPOLL 0\nEND\n").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body, "PROTOCOL 1\nERROR disabled\nEND\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn result_for_another_client_is_rejected() {
    let app = spawn_app().await;
    let (client_a, token_a) = create_client(&app, "cli_a", "Agent A").await;
    let (_client_b, token_b) = create_client(&app, "cli_b", "Agent B").await;
    report_sources(&app, &token_a, "claude").await;
    enable_source(&app, client_a, "claude", &["claude-sonnet"]).await;
    let batch_id = create_batch(&app, &[client_a]).await;
    let poll = poll_collect(&app, &token_a, "claude").await;
    let uid = job_uid(&poll);

    let (status, body) =
        send_result(&app, &token_b, &uid, "claude", "sk-live-1", "claude-sonnet").await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, "PROTOCOL 1\nERROR bad_request\nEND\n");
    let jobs = app.state.db.collect_batch_jobs(batch_id).expect("jobs");
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].status, JobStatus::Delivered);
    let keys = active_keys(&app);
    assert!(
        !keys.iter().any(|key| key.source == "cli_a/claude"),
        "a key must not be written for the victim source"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn disabled_source_is_not_requested() {
    let app = spawn_app().await;
    let (client_id, token) = create_client(&app, "cli_a", "Agent A").await;
    report_sources(&app, &token, "claude codex").await;
    enable_source(&app, client_id, "claude", &["claude-sonnet"]).await;
    let _batch_id = create_batch(&app, &[client_id]).await;

    let poll = poll_collect(&app, &token, "claude codex").await;

    assert!(
        poll.contains("\nSOURCE claude 5000\n"),
        "enabled source is missing: {poll}"
    );
    assert!(
        !poll.contains("SOURCE codex"),
        "disabled source must not be requested: {poll}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn oversized_poll_and_result_return_413() {
    let app = spawn_app().await;
    let (_client_id, token) = create_client(&app, "cli_a", "Agent A").await;

    let poll = format!("PROTOCOL 1\nPOLL 0\n{}\nEND\n", "x".repeat(9_000));
    let (status, body) = call_text(&app, EVENTS, &token, &poll).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(body, "PROTOCOL 1\nERROR bad_request\nEND\n");

    let result = "x".repeat(140_000);
    let (status, body) = call_text(&app, SEND, &token, &result).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(body, "PROTOCOL 1\nERROR bad_request\nEND\n");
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
    report_sources(&app, &token, "claude").await;
    enable_source(&app, client_id, "claude", &["claude-sonnet"]).await;
    let batch_id = create_batch(&app, &[client_id]).await;

    let (status, body) = call_text(&app, EVENTS, &token, "PROTOCOL 1\nCHECK\nEND\n").await;

    assert_eq!(status, StatusCode::OK);
    assert!(
        body.starts_with("PROTOCOL 1\nOK cli_a active\n"),
        "unexpected check body: {body}"
    );
    let jobs = app.state.db.collect_batch_jobs(batch_id).expect("jobs");
    assert_eq!(jobs[0].status, JobStatus::Queued);
}

#[tokio::test(flavor = "multi_thread")]
async fn recovery_marks_delivered_failed() {
    let app = spawn_app().await;
    let (client_id, token) = create_client(&app, "cli_a", "Agent A").await;
    report_sources(&app, &token, "claude").await;
    enable_source(&app, client_id, "claude", &["claude-sonnet"]).await;
    let batch_id = create_batch(&app, &[client_id]).await;
    let _poll = poll_collect(&app, &token, "claude").await;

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
    report_sources(&app, &token, "claude").await;
    enable_source(&app, client_id, "claude", &["claude-sonnet"]).await;

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/admin/collect/schedules",
        Some(app.admin_token),
        Some(json!({
            "label": "每 30 分钟",
            "client_ids": [client_id],
            "source_keys": ["claude"],
            "source_timeout_ms": 7000,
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

    let poll = poll_collect(&app, &token, "claude").await;
    let collect = poll
        .lines()
        .find(|line| line.starts_with("COLLECT "))
        .expect("COLLECT line");
    assert_eq!(collect.split(' ').nth(3), Some("50000"));
    assert!(poll.contains("SOURCE claude 7000"), "{poll}");
}
