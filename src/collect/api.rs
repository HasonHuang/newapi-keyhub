use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, FailedToBufferBody};
use axum::extract::{DefaultBodyLimit, Extension, Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::post;

use crate::collect::auth::authenticate;
use crate::collect::hub::{CollectHub, WaitError};
use crate::collect::ingest::{ApplyError, apply_result};
use crate::collect::model::{ClientStatus, CollectClient, NewCollectEvent};
use crate::collect::protocol::{
    CheckSubscription, JobSubscription, PollMode, PollResponse, ResultResponse, parse_poll_request,
    parse_report_request, parse_result_request, render_poll_response, render_result_response,
};
use crate::collect::runner::{DeliverableJob, take_next_job};
use crate::collect::settings::CollectSettings;
use crate::collect::subscription::validate_owned_subscription_name;
use crate::state::AppState;
use crate::validation::{validate_ingest, validate_record_only_ingest};

const POLL_BODY_LIMIT: usize = 8 * 1024;
const ROUTER_BODY_LIMIT: usize = 128 * 1024;
const POLL_RATE_LIMIT: usize = 20;
const POLL_RATE_WINDOW: Duration = Duration::from_secs(60);
const REPORT_RATE_LIMIT: usize = 60;
const REPORT_RATE_WINDOW: Duration = Duration::from_secs(60);

/// Build the agent router. The caller nests it under `/api/agent/v1`.
pub fn agent_router(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/events", post(events))
        .route("/send", post(send))
        .route("/report", post(report))
        .layer(DefaultBodyLimit::max(ROUTER_BODY_LIMIT))
        .route_layer(middleware::from_fn_with_state(state, require_agent))
}

async fn require_agent(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let settings = match CollectSettings::load(&state.db) {
        Ok(settings) => settings,
        Err(error) => {
            tracing::error!(%error, "cannot load collect settings");
            return protocol_error(StatusCode::INTERNAL_SERVER_ERROR, "internal");
        }
    };
    if !settings.enabled {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(token) = crate::api::bearer_token(request.headers()) else {
        return protocol_error(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    match authenticate(&state.db, &token) {
        Ok(Some(client)) if client.status == ClientStatus::Disabled => {
            protocol_error(StatusCode::FORBIDDEN, "disabled")
        }
        Ok(Some(client)) => {
            request.extensions_mut().insert(client);
            next.run(request).await
        }
        Ok(None) => protocol_error(StatusCode::UNAUTHORIZED, "unauthorized"),
        Err(error) => {
            tracing::error!(%error, "cannot authenticate collect client");
            protocol_error(StatusCode::INTERNAL_SERVER_ERROR, "internal")
        }
    }
}

async fn events(
    State(state): State<AppState>,
    Extension(client): Extension<CollectClient>,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let Ok(body) = body else {
        return protocol_error(StatusCode::PAYLOAD_TOO_LARGE, "bad_request");
    };
    match handle_events(&state, &client, &body).await {
        Ok(response) => response,
        Err(error) => {
            tracing::error!(%error, "agent request failed");
            protocol_error(StatusCode::INTERNAL_SERVER_ERROR, "internal")
        }
    }
}

async fn handle_events(
    state: &AppState,
    client: &CollectClient,
    body: &[u8],
) -> anyhow::Result<Response> {
    if body.len() > POLL_BODY_LIMIT {
        return Ok(protocol_error(StatusCode::PAYLOAD_TOO_LARGE, "bad_request"));
    }
    let Ok(text) = std::str::from_utf8(body) else {
        return Ok(protocol_error(StatusCode::BAD_REQUEST, "bad_request"));
    };
    let request = match parse_poll_request(text) {
        Ok(request) => request,
        Err(error) => return Ok(protocol_error(parse_status(error.code), error.code)),
    };

    if !state
        .collect_hub
        .allow_poll(client.id, POLL_RATE_LIMIT, POLL_RATE_WINDOW)
    {
        return Ok(protocol_error(StatusCode::TOO_MANY_REQUESTS, "bad_request"));
    }

    let now = crate::now_ms();
    let settings = CollectSettings::load(&state.db)?;
    if let Some(version) = request.agent_version.as_deref() {
        state
            .db
            .set_collect_client_agent_version(client.id, version, now)?;
    }

    let reported = request.subscriptions.clone();
    if let Some(subscriptions) = &reported {
        if subscriptions.is_empty() {
            state
                .db
                .mark_all_collect_subscriptions_unavailable(client.id, now)?;
        } else {
            for subscription in subscriptions {
                if validate_owned_subscription_name(&client.slug, subscription).is_err() {
                    return Ok(protocol_error(StatusCode::BAD_REQUEST, "bad_request"));
                }
            }
            if let Err(error) = if settings.allow_new_subscriptions {
                state
                    .db
                    .upsert_collect_subscriptions(client.id, subscriptions, now)
            } else {
                state
                    .db
                    .upsert_known_collect_subscriptions(client.id, subscriptions, now)
            } {
                if error.to_string().contains("已属于其他客户端") {
                    return Ok(protocol_error(StatusCode::BAD_REQUEST, "bad_request"));
                }
                return Err(error);
            }
            state
                .db
                .mark_collect_subscriptions_missing(client.id, subscriptions, now)?;
        }
    }

    state.db.touch_collect_client_seen(client.id, now)?;
    match request.mode {
        PollMode::Check => {
            let subscriptions = state
                .db
                .list_collect_subscriptions(client.id)?
                .into_iter()
                .map(|subscription| CheckSubscription {
                    name: subscription.name,
                    available: subscription.available,
                })
                .collect();
            let response = PollResponse::Check {
                client_slug: client.slug.clone(),
                status: client.status.to_string(),
                subscriptions,
            };
            Ok(protocol_response(
                StatusCode::OK,
                render_poll_response(&response),
            ))
        }
        PollMode::Poll => {
            let current_subscriptions: Vec<String> = match &reported {
                Some(subscriptions) => subscriptions.clone(),
                None => state
                    .db
                    .list_collect_subscriptions(client.id)?
                    .into_iter()
                    .filter(|subscription| subscription.available)
                    .map(|subscription| subscription.name)
                    .collect(),
            };
            let guard = match state.collect_hub.begin_wait(client.id) {
                Ok(guard) => guard,
                Err(WaitError::AlreadyPolling) => {
                    return Ok(protocol_error(StatusCode::CONFLICT, "already_polling"));
                }
            };

            let first =
                take_next_job(&state.db, client.id, &current_subscriptions, &settings, now)?;
            if let Some(deliverable) = first {
                let response = collect_response(&deliverable);
                drop(guard);
                return Ok(response);
            }
            if request.wait_ms == 0 {
                let response = idle_response();
                drop(guard);
                return Ok(response);
            }

            let wait = Duration::from_millis(request.wait_ms.min(settings.poll_timeout_ms));
            guard.wait(wait).await;

            let second = second_poll_check(&state.collect_hub, client.id, || {
                take_next_job(
                    &state.db,
                    client.id,
                    &current_subscriptions,
                    &settings,
                    crate::now_ms(),
                )
            })?;
            match second {
                Some(deliverable) => Ok(collect_response(&deliverable)),
                None => Ok(idle_response()),
            }
        }
    }
}

/// Run the second job check while one waiter guards the client.
///
/// A different poll that owns the client now makes this request return Idle.
fn second_poll_check<F>(
    hub: &CollectHub,
    client_id: i64,
    take: F,
) -> anyhow::Result<Option<DeliverableJob>>
where
    F: FnOnce() -> anyhow::Result<Option<DeliverableJob>>,
{
    let guard = match hub.begin_wait(client_id) {
        Ok(guard) => guard,
        Err(WaitError::AlreadyPolling) => return Ok(None),
    };
    let result = take()?;
    drop(guard);
    Ok(result)
}

async fn send(
    State(state): State<AppState>,
    Extension(client): Extension<CollectClient>,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let body = match body {
        Ok(body) => body,
        Err(BytesRejection::FailedToBufferBody(FailedToBufferBody::LengthLimitError(_))) => {
            return result_response(
                StatusCode::PAYLOAD_TOO_LARGE,
                &ResultResponse::Error {
                    code: "bad_request".into(),
                },
            );
        }
        Err(_) => {
            return result_response(
                StatusCode::BAD_REQUEST,
                &ResultResponse::Error {
                    code: "bad_request".into(),
                },
            );
        }
    };
    if body.len() > ROUTER_BODY_LIMIT {
        return result_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            &ResultResponse::Error {
                code: "bad_request".into(),
            },
        );
    }
    let Ok(text) = std::str::from_utf8(&body) else {
        return result_response(
            StatusCode::BAD_REQUEST,
            &ResultResponse::Error {
                code: "bad_request".into(),
            },
        );
    };
    let request = match parse_result_request(text) {
        Ok(request) => request,
        Err(error) => {
            return result_response(
                parse_status(error.code),
                &ResultResponse::Error {
                    code: error.code.to_string(),
                },
            );
        }
    };

    match apply_result(&state, &client, &request, crate::now_ms()) {
        Ok(_) => result_response(StatusCode::OK, &ResultResponse::Ok),
        Err(error) => {
            let Some(apply_error) = error.downcast_ref::<ApplyError>() else {
                tracing::error!(%error, "agent result failed");
                return result_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &ResultResponse::Error {
                        code: "internal".into(),
                    },
                );
            };
            let status = match apply_error.code {
                "bad_request" | "unexpected_subscription" | "job_expired" => {
                    StatusCode::BAD_REQUEST
                }
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            result_response(
                status,
                &ResultResponse::Error {
                    code: apply_error.code.to_string(),
                },
            )
        }
    }
}

async fn report(
    State(state): State<AppState>,
    Extension(client): Extension<CollectClient>,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let body = match body {
        Ok(body) => body,
        Err(BytesRejection::FailedToBufferBody(FailedToBufferBody::LengthLimitError(_))) => {
            return protocol_error(StatusCode::PAYLOAD_TOO_LARGE, "bad_request");
        }
        Err(_) => return protocol_error(StatusCode::BAD_REQUEST, "bad_request"),
    };
    match handle_report(&state, &client, &body).await {
        Ok(response) => response,
        Err(error) => {
            tracing::error!(%error, "agent report failed");
            protocol_error(StatusCode::INTERNAL_SERVER_ERROR, "internal")
        }
    }
}

async fn handle_report(
    state: &AppState,
    client: &CollectClient,
    body: &[u8],
) -> anyhow::Result<Response> {
    if body.len() > POLL_BODY_LIMIT {
        return Ok(protocol_error(StatusCode::PAYLOAD_TOO_LARGE, "bad_request"));
    }
    let Ok(text) = std::str::from_utf8(body) else {
        return Ok(protocol_error(StatusCode::BAD_REQUEST, "bad_request"));
    };
    let request = match parse_report_request(text) {
        Ok(request) => request,
        Err(error) => return Ok(protocol_error(parse_status(error.code), error.code)),
    };

    if !state
        .collect_hub
        .allow_report(client.id, REPORT_RATE_LIMIT, REPORT_RATE_WINDOW)
    {
        return Ok(protocol_error(StatusCode::TOO_MANY_REQUESTS, "bad_request"));
    }

    let now = crate::now_ms();
    state.db.touch_collect_client_seen(client.id, now)?;
    if validate_owned_subscription_name(&client.slug, &request.subscription).is_err() {
        return report_failure(state, client, "bad_request", now);
    }
    let settings = CollectSettings::load(&state.db)?;
    let subscription = state
        .db
        .list_collect_subscriptions(client.id)?
        .into_iter()
        .find(|subscription| subscription.name == request.subscription);
    let record_only = match &subscription {
        Some(subscription) if subscription.enabled && !subscription.models.is_empty() => false,
        Some(_) => {
            return report_failure(state, client, "subscription_not_configured", now);
        }
        None if settings.allow_new_subscriptions => true,
        None => {
            return report_failure(state, client, "subscription_not_configured", now);
        }
    };
    let normalized = if record_only {
        match validate_record_only_ingest(&request.key, &request.subscription) {
            Ok(normalized) => normalized,
            Err(error) if error.field == "key" => {
                tracing::warn!(%error, "agent report has an invalid key");
                return report_failure(state, client, "bad_format", now);
            }
            Err(error) => {
                tracing::error!(%error, "agent report has an invalid subscription name");
                return report_failure(state, client, "internal", now);
            }
        }
    } else {
        let subscription = subscription.expect("record-only path is checked above");
        match validate_ingest(&request.key, &request.subscription, subscription.models) {
            Ok(normalized) => normalized,
            Err(error) if error.field == "key" => {
                tracing::warn!(%error, "agent report has an invalid key");
                return report_failure(state, client, "bad_format", now);
            }
            Err(error) => {
                tracing::error!(%error, "agent report has an invalid subscription model");
                return report_failure(state, client, "internal", now);
            }
        }
    };

    state.db.ingest_key(normalized, now)?;
    state.db.upsert_collect_subscriptions(
        client.id,
        std::slice::from_ref(&request.subscription),
        now,
    )?;
    if record_only {
        state.db.insert_collect_event(&NewCollectEvent {
            at_ms: now,
            actor: "agent".into(),
            kind: "subscription_recorded".into(),
            severity: "info".into(),
            client_id: Some(client.id),
            batch_id: None,
            job_id: None,
            detail: format!("subscription={}", request.subscription),
        })?;
    }
    state.db.touch_collect_client_success(client.id, now)?;
    state
        .db
        .set_collect_client_result(client.id, true, None, now)?;
    Ok(result_response(StatusCode::OK, &ResultResponse::Ok))
}

/// Record one rejected report and return its protocol error.
fn report_failure(
    state: &AppState,
    client: &CollectClient,
    code: &str,
    now_ms: i64,
) -> anyhow::Result<Response> {
    state
        .db
        .set_collect_client_result(client.id, false, Some(code), now_ms)?;
    let status = if code == "internal" {
        StatusCode::INTERNAL_SERVER_ERROR
    } else {
        StatusCode::BAD_REQUEST
    };
    Ok(protocol_error(status, code))
}

fn result_response(status: StatusCode, response: &ResultResponse) -> Response {
    protocol_response(status, render_result_response(response))
}

fn idle_response() -> Response {
    protocol_response(StatusCode::OK, render_poll_response(&PollResponse::Idle))
}

fn collect_response(deliverable: &DeliverableJob) -> Response {
    let subscriptions = deliverable
        .subscriptions
        .iter()
        .map(|subscription| JobSubscription {
            name: subscription.name.clone(),
            timeout_ms: subscription.timeout_ms,
        })
        .collect();
    let response = PollResponse::Collect {
        batch_id: deliverable.job.batch_id.unwrap_or(0),
        job_uid: deliverable.job.job_uid.clone(),
        budget_ms: deliverable.budget_ms,
        deadline_ms: deliverable.job.deadline_at_ms,
        subscriptions,
    };
    protocol_response(StatusCode::OK, render_poll_response(&response))
}

fn parse_status(code: &str) -> StatusCode {
    if code == "protocol_unsupported" {
        StatusCode::UPGRADE_REQUIRED
    } else {
        StatusCode::BAD_REQUEST
    }
}

fn protocol_response(status: StatusCode, body: String) -> Response {
    let mut response = (status, body).into_response();
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn protocol_error(status: StatusCode, code: &str) -> Response {
    protocol_response(
        status,
        render_poll_response(&PollResponse::Error {
            code: code.to_string(),
        }),
    )
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::header::{AUTHORIZATION, HeaderMap};
    use axum::http::{Method, Request as HttpRequest};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use super::*;
    use crate::collect::auth::{NewCollectClient, create_client};
    use crate::collect::batch::{BatchOverrides, NewBatch, create_batch};
    use crate::collect::model::{ClientStatus, CollectTrigger, JobStatus};
    use crate::collect::subscription::CollectSubscriptionPatch;
    use crate::config::Config;
    use crate::store::{Db, KeyFilter};

    const EVENTS: &str = "/api/agent/v1/events";
    const SEND: &str = "/api/agent/v1/send";
    const REPORT: &str = "/api/agent/v1/report";

    fn test_state(enabled: bool) -> (AppState, String, i64) {
        let db = Db::in_memory().unwrap();
        db.set_setting("collect_enabled", if enabled { "true" } else { "false" })
            .unwrap();
        let (client, token) = create_client(
            &db,
            &NewCollectClient {
                slug: "cli_a".into(),
                name: "A".into(),
            },
            1_000,
        )
        .unwrap();
        let config = Config {
            bind_addr: "127.0.0.1:0".into(),
            base_path: String::new(),
            database_path: ":memory:".into(),
            push_schedules: vec!["00:00:00".into()],
            newapi_timeout_secs: 5,
            push_max_attempts: 2,
            push_retry_delay_ms: 1,
        };
        let state = AppState::new(config, db).unwrap();
        (state, token, client.id)
    }

    fn full(local_name: &str) -> String {
        format!("cli_a/{local_name}")
    }

    fn enable_subscription(db: &Db, client_id: i64, local_name: &str) {
        let name = full(local_name);
        db.upsert_collect_subscriptions(client_id, std::slice::from_ref(&name), 2_000)
            .unwrap();
        let subscription = db
            .list_collect_subscriptions(client_id)
            .unwrap()
            .into_iter()
            .find(|subscription| subscription.name == name)
            .unwrap();
        db.update_collect_subscription(
            client_id,
            subscription.id,
            &CollectSubscriptionPatch {
                enabled: Some(true),
                models: Some(vec!["m".into()]),
            },
            2_000,
        )
        .unwrap();
    }

    fn queue_job(db: &Db, client_id: i64) -> i64 {
        create_batch(
            db,
            &NewBatch {
                label: None,
                client_ids: vec![client_id],
                subscription_names: None,
                trigger: CollectTrigger::Manual,
                parent_batch_id: None,
                schedule_id: None,
                requested_by: None,
                overrides: BatchOverrides::default(),
            },
            &CollectSettings::default(),
            crate::now_ms(),
        )
        .unwrap()
        .batch
        .id
    }

    /// Create and deliver one job. Returns its UID.
    fn delivered_job_uid(db: &Db, client_id: i64, available: &[&str]) -> String {
        let batch_id = queue_job(db, client_id);
        let job = db
            .collect_batch_jobs(batch_id)
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        let slug = db.collect_client(client_id).unwrap().unwrap().slug;
        let subscriptions: Vec<String> = available
            .iter()
            .map(|key| format!("{slug}/{key}"))
            .collect();
        crate::collect::runner::take_next_job(
            db,
            client_id,
            &subscriptions,
            &CollectSettings::default(),
            crate::now_ms(),
        )
        .unwrap()
        .expect("the job must be deliverable");
        job.job_uid
    }

    async fn call(
        app: &Router,
        path: &str,
        token: Option<&str>,
        body: &str,
    ) -> (StatusCode, HeaderMap, String) {
        let mut builder = HttpRequest::builder()
            .method(Method::POST)
            .uri(path)
            .header(CONTENT_TYPE, "application/json");
        if let Some(token) = token {
            builder = builder.header(AUTHORIZATION, format!("Bearer {token}"));
        }
        let response = app
            .clone()
            .oneshot(builder.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            headers,
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    fn body_json(body: &str) -> serde_json::Value {
        serde_json::from_str(body).unwrap_or_else(|error| panic!("invalid JSON {body}: {error}"))
    }

    /// Poll or check request body. `subscriptions` is absent when `None`.
    fn events_body(action: &str, timeout_ms: u64, subscriptions: Option<&[&str]>) -> String {
        let mut value = serde_json::json!({
            "protocol": 2,
            "action": action,
        });
        if action == "poll" {
            value["timeout_ms"] = serde_json::json!(timeout_ms);
        }
        if let Some(subscriptions) = subscriptions {
            value["subscriptions"] = serde_json::json!(subscriptions);
        }
        value.to_string()
    }

    fn send_body(job_uid: &str, items: serde_json::Value) -> String {
        serde_json::json!({
            "protocol": 2,
            "job_uid": job_uid,
            "items": items,
        })
        .to_string()
    }

    fn assert_json_no_store(headers: &HeaderMap) {
        assert_eq!(
            headers.get(CONTENT_TYPE).unwrap(),
            "application/json; charset=utf-8"
        );
        assert_eq!(headers.get(CACHE_CONTROL).unwrap(), "no-store");
    }

    #[tokio::test]
    async fn check_returns_subscriptions_without_claiming_job() {
        let (state, token, client_id) = test_state(true);
        let db = state.db.clone();
        db.set_setting("collect_allow_new_subscriptions", "true")
            .unwrap();
        enable_subscription(&db, client_id, "a");
        let batch_id = queue_job(&db, client_id);
        let app = crate::api::router(state);

        let (status, headers, body) = call(
            &app,
            EVENTS,
            Some(&token),
            &events_body("check", 0, Some(&["cli_a/a", "cli_a/b"])),
        )
        .await;

        assert_eq!(status, StatusCode::OK);
        assert_json_no_store(&headers);
        let body = body_json(&body);
        assert_eq!(body["protocol"], 2);
        assert_eq!(body["action"], "check");
        assert_eq!(body["client"]["slug"], "cli_a");
        assert_eq!(body["client"]["status"], "active");
        let states: Vec<(&str, &str)> = body["subscriptions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|subscription| {
                (
                    subscription["name"].as_str().unwrap(),
                    subscription["state"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            states,
            vec![("cli_a/a", "available"), ("cli_a/b", "available")]
        );
        let subscriptions = db.list_collect_subscriptions(client_id).unwrap();
        assert!(
            subscriptions
                .iter()
                .any(|subscription| subscription.name == full("a"))
        );
        assert!(
            subscriptions
                .iter()
                .any(|subscription| subscription.name == full("b"))
        );
        let jobs = db.collect_batch_jobs(batch_id).unwrap();
        assert_eq!(jobs[0].status, JobStatus::Queued);
    }

    #[test]
    fn second_poll_check_holds_the_waiter_during_take() {
        let hub = CollectHub::new();
        let mut waiter_present = false;

        let outcome = second_poll_check(&hub, 7, || {
            waiter_present = matches!(hub.begin_wait(7), Err(WaitError::AlreadyPolling));
            Ok(None)
        })
        .unwrap();

        assert!(outcome.is_none());
        assert!(waiter_present, "the second take must run with a waiter");
        assert!(hub.begin_wait(7).is_ok());
    }

    #[test]
    fn second_poll_check_returns_idle_when_another_poll_owns_the_client() {
        let hub = CollectHub::new();
        let other = hub.begin_wait(7).unwrap();

        let outcome = second_poll_check(&hub, 7, || panic!("take must not run")).unwrap();

        assert!(outcome.is_none());
        drop(other);
    }

    #[tokio::test]
    async fn poll_filters_subscriptions_from_the_job() {
        let (state, token, client_id) = test_state(true);
        let db = state.db.clone();
        enable_subscription(&db, client_id, "a");
        enable_subscription(&db, client_id, "b");
        let batch_id = queue_job(&db, client_id);
        let job_id = db.collect_batch_jobs(batch_id).unwrap()[0].id;
        let app = crate::api::router(state);

        let (status, _, body) = call(
            &app,
            EVENTS,
            Some(&token),
            &events_body("poll", 0, Some(&["cli_a/a"])),
        )
        .await;

        assert_eq!(status, StatusCode::OK);
        let body = body_json(&body);
        assert_eq!(body["action"], "collect");
        let names: Vec<&str> = body["subscriptions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|subscription| subscription["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["cli_a/a"]);
        assert_eq!(body["subscriptions"][0]["timeout_ms"], 5000);
        let items = db.collect_job_items(job_id).unwrap();
        let b = items
            .iter()
            .find(|item| item.name == full("b"))
            .expect("b item must exist");
        assert_eq!(b.status, crate::collect::model::ItemStatus::Skipped);
        assert_eq!(b.error_code.as_deref(), Some("unavailable"));
    }

    #[tokio::test]
    async fn long_poll_returns_idle_after_the_configured_timeout() {
        let (state, token, _) = test_state(true);
        state
            .db
            .set_setting("collect_poll_timeout_ms", "50")
            .unwrap();
        let app = crate::api::router(state);

        let started = std::time::Instant::now();
        let (status, _, body) = call(
            &app,
            EVENTS,
            Some(&token),
            &events_body("poll", 10000, None),
        )
        .await;
        let elapsed = started.elapsed();

        assert_eq!(status, StatusCode::OK);
        assert_eq!(body_json(&body)["action"], "idle");
        assert!(
            elapsed >= Duration::from_millis(40),
            "returned too early: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "returned too late: {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn poll_body_over_128k_returns_protocol_413() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);
        let body = "x".repeat(140_000);

        let (status, headers, body) = call(&app, EVENTS, Some(&token), &body).await;

        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_json_no_store(&headers);
        assert_eq!(body_json(&body)["error"], "bad_request");
    }

    #[tokio::test]
    async fn poll_returns_idle_when_no_job() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);

        let (status, headers, body) =
            call(&app, EVENTS, Some(&token), &events_body("poll", 0, None)).await;

        assert_eq!(status, StatusCode::OK);
        assert_json_no_store(&headers);
        assert_eq!(body_json(&body)["action"], "idle");
    }

    #[tokio::test]
    async fn poll_wakes_immediately_when_job_is_created() {
        let (state, token, client_id) = test_state(true);
        let db = state.db.clone();
        enable_subscription(&db, client_id, "a");
        let app = crate::api::router(state.clone());

        let poll_app = app.clone();
        let poll_token = token.clone();
        let handle = tokio::spawn(async move {
            call(
                &poll_app,
                EVENTS,
                Some(&poll_token),
                &events_body("poll", 5000, None),
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(100)).await;

        let batch_id = queue_job(&db, client_id);
        state.collect_hub.notify(client_id);

        let (status, _, body) = handle.await.unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body_json(&body)["action"], "collect");
        let jobs = db.collect_batch_jobs(batch_id).unwrap();
        assert_eq!(jobs[0].status, JobStatus::Delivered);
    }

    #[tokio::test]
    async fn second_concurrent_poll_returns_already_polling() {
        let (state, token, client_id) = test_state(true);
        let app = crate::api::router(state.clone());

        let poll_app = app.clone();
        let poll_token = token.clone();
        let handle = tokio::spawn(async move {
            call(
                &poll_app,
                EVENTS,
                Some(&poll_token),
                &events_body("poll", 5000, None),
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(100)).await;

        let (status, headers, body) =
            call(&app, EVENTS, Some(&token), &events_body("poll", 5000, None)).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_json_no_store(&headers);
        assert_eq!(body_json(&body)["error"], "already_polling");

        state.collect_hub.notify(client_id);
        let (first_status, _, first_body) = handle.await.unwrap();
        assert_eq!(first_status, StatusCode::OK);
        assert_eq!(body_json(&first_body)["action"], "idle");
    }

    #[tokio::test]
    async fn disabled_flag_returns_404() {
        let (state, token, _) = test_state(false);
        let app = crate::api::router(state);

        let (status, _, body) =
            call(&app, EVENTS, Some(&token), &events_body("poll", 0, None)).await;

        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body.is_empty());
    }

    #[tokio::test]
    async fn unauthorized_returns_401_and_disabled_returns_403() {
        let (state, token, client_id) = test_state(true);
        let app = crate::api::router(state.clone());
        let poll = events_body("poll", 0, None);

        let (status, _, body) = call(&app, EVENTS, None, &poll).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body_json(&body)["error"], "unauthorized");

        let (status, _, body) = call(&app, EVENTS, Some("bad-token"), &poll).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body_json(&body)["error"], "unauthorized");

        state
            .db
            .set_collect_client_status(client_id, ClientStatus::Disabled, crate::now_ms())
            .unwrap();
        let (status, _, body) = call(&app, EVENTS, Some(&token), &poll).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body_json(&body)["error"], "disabled");

        state
            .db
            .set_collect_client_status(client_id, ClientStatus::Revoked, crate::now_ms())
            .unwrap();
        let (status, _, body) = call(&app, EVENTS, Some(&token), &poll).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body_json(&body)["error"], "unauthorized");
    }

    #[tokio::test]
    async fn first_poll_updates_last_seen_from_null() {
        let (state, token, _) = test_state(true);
        let db = state.db.clone();
        let app = crate::api::router(state);

        let (status, _, _) = call(&app, EVENTS, Some(&token), &events_body("poll", 0, None)).await;
        assert_eq!(status, StatusCode::OK);

        let stored = db.collect_client_by_slug("cli_a").unwrap().unwrap();
        assert!(stored.last_seen_ms.is_some());
    }

    #[tokio::test]
    async fn poll_body_over_8k_returns_413() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);
        let body = format!(
            r#"{{"protocol":2,"action":"poll","timeout_ms":0,"subscriptions":["cli_a/{}"]}}"#,
            "x".repeat(9_000)
        );

        let (status, headers, body) = call(&app, EVENTS, Some(&token), &body).await;

        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_json_no_store(&headers);
        assert_eq!(body_json(&body)["error"], "bad_request");
    }

    #[tokio::test]
    async fn agent_body_limit_overrides_the_api_limit() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);
        let body = format!(
            r#"{{"protocol":2,"action":"poll","timeout_ms":0,"subscriptions":["cli_a/{}"]}}"#,
            "x".repeat(70_000)
        );

        let (status, _, body) = call(&app, EVENTS, Some(&token), &body).await;

        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(body_json(&body)["error"], "bad_request");
    }

    #[tokio::test]
    async fn poll_rate_limit_returns_429() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);

        let poll = events_body("poll", 0, None);
        for _ in 0..POLL_RATE_LIMIT {
            let (status, _, _) = call(&app, EVENTS, Some(&token), &poll).await;
            assert_eq!(status, StatusCode::OK);
        }
        let (status, _, body) = call(&app, EVENTS, Some(&token), &poll).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(body_json(&body)["error"], "bad_request");
    }

    #[tokio::test]
    async fn report_rate_limit_returns_429() {
        let (state, token, client_id) = test_state(true);
        let db = state.db.clone();
        enable_subscription(&db, client_id, "a");
        let app = crate::api::router(state);
        let body = report_body("cli_a/a", "sk-1");

        for _ in 0..REPORT_RATE_LIMIT {
            let (status, _, _) = call(&app, REPORT, Some(&token), &body).await;
            assert_eq!(status, StatusCode::OK);
        }
        let (status, _, body) = call(&app, REPORT, Some(&token), &body).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(body_json(&body)["error"], "bad_request");
    }

    #[tokio::test]
    async fn rate_limited_poll_does_not_change_client_state() {
        let (state, token, client_id) = test_state(true);
        let db = state.db.clone();
        let app = crate::api::router(state);

        let poll = events_body("poll", 0, None);
        for _ in 0..POLL_RATE_LIMIT {
            let (status, _, _) = call(&app, EVENTS, Some(&token), &poll).await;
            assert_eq!(status, StatusCode::OK);
        }
        let (status, _, body) = call(
            &app,
            EVENTS,
            Some(&token),
            r#"{"protocol":2,"action":"poll","timeout_ms":0,"agent_version":"9.9.9"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(body_json(&body)["error"], "bad_request");

        let stored = db.collect_client(client_id).unwrap().unwrap();
        assert_eq!(stored.agent_version, None);
    }

    #[tokio::test]
    async fn protocol_version_mismatch_returns_426() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);

        let (status, _, body) = call(
            &app,
            EVENTS,
            Some(&token),
            r#"{"protocol":1,"action":"poll","timeout_ms":0}"#,
        )
        .await;

        assert_eq!(status, StatusCode::UPGRADE_REQUIRED);
        assert_eq!(body_json(&body)["error"], "protocol_unsupported");
    }

    #[tokio::test]
    async fn malformed_body_returns_400() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);

        let (status, _, body) = call(&app, EVENTS, Some(&token), "nope\n").await;

        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body_json(&body)["error"], "bad_request");
    }

    #[tokio::test]
    async fn poll_rejects_a_foreign_subscription_name() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);

        let (status, _, body) = call(
            &app,
            EVENTS,
            Some(&token),
            &events_body("poll", 0, Some(&["cli_b/a"])),
        )
        .await;

        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body_json(&body)["error"], "bad_request");
    }

    #[tokio::test]
    async fn poll_does_not_create_unknown_subscriptions_when_disabled() {
        let (state, token, client_id) = test_state(true);
        let db = state.db.clone();
        enable_subscription(&db, client_id, "a");
        let app = crate::api::router(state);

        let (status, _, body) = call(
            &app,
            EVENTS,
            Some(&token),
            &events_body("poll", 0, Some(&["cli_a/a", "cli_a/b"])),
        )
        .await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(body_json(&body)["action"], "idle");
        let subscriptions = db.list_collect_subscriptions(client_id).unwrap();
        assert_eq!(subscriptions.len(), 1);
        assert_eq!(subscriptions[0].name, full("a"));
        assert!(subscriptions[0].available);
    }

    #[tokio::test]
    async fn poll_without_subscriptions_keeps_availability() {
        let (state, token, client_id) = test_state(true);
        let db = state.db.clone();
        enable_subscription(&db, client_id, "a");
        db.upsert_collect_subscriptions(client_id, &[full("b")], 2_000)
            .unwrap();
        db.mark_collect_subscriptions_missing(client_id, &[full("a")], 3_000)
            .unwrap();
        let app = crate::api::router(state);

        let (status, _, body) =
            call(&app, EVENTS, Some(&token), &events_body("poll", 0, None)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body_json(&body)["action"], "idle");

        let subscriptions = db.list_collect_subscriptions(client_id).unwrap();
        let a = subscriptions
            .iter()
            .find(|subscription| subscription.name == full("a"))
            .unwrap();
        let b = subscriptions
            .iter()
            .find(|subscription| subscription.name == full("b"))
            .unwrap();
        assert!(a.available);
        assert!(!b.available);
    }

    #[tokio::test]
    async fn poll_stores_agent_version() {
        let (state, token, client_id) = test_state(true);
        let db = state.db.clone();
        let app = crate::api::router(state);

        let (status, _, _) = call(
            &app,
            EVENTS,
            Some(&token),
            r#"{"protocol":2,"action":"poll","timeout_ms":0,"agent_version":"0.1.0"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let stored = db.collect_client(client_id).unwrap().unwrap();
        assert_eq!(stored.agent_version.as_deref(), Some("0.1.0"));
    }

    #[tokio::test]
    async fn send_result_ingests_key_and_returns_ok() {
        let (state, token, client_id) = test_state(true);
        let db = state.db.clone();
        enable_subscription(&db, client_id, "a");
        let uid = delivered_job_uid(&db, client_id, &["a"]);
        let app = crate::api::router(state);

        let request = send_body(
            &uid,
            serde_json::json!([{"subscription": "cli_a/a", "status": "ok", "key": "sk-1"}]),
        );
        let (status, headers, body) = call(&app, SEND, Some(&token), &request).await;

        assert_eq!(status, StatusCode::OK);
        assert_json_no_store(&headers);
        assert_eq!(body_json(&body)["action"], "ok");
        let keys = db
            .list_keys(&KeyFilter {
                limit: 10,
                ..Default::default()
            })
            .unwrap()
            .0;
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].key, "sk-1");
    }

    #[tokio::test]
    async fn send_unexpected_subscription_returns_400_and_writes_nothing() {
        let (state, token, client_id) = test_state(true);
        let db = state.db.clone();
        enable_subscription(&db, client_id, "a");
        let uid = delivered_job_uid(&db, client_id, &["a"]);
        let app = crate::api::router(state);

        let request = send_body(
            &uid,
            serde_json::json!([{"subscription": "cli_a/c", "status": "ok", "key": "sk-2"}]),
        );
        let (status, headers, body) = call(&app, SEND, Some(&token), &request).await;

        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_json_no_store(&headers);
        assert_eq!(body_json(&body)["error"], "unexpected_subscription");
        assert!(db.list_keys(&KeyFilter::default()).unwrap().0.is_empty());
    }

    #[tokio::test]
    async fn send_malformed_body_returns_400() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);

        let (status, _, body) = call(&app, SEND, Some(&token), "nope\n").await;

        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body_json(&body)["error"], "bad_request");
    }

    #[tokio::test]
    async fn send_body_over_128k_returns_413() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);
        let body = "x".repeat(140_000);

        let (status, headers, body) = call(&app, SEND, Some(&token), &body).await;

        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_json_no_store(&headers);
        assert_eq!(body_json(&body)["error"], "bad_request");
    }

    #[tokio::test]
    async fn send_protocol_version_mismatch_returns_426() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);

        let body = serde_json::json!({
            "protocol": 1,
            "job_uid": "job",
            "items": [{"subscription": "cli_a/a", "status": "ok", "key": "sk-1"}],
        })
        .to_string();
        let (status, _, body) = call(&app, SEND, Some(&token), &body).await;

        assert_eq!(status, StatusCode::UPGRADE_REQUIRED);
        assert_eq!(body_json(&body)["error"], "protocol_unsupported");
    }

    #[tokio::test]
    async fn send_body_over_8k_is_not_a_413() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);
        let body = format!(
            r#"{{"protocol":2,"job_uid":"job","items":"{}"}}"#,
            "x".repeat(100_000)
        );

        let (status, _, body) = call(&app, SEND, Some(&token), &body).await;

        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body_json(&body)["error"], "bad_request");
    }

    #[tokio::test]
    async fn send_expired_job_returns_400_and_writes_no_key() {
        let (state, token, client_id) = test_state(true);
        let db = state.db.clone();
        enable_subscription(&db, client_id, "a");
        let uid = delivered_job_uid(&db, client_id, &["a"]);
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE collect_jobs SET deadline_at_ms = 0 WHERE job_uid = ?1",
                rusqlite::params![uid],
            )?;
            Ok(())
        })
        .unwrap();
        let app = crate::api::router(state);

        let request = send_body(
            &uid,
            serde_json::json!([{"subscription": "cli_a/a", "status": "ok", "key": "sk-1"}]),
        );
        let (status, _, body) = call(&app, SEND, Some(&token), &request).await;

        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body_json(&body)["error"], "job_expired");
        assert!(db.list_keys(&KeyFilter::default()).unwrap().0.is_empty());
    }

    #[tokio::test]
    async fn send_requires_authentication() {
        let (state, _, _) = test_state(true);
        let app = crate::api::router(state);

        let (status, _, body) = call(
            &app,
            SEND,
            None,
            r#"{"protocol":2,"job_uid":"j","items":[]}"#,
        )
        .await;

        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body_json(&body)["error"], "unauthorized");
    }

    fn report_body(subscription: &str, key: &str) -> String {
        serde_json::json!({
            "protocol": 2,
            "subscription": subscription,
            "key": key,
        })
        .to_string()
    }

    #[tokio::test]
    async fn report_ingests_key_and_updates_client() {
        let (state, token, client_id) = test_state(true);
        let db = state.db.clone();
        enable_subscription(&db, client_id, "a");
        db.mark_collect_subscriptions_missing(client_id, &[full("a")], 2_500)
            .unwrap();
        let app = crate::api::router(state);

        let (status, headers, body) = call(
            &app,
            REPORT,
            Some(&token),
            &report_body("cli_a/a", "  sk-1  "),
        )
        .await;

        assert_eq!(status, StatusCode::OK);
        assert_json_no_store(&headers);
        assert_eq!(body_json(&body)["action"], "ok");
        let keys = db.list_keys(&KeyFilter::default()).unwrap().0;
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].key, "sk-1");
        assert_eq!(keys[0].models, vec!["m"]);

        let subscription = db
            .list_collect_subscriptions(client_id)
            .unwrap()
            .into_iter()
            .find(|subscription| subscription.name == full("a"))
            .unwrap();
        assert!(subscription.available);
        let stored = db.collect_client(client_id).unwrap().unwrap();
        assert!(stored.last_success_ms.is_some());
        assert_eq!(stored.last_error_code, None);
    }

    #[tokio::test]
    async fn report_requires_an_enabled_subscription() {
        let (state, token, client_id) = test_state(true);
        let db = state.db.clone();
        enable_subscription(&db, client_id, "a");
        let subscription = db
            .list_collect_subscriptions(client_id)
            .unwrap()
            .into_iter()
            .find(|subscription| subscription.name == full("a"))
            .unwrap();
        db.update_collect_subscription(
            client_id,
            subscription.id,
            &CollectSubscriptionPatch {
                enabled: Some(false),
                models: None,
            },
            3_000,
        )
        .unwrap();
        let app = crate::api::router(state);

        let (status, _, body) =
            call(&app, REPORT, Some(&token), &report_body("cli_a/a", "sk-1")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body_json(&body)["error"], "subscription_not_configured");
        assert!(db.list_keys(&KeyFilter::default()).unwrap().0.is_empty());

        let stored = db.collect_client(client_id).unwrap().unwrap();
        assert_eq!(
            stored.last_error_code.as_deref(),
            Some("subscription_not_configured")
        );

        let (status, _, body) = call(
            &app,
            REPORT,
            Some(&token),
            &report_body("cli_a/missing", "sk-1"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body_json(&body)["error"], "subscription_not_configured");
    }

    #[tokio::test]
    async fn report_records_a_new_subscription_when_allowed() {
        let (state, token, client_id) = test_state(true);
        let db = state.db.clone();
        db.set_setting("collect_allow_new_subscriptions", "true")
            .unwrap();
        let app = crate::api::router(state);

        let (status, headers, body) = call(
            &app,
            REPORT,
            Some(&token),
            &report_body("cli_a/new", "  sk-new  "),
        )
        .await;

        assert_eq!(status, StatusCode::OK);
        assert_json_no_store(&headers);
        assert_eq!(body_json(&body)["action"], "ok");

        let subscription = db
            .list_collect_subscriptions(client_id)
            .unwrap()
            .into_iter()
            .find(|subscription| subscription.name == full("new"))
            .expect("the reported subscription must be recorded");
        assert!(!subscription.enabled);
        assert!(subscription.models.is_empty());
        assert!(subscription.available);

        let keys = db.list_keys(&KeyFilter::default()).unwrap().0;
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].key, "sk-new");
        assert_eq!(keys[0].subscription, full("new"));
        assert!(keys[0].models.is_empty());

        let stored = db.collect_client(client_id).unwrap().unwrap();
        assert!(stored.last_success_ms.is_some());
        assert_eq!(stored.last_error_code, None);
    }

    #[tokio::test]
    async fn report_rejects_a_new_subscription_when_not_allowed() {
        let (state, token, client_id) = test_state(true);
        let db = state.db.clone();
        let app = crate::api::router(state);

        let (status, _, body) = call(
            &app,
            REPORT,
            Some(&token),
            &report_body("cli_a/new", "sk-new"),
        )
        .await;

        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body_json(&body)["error"], "subscription_not_configured");
        assert!(db.list_collect_subscriptions(client_id).unwrap().is_empty());
        assert!(db.list_keys(&KeyFilter::default()).unwrap().0.is_empty());
    }

    #[tokio::test]
    async fn report_rejects_a_foreign_subscription_name() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);

        let (status, _, body) =
            call(&app, REPORT, Some(&token), &report_body("cli_b/a", "sk-1")).await;

        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body_json(&body)["error"], "bad_request");
    }

    #[tokio::test]
    async fn report_rejects_an_empty_or_invalid_key() {
        let (state, token, client_id) = test_state(true);
        let db = state.db.clone();
        enable_subscription(&db, client_id, "a");
        let app = crate::api::router(state);

        let (status, _, body) =
            call(&app, REPORT, Some(&token), &report_body("cli_a/a", "  ")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body_json(&body)["error"], "bad_format");

        let (status, _, body) = call(
            &app,
            REPORT,
            Some(&token),
            &report_body("cli_a/a", "sk\u{1}bad"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body_json(&body)["error"], "bad_request");
        assert!(db.list_keys(&KeyFilter::default()).unwrap().0.is_empty());
    }

    #[tokio::test]
    async fn report_protocol_version_mismatch_returns_426() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);

        let (status, _, body) = call(
            &app,
            REPORT,
            Some(&token),
            r#"{"protocol":1,"subscription":"cli_a/a","key":"sk-1"}"#,
        )
        .await;

        assert_eq!(status, StatusCode::UPGRADE_REQUIRED);
        assert_eq!(body_json(&body)["error"], "protocol_unsupported");
    }

    #[tokio::test]
    async fn report_requires_authentication() {
        let (state, _, _) = test_state(true);
        let app = crate::api::router(state);

        let (status, _, body) = call(&app, REPORT, None, &report_body("cli_a/a", "sk-1")).await;

        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body_json(&body)["error"], "unauthorized");
    }

    #[tokio::test]
    async fn report_is_hidden_when_collect_is_disabled() {
        let (state, token, _) = test_state(false);
        let app = crate::api::router(state);

        let (status, _, body) =
            call(&app, REPORT, Some(&token), &report_body("cli_a/a", "sk-1")).await;

        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body.is_empty());
    }

    #[tokio::test]
    async fn report_malformed_body_returns_400() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);

        let (status, _, body) = call(&app, REPORT, Some(&token), "nope").await;

        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body_json(&body)["error"], "bad_request");
    }

    #[tokio::test]
    async fn report_body_over_8k_returns_413() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);
        let body = report_body("cli_a/a", &"x".repeat(9_000));

        let (status, headers, body) = call(&app, REPORT, Some(&token), &body).await;

        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_json_no_store(&headers);
        assert_eq!(body_json(&body)["error"], "bad_request");
    }
}
