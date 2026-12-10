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
use crate::collect::model::{ClientStatus, CollectClient};
use crate::collect::protocol::{
    CheckSubscription, JobSubscription, PollMode, PollResponse, ResultResponse, parse_poll_request,
    parse_result_request, render_poll_response, render_result_response,
};
use crate::collect::runner::{DeliverableJob, take_next_job};
use crate::collect::settings::CollectSettings;
use crate::collect::subscription::validate_owned_subscription_name;
use crate::state::AppState;

const POLL_BODY_LIMIT: usize = 8 * 1024;
const ROUTER_BODY_LIMIT: usize = 128 * 1024;
const POLL_RATE_LIMIT: usize = 20;
const POLL_RATE_WINDOW: Duration = Duration::from_secs(60);

/// Build the agent router. The caller nests it under `/api/agent/v1`.
pub fn agent_router(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/events", post(events))
        .route("/send", post(send))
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
            if let Err(error) = state
                .db
                .upsert_collect_subscriptions(client.id, subscriptions, now)
            {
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
        HeaderValue::from_static("text/plain; charset=utf-8"),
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
            .header(CONTENT_TYPE, "text/plain; charset=utf-8");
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

    fn assert_text_no_store(headers: &HeaderMap) {
        assert_eq!(
            headers.get(CONTENT_TYPE).unwrap(),
            "text/plain; charset=utf-8"
        );
        assert_eq!(headers.get(CACHE_CONTROL).unwrap(), "no-store");
    }

    #[tokio::test]
    async fn check_returns_subscriptions_without_claiming_job() {
        let (state, token, client_id) = test_state(true);
        let db = state.db.clone();
        enable_subscription(&db, client_id, "a");
        let batch_id = queue_job(&db, client_id);
        let app = crate::api::router(state);

        let (status, headers, body) = call(
            &app,
            EVENTS,
            Some(&token),
            "PROTOCOL 1\nCHECK\nSUBSCRIPTIONS cli_a/a cli_a/b\nEND\n",
        )
        .await;

        assert_eq!(status, StatusCode::OK);
        assert_text_no_store(&headers);
        assert_eq!(
            body,
            "PROTOCOL 1\nOK cli_a active\nSUBSCRIPTION cli_a/a available\nSUBSCRIPTION cli_a/b available\nEND\n"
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
            "PROTOCOL 1\nPOLL 0\nSUBSCRIPTIONS cli_a/a\nEND\n",
        )
        .await;

        assert_eq!(status, StatusCode::OK);
        assert!(
            body.contains("\nSUBSCRIPTION cli_a/a 5000\n"),
            "unexpected body: {body}"
        );
        assert!(
            !body.contains("\nSUBSCRIPTION cli_a/b "),
            "b must not be delivered: {body}"
        );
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
        let (status, _, body) =
            call(&app, EVENTS, Some(&token), "PROTOCOL 1\nPOLL 10000\nEND\n").await;
        let elapsed = started.elapsed();

        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "PROTOCOL 1\nIDLE\nEND\n");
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
        assert_text_no_store(&headers);
        assert_eq!(body, "PROTOCOL 1\nERROR bad_request\nEND\n");
    }

    #[tokio::test]
    async fn poll_returns_idle_when_no_job() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);

        let (status, headers, body) =
            call(&app, EVENTS, Some(&token), "PROTOCOL 1\nPOLL 0\nEND\n").await;

        assert_eq!(status, StatusCode::OK);
        assert_text_no_store(&headers);
        assert_eq!(body, "PROTOCOL 1\nIDLE\nEND\n");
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
                "PROTOCOL 1\nPOLL 5000\nEND\n",
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(100)).await;

        let batch_id = queue_job(&db, client_id);
        state.collect_hub.notify(client_id);

        let (status, _, body) = handle.await.unwrap();
        assert_eq!(status, StatusCode::OK);
        assert!(
            body.starts_with("PROTOCOL 1\nCOLLECT "),
            "unexpected body: {body}"
        );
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
                "PROTOCOL 1\nPOLL 5000\nEND\n",
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(100)).await;

        let (status, headers, body) =
            call(&app, EVENTS, Some(&token), "PROTOCOL 1\nPOLL 5000\nEND\n").await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_text_no_store(&headers);
        assert_eq!(body, "PROTOCOL 1\nERROR already_polling\nEND\n");

        state.collect_hub.notify(client_id);
        let (first_status, _, first_body) = handle.await.unwrap();
        assert_eq!(first_status, StatusCode::OK);
        assert_eq!(first_body, "PROTOCOL 1\nIDLE\nEND\n");
    }

    #[tokio::test]
    async fn disabled_flag_returns_404() {
        let (state, token, _) = test_state(false);
        let app = crate::api::router(state);

        let (status, _, body) = call(&app, EVENTS, Some(&token), "PROTOCOL 1\nPOLL 0\nEND\n").await;

        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body.is_empty());
    }

    #[tokio::test]
    async fn unauthorized_returns_401_and_disabled_returns_403() {
        let (state, token, client_id) = test_state(true);
        let app = crate::api::router(state.clone());

        let (status, _, body) = call(&app, EVENTS, None, "PROTOCOL 1\nPOLL 0\nEND\n").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body, "PROTOCOL 1\nERROR unauthorized\nEND\n");

        let (status, _, body) =
            call(&app, EVENTS, Some("bad-token"), "PROTOCOL 1\nPOLL 0\nEND\n").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body, "PROTOCOL 1\nERROR unauthorized\nEND\n");

        state
            .db
            .set_collect_client_status(client_id, ClientStatus::Disabled, crate::now_ms())
            .unwrap();
        let (status, _, body) = call(&app, EVENTS, Some(&token), "PROTOCOL 1\nPOLL 0\nEND\n").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body, "PROTOCOL 1\nERROR disabled\nEND\n");

        state
            .db
            .set_collect_client_status(client_id, ClientStatus::Revoked, crate::now_ms())
            .unwrap();
        let (status, _, body) = call(&app, EVENTS, Some(&token), "PROTOCOL 1\nPOLL 0\nEND\n").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body, "PROTOCOL 1\nERROR unauthorized\nEND\n");
    }

    #[tokio::test]
    async fn first_poll_updates_last_seen_from_null() {
        let (state, token, _) = test_state(true);
        let db = state.db.clone();
        let app = crate::api::router(state);

        let (status, _, _) = call(&app, EVENTS, Some(&token), "PROTOCOL 1\nPOLL 0\nEND\n").await;
        assert_eq!(status, StatusCode::OK);

        let stored = db.collect_client_by_slug("cli_a").unwrap().unwrap();
        assert!(stored.last_seen_ms.is_some());
    }

    #[tokio::test]
    async fn poll_body_over_8k_returns_413() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);
        let body = format!("PROTOCOL 1\nPOLL 0\n{}\nEND\n", "x".repeat(9_000));

        let (status, headers, body) = call(&app, EVENTS, Some(&token), &body).await;

        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_text_no_store(&headers);
        assert_eq!(body, "PROTOCOL 1\nERROR bad_request\nEND\n");
    }

    #[tokio::test]
    async fn agent_body_limit_overrides_the_api_limit() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);
        let body = format!("PROTOCOL 1\nPOLL 0\n{}\nEND\n", "x".repeat(70_000));

        let (status, _, body) = call(&app, EVENTS, Some(&token), &body).await;

        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(body, "PROTOCOL 1\nERROR bad_request\nEND\n");
    }

    #[tokio::test]
    async fn poll_rate_limit_returns_429() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);

        for _ in 0..POLL_RATE_LIMIT {
            let (status, _, _) =
                call(&app, EVENTS, Some(&token), "PROTOCOL 1\nPOLL 0\nEND\n").await;
            assert_eq!(status, StatusCode::OK);
        }
        let (status, _, body) = call(&app, EVENTS, Some(&token), "PROTOCOL 1\nPOLL 0\nEND\n").await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(body, "PROTOCOL 1\nERROR bad_request\nEND\n");
    }

    #[tokio::test]
    async fn rate_limited_poll_does_not_change_client_state() {
        let (state, token, client_id) = test_state(true);
        let db = state.db.clone();
        let app = crate::api::router(state);

        for _ in 0..POLL_RATE_LIMIT {
            let (status, _, _) =
                call(&app, EVENTS, Some(&token), "PROTOCOL 1\nPOLL 0\nEND\n").await;
            assert_eq!(status, StatusCode::OK);
        }
        let (status, _, body) = call(
            &app,
            EVENTS,
            Some(&token),
            "PROTOCOL 1\nPOLL 0\nAGENT_VERSION 9.9.9\nEND\n",
        )
        .await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(body, "PROTOCOL 1\nERROR bad_request\nEND\n");

        let stored = db.collect_client(client_id).unwrap().unwrap();
        assert_eq!(stored.agent_version, None);
    }

    #[tokio::test]
    async fn protocol_version_mismatch_returns_426() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);

        let (status, _, body) = call(&app, EVENTS, Some(&token), "PROTOCOL 2\nPOLL 0\nEND\n").await;

        assert_eq!(status, StatusCode::UPGRADE_REQUIRED);
        assert_eq!(body, "PROTOCOL 1\nERROR protocol_unsupported\nEND\n");
    }

    #[tokio::test]
    async fn malformed_body_returns_400() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);

        let (status, _, body) = call(&app, EVENTS, Some(&token), "nope\n").await;

        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, "PROTOCOL 1\nERROR bad_request\nEND\n");
    }

    #[tokio::test]
    async fn poll_rejects_a_foreign_subscription_name() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);

        let (status, _, body) = call(
            &app,
            EVENTS,
            Some(&token),
            "PROTOCOL 1\nPOLL 0\nSUBSCRIPTIONS cli_b/a\nEND\n",
        )
        .await;

        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, "PROTOCOL 1\nERROR bad_request\nEND\n");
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

        let (status, _, body) = call(&app, EVENTS, Some(&token), "PROTOCOL 1\nPOLL 0\nEND\n").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "PROTOCOL 1\nIDLE\nEND\n");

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
            "PROTOCOL 1\nPOLL 0\nAGENT_VERSION 0.1.0\nEND\n",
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

        let body = format!("PROTOCOL 1\nRESULT {uid}\nITEM cli_a/a OK\nKEY\tsk-1\nEND\n");
        let (status, headers, body) = call(&app, SEND, Some(&token), &body).await;

        assert_eq!(status, StatusCode::OK);
        assert_text_no_store(&headers);
        assert_eq!(body, "PROTOCOL 1\nOK\nEND\n");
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

        let body = format!("PROTOCOL 1\nRESULT {uid}\nITEM cli_a/c OK\nKEY\tsk-2\nEND\n");
        let (status, headers, body) = call(&app, SEND, Some(&token), &body).await;

        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_text_no_store(&headers);
        assert_eq!(body, "PROTOCOL 1\nERROR unexpected_subscription\nEND\n");
        assert!(db.list_keys(&KeyFilter::default()).unwrap().0.is_empty());
    }

    #[tokio::test]
    async fn send_malformed_body_returns_400() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);

        let (status, _, body) = call(&app, SEND, Some(&token), "nope\n").await;

        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, "PROTOCOL 1\nERROR bad_request\nEND\n");
    }

    #[tokio::test]
    async fn send_body_over_128k_returns_413() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);
        let body = "x".repeat(140_000);

        let (status, headers, body) = call(&app, SEND, Some(&token), &body).await;

        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_text_no_store(&headers);
        assert_eq!(body, "PROTOCOL 1\nERROR bad_request\nEND\n");
    }

    #[tokio::test]
    async fn send_protocol_version_mismatch_returns_426() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);

        let body = "PROTOCOL 2\nRESULT job\nITEM a OK\nKEY\tsk-1\nEND\n";
        let (status, _, body) = call(&app, SEND, Some(&token), body).await;

        assert_eq!(status, StatusCode::UPGRADE_REQUIRED);
        assert_eq!(body, "PROTOCOL 1\nERROR protocol_unsupported\nEND\n");
    }

    #[tokio::test]
    async fn send_body_over_8k_is_not_a_413() {
        let (state, token, _) = test_state(true);
        let app = crate::api::router(state);
        let body = format!("PROTOCOL 1\nRESULT job\n{}\nEND\n", "x".repeat(100_000));

        let (status, _, body) = call(&app, SEND, Some(&token), &body).await;

        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, "PROTOCOL 1\nERROR bad_request\nEND\n");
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

        let body = format!("PROTOCOL 1\nRESULT {uid}\nITEM cli_a/a OK\nKEY\tsk-1\nEND\n");
        let (status, _, body) = call(&app, SEND, Some(&token), &body).await;

        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, "PROTOCOL 1\nERROR job_expired\nEND\n");
        assert!(db.list_keys(&KeyFilter::default()).unwrap().0.is_empty());
    }

    #[tokio::test]
    async fn send_requires_authentication() {
        let (state, _, _) = test_state(true);
        let app = crate::api::router(state);

        let (status, _, body) = call(&app, SEND, None, "PROTOCOL 1\nRESULT j\nEND\n").await;

        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body, "PROTOCOL 1\nERROR unauthorized\nEND\n");
    }
}
