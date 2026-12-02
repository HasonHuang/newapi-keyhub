use axum::Json;
use axum::Router;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::routing::{get, post, put};
use serde::{Deserialize, Serialize};

use crate::api::{ApiError, ApiResult, ok};
use crate::collect::auth::{
    NewCollectClient, create_client as create_client_record, revoke_client as revoke_client_record,
    rotate_token as rotate_token_record,
};
use crate::collect::model::{ClientStatus, CollectClient, CollectSource, NewCollectEvent};
use crate::collect::settings::CollectSettings;
use crate::collect::source::{CollectSourcePatch, validate_client_slug};
use crate::state::AppState;

const TOKEN_NOTICE: &str = "This token is shown once. Save it now.";

/// Settings values in the admin API shape.
#[derive(Clone, Serialize, Deserialize)]
pub struct CollectSettingsView {
    pub enabled: bool,
    pub poll_timeout_ms: u64,
    pub source_timeout_ms: u64,
    pub budget_ms: u64,
    pub max_sources_per_job: u32,
    pub job_deadline_secs: u64,
    pub offline_after_secs: u64,
    pub redeliver_after_secs: u64,
    pub result_grace_secs: u64,
}

impl From<CollectSettings> for CollectSettingsView {
    fn from(value: CollectSettings) -> Self {
        Self {
            enabled: value.enabled,
            poll_timeout_ms: value.poll_timeout_ms,
            source_timeout_ms: value.source_timeout_ms,
            budget_ms: value.budget_ms,
            max_sources_per_job: value.max_sources_per_job,
            job_deadline_secs: value.job_deadline_secs,
            offline_after_secs: value.offline_after_secs,
            redeliver_after_secs: value.redeliver_after_secs,
            result_grace_secs: value.result_grace_secs,
        }
    }
}

impl From<CollectSettingsView> for CollectSettings {
    fn from(value: CollectSettingsView) -> Self {
        Self {
            enabled: value.enabled,
            poll_timeout_ms: value.poll_timeout_ms,
            source_timeout_ms: value.source_timeout_ms,
            budget_ms: value.budget_ms,
            max_sources_per_job: value.max_sources_per_job,
            job_deadline_secs: value.job_deadline_secs,
            offline_after_secs: value.offline_after_secs,
            redeliver_after_secs: value.redeliver_after_secs,
            result_grace_secs: value.result_grace_secs,
        }
    }
}

#[derive(Deserialize)]
pub struct CreateClientRequest {
    pub slug: String,
    pub name: String,
}

#[derive(Serialize)]
pub struct CreateClientResponse {
    pub client: CollectClient,
    pub token: String,
    pub notice: &'static str,
}

#[derive(Deserialize)]
pub struct UpdateClientRequest {
    pub name: Option<String>,
    pub poll_interval_secs: Option<i64>,
    pub status: Option<String>,
}

#[derive(Deserialize)]
pub struct UpdateSourceRequest {
    pub enabled: Option<bool>,
    pub ingest_source: Option<String>,
    pub models: Option<Vec<String>>,
}

/// Build the collect admin router. The caller merges it inside `/api/admin`
/// before the admin auth layer.
pub fn admin_router(_state: AppState) -> Router<AppState> {
    Router::new()
        .route(
            "/collect/settings",
            get(get_collect_settings).put(put_collect_settings),
        )
        .route(
            "/collect/clients",
            get(list_collect_clients).post(create_collect_client),
        )
        .route(
            "/collect/clients/{id}",
            get(get_collect_client).patch(patch_collect_client),
        )
        .route(
            "/collect/clients/{id}/rotate-token",
            post(rotate_collect_client_token),
        )
        .route("/collect/clients/{id}/revoke", post(revoke_collect_client))
        .route(
            "/collect/clients/{id}/sources",
            get(list_collect_client_sources),
        )
        .route(
            "/collect/clients/{id}/sources/{source_key}",
            put(update_collect_client_source),
        )
}

async fn get_collect_settings(State(state): State<AppState>) -> ApiResult<CollectSettingsView> {
    let settings = CollectSettings::load(&state.db).map_err(ApiError::internal)?;
    Ok(ok(CollectSettingsView::from(settings)))
}

async fn put_collect_settings(
    State(state): State<AppState>,
    body: Result<Json<CollectSettingsView>, JsonRejection>,
) -> ApiResult<CollectSettingsView> {
    let settings = CollectSettings::from(json_body(body)?);
    settings
        .validate()
        .map_err(|error| ApiError::bad_request(error.message).with_field(error.field))?;
    settings.save(&state.db).map_err(ApiError::internal)?;
    insert_event(
        &state,
        "settings_updated",
        None,
        format!("enabled={}", settings.enabled),
    )?;
    Ok(ok(CollectSettingsView::from(settings)))
}

async fn list_collect_clients(State(state): State<AppState>) -> ApiResult<Vec<CollectClient>> {
    let clients = state
        .db
        .list_collect_clients()
        .map_err(ApiError::internal)?;
    Ok(ok(clients))
}

async fn create_collect_client(
    State(state): State<AppState>,
    body: Result<Json<CreateClientRequest>, JsonRejection>,
) -> ApiResult<CreateClientResponse> {
    let request = json_body(body)?;
    validate_client_slug(&request.slug)
        .map_err(|error| ApiError::bad_request(error.to_string()).with_field("slug"))?;
    let name = validate_client_name(&request.name)?;
    let (client, token) = create_client_record(
        &state.db,
        &NewCollectClient {
            slug: request.slug,
            name,
        },
        crate::now_ms(),
    )
    .map_err(store_error)?;
    insert_event(
        &state,
        "client_created",
        Some(client.id),
        format!("slug={}", client.slug),
    )?;
    Ok(ok(CreateClientResponse {
        client,
        token,
        notice: TOKEN_NOTICE,
    }))
}

async fn get_collect_client(
    State(state): State<AppState>,
    Path(client_id): Path<i64>,
) -> ApiResult<CollectClient> {
    let client = state
        .db
        .collect_client(client_id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("Client not found."))?;
    Ok(ok(client))
}

async fn patch_collect_client(
    State(state): State<AppState>,
    Path(client_id): Path<i64>,
    body: Result<Json<UpdateClientRequest>, JsonRejection>,
) -> ApiResult<CollectClient> {
    let request = json_body(body)?;
    if request.name.is_none() && request.poll_interval_secs.is_none() && request.status.is_none() {
        return Err(ApiError::bad_request("At least one field is required."));
    }
    let name = request
        .name
        .as_deref()
        .map(validate_client_name)
        .transpose()?;
    if let Some(poll) = request.poll_interval_secs
        && !(5..=3600).contains(&poll)
    {
        return Err(
            ApiError::bad_request("poll_interval_secs must be in 5..=3600.")
                .with_field("poll_interval_secs"),
        );
    }
    let status = parse_client_status(request.status.as_deref())?;

    let mut fields = Vec::new();
    if name.is_some() {
        fields.push("name");
    }
    if request.poll_interval_secs.is_some() {
        fields.push("poll_interval_secs");
    }
    if status.is_some() {
        fields.push("status");
    }

    let client = state
        .db
        .update_collect_client(
            client_id,
            name.as_deref(),
            request.poll_interval_secs,
            status,
            crate::now_ms(),
        )
        .map_err(store_error)?
        .ok_or_else(|| ApiError::not_found("Client not found."))?;
    insert_event(
        &state,
        "client_updated",
        Some(client_id),
        format!("fields={}", fields.join(",")),
    )?;
    Ok(ok(client))
}

async fn rotate_collect_client_token(
    State(state): State<AppState>,
    Path(client_id): Path<i64>,
) -> ApiResult<CreateClientResponse> {
    let token =
        rotate_token_record(&state.db, client_id, crate::now_ms()).map_err(missing_client_error)?;
    let client = state
        .db
        .collect_client(client_id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("Client not found."))?;
    insert_event(
        &state,
        "client_token_rotated",
        Some(client_id),
        String::new(),
    )?;
    Ok(ok(CreateClientResponse {
        client,
        token,
        notice: TOKEN_NOTICE,
    }))
}

async fn revoke_collect_client(
    State(state): State<AppState>,
    Path(client_id): Path<i64>,
) -> ApiResult<CollectClient> {
    revoke_client_record(&state.db, client_id, crate::now_ms()).map_err(missing_client_error)?;
    let client = state
        .db
        .collect_client(client_id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("Client not found."))?;
    insert_event(&state, "client_revoked", Some(client_id), String::new())?;
    Ok(ok(client))
}

async fn list_collect_client_sources(
    State(state): State<AppState>,
    Path(client_id): Path<i64>,
) -> ApiResult<Vec<CollectSource>> {
    let client = state
        .db
        .collect_client(client_id)
        .map_err(ApiError::internal)?;
    if client.is_none() {
        return Err(ApiError::not_found("Client not found."));
    }
    let sources = state
        .db
        .list_collect_sources(client_id)
        .map_err(ApiError::internal)?;
    Ok(ok(sources))
}

async fn update_collect_client_source(
    State(state): State<AppState>,
    Path((client_id, source_key)): Path<(i64, String)>,
    body: Result<Json<UpdateSourceRequest>, JsonRejection>,
) -> ApiResult<Vec<CollectSource>> {
    let request = json_body(body)?;
    let patch = CollectSourcePatch {
        enabled: request.enabled,
        ingest_source: request.ingest_source,
        models: request.models,
    };
    state
        .db
        .update_collect_source(client_id, &source_key, &patch, crate::now_ms())
        .map_err(source_error)?;
    insert_event(
        &state,
        "source_updated",
        Some(client_id),
        format!("client={client_id} source={source_key}"),
    )?;
    let sources = state
        .db
        .list_collect_sources(client_id)
        .map_err(ApiError::internal)?;
    Ok(ok(sources))
}

fn validate_client_name(raw: &str) -> Result<String, ApiError> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
        return Err(ApiError::bad_request(
            "Client name must be 1-100 characters without control characters.",
        )
        .with_field("name"));
    }
    Ok(name.to_string())
}

fn parse_client_status(value: Option<&str>) -> Result<Option<ClientStatus>, ApiError> {
    match value {
        None => Ok(None),
        Some("active") => Ok(Some(ClientStatus::Active)),
        Some("disabled") => Ok(Some(ClientStatus::Disabled)),
        Some("revoked") => Err(ApiError::bad_request(
            "Use the revoke endpoint to revoke a client.",
        )
        .with_field("status")),
        Some(other) => {
            Err(ApiError::bad_request(format!("Unknown status {other:?}.")).with_field("status"))
        }
    }
}

fn insert_event(
    state: &AppState,
    kind: &str,
    client_id: Option<i64>,
    detail: String,
) -> Result<(), ApiError> {
    state
        .db
        .insert_collect_event(&NewCollectEvent {
            at_ms: crate::now_ms(),
            actor: "admin".to_string(),
            kind: kind.to_string(),
            severity: "info".to_string(),
            client_id,
            batch_id: None,
            job_id: None,
            detail,
        })
        .map_err(ApiError::internal)?;
    Ok(())
}

fn json_body<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, ApiError> {
    body.map(|Json(value)| value)
        .map_err(|rejection| ApiError::bad_request(rejection.body_text()))
}

fn store_error(error: anyhow::Error) -> ApiError {
    let text = error.to_string();
    if text.contains("UNIQUE constraint failed") {
        ApiError::conflict("duplicate_record", "The record already exists.")
    } else {
        ApiError::internal(text)
    }
}

fn missing_client_error(error: anyhow::Error) -> ApiError {
    let text = error.to_string();
    if text.contains("不存在") {
        ApiError::not_found(text)
    } else {
        ApiError::internal(text)
    }
}

fn source_error(error: anyhow::Error) -> ApiError {
    let text = error.to_string();
    if text.contains("不存在") {
        ApiError::not_found(text)
    } else if text.contains("UNIQUE constraint failed") {
        ApiError::conflict("duplicate_record", "The record already exists.")
    } else {
        ApiError::bad_request(text)
    }
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::body::Body;
    use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
    use axum::http::{Method, Request, StatusCode};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use crate::collect::auth::{
        NewCollectClient, authenticate, create_client as create_client_record,
    };
    use crate::config::Config;
    use crate::credentials;
    use crate::state::AppState;
    use crate::store::Db;

    const ADMIN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const CLIENTS: &str = "/api/admin/collect/clients";
    const SETTINGS: &str = "/api/admin/collect/settings";

    fn test_state() -> AppState {
        let db = Db::in_memory().unwrap();
        db.set_setting(
            credentials::SETTING_ADMIN_TOKEN_HASH,
            &credentials::hash_token(ADMIN),
        )
        .unwrap();
        let config = Config {
            bind_addr: "127.0.0.1:0".into(),
            database_path: ":memory:".into(),
            push_schedules: vec!["00:00:00".into()],
            newapi_timeout_secs: 5,
            push_max_attempts: 2,
            push_retry_delay_ms: 1,
        };
        AppState::new(config, db).unwrap()
    }

    fn seed_client(db: &Db, slug: &str, name: &str) -> (i64, String) {
        let (client, token) = create_client_record(
            db,
            &NewCollectClient {
                slug: slug.into(),
                name: name.into(),
            },
            1_000,
        )
        .unwrap();
        (client.id, token)
    }

    async fn call(
        app: &Router,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value, String) {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header(AUTHORIZATION, format!("Bearer {ADMIN}"));
        let body = match body {
            Some(value) => {
                builder = builder.header(CONTENT_TYPE, "application/json");
                Body::from(serde_json::to_vec(&value).unwrap())
            }
            None => Body::empty(),
        };
        let response = app
            .clone()
            .oneshot(builder.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let raw = String::from_utf8_lossy(&bytes).into_owned();
        let value = serde_json::from_str(&raw).unwrap_or(Value::Null);
        (status, value, raw)
    }

    async fn agent_status(app: &Router) -> StatusCode {
        let request = Request::builder()
            .method(Method::POST)
            .uri("/api/agent/v1/events")
            .header(CONTENT_TYPE, "text/plain; charset=utf-8")
            .body(Body::from("PROTOCOL 1\nPOLL 0\nEND\n"))
            .unwrap();
        app.clone().oneshot(request).await.unwrap().status()
    }

    fn settings_body(enabled: bool) -> Value {
        json!({
            "enabled": enabled,
            "poll_timeout_ms": 25_000,
            "source_timeout_ms": 5_000,
            "budget_ms": 60_000,
            "max_sources_per_job": 8,
            "job_deadline_secs": 180,
            "offline_after_secs": 180,
            "redeliver_after_secs": 120,
            "result_grace_secs": 60,
        })
    }

    async fn create_client(app: &Router, slug: &str, name: &str) -> (i64, String, Value) {
        let (status, body, _) = call(
            app,
            Method::POST,
            CLIENTS,
            Some(json!({"slug": slug, "name": name})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "create failed: {body}");
        let id = body["data"]["client"]["id"].as_i64().unwrap();
        let token = body["data"]["token"].as_str().unwrap().to_string();
        (id, token, body)
    }

    #[tokio::test]
    async fn create_client_returns_token_once_and_no_hash() {
        let state = test_state();
        let db = state.db.clone();
        let app = crate::api::router(state);

        let (status, body, _) = call(
            &app,
            Method::POST,
            CLIENTS,
            Some(json!({"slug": "cli_a", "name": "A"})),
        )
        .await;

        assert_eq!(status, StatusCode::OK, "{body}");
        let token = body["data"]["token"].as_str().unwrap();
        assert_eq!(token.len(), 64);
        assert_eq!(body["data"]["client"]["slug"], "cli_a");
        assert!(
            body["data"]["notice"]
                .as_str()
                .unwrap()
                .contains("shown once")
        );
        assert!(body["data"]["client"].get("token_hash").is_none());
        assert!(authenticate(&db, token).unwrap().is_some());
    }

    #[tokio::test]
    async fn enable_source_requires_models() {
        let state = test_state();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        db.upsert_collect_sources(client_id, &["a".into()], 2_000)
            .unwrap();
        let app = crate::api::router(state);

        let path = format!("{CLIENTS}/{client_id}/sources/a");
        let (status, body, _) =
            call(&app, Method::PUT, &path, Some(json!({"enabled": true}))).await;

        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let row = db
            .list_collect_sources(client_id)
            .unwrap()
            .into_iter()
            .find(|row| row.source_key == "a")
            .unwrap();
        assert!(!row.enabled);
    }

    #[tokio::test]
    async fn ingest_source_must_keep_prefix() {
        let state = test_state();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        db.upsert_collect_sources(client_id, &["a".into()], 2_000)
            .unwrap();
        let app = crate::api::router(state);

        let path = format!("{CLIENTS}/{client_id}/sources/a");
        let (status, body, _) = call(
            &app,
            Method::PUT,
            &path,
            Some(json!({
                "enabled": true,
                "models": ["m"],
                "ingest_source": "other/a",
            })),
        )
        .await;

        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }

    #[tokio::test]
    async fn source_ingest_outside_slug_prefix_does_not_change_row() {
        let state = test_state();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        db.upsert_collect_sources(client_id, &["a".into()], 2_000)
            .unwrap();
        let app = crate::api::router(state);

        let path = format!("{CLIENTS}/{client_id}/sources/a");
        let (status, _, _) = call(
            &app,
            Method::PUT,
            &path,
            Some(json!({
                "enabled": false,
                "ingest_source": "cli_b/a",
            })),
        )
        .await;

        assert_eq!(status, StatusCode::BAD_REQUEST);
        let row = db
            .list_collect_sources(client_id)
            .unwrap()
            .into_iter()
            .find(|row| row.source_key == "a")
            .unwrap();
        assert_eq!(row.ingest_source, "cli_a/a");
        assert!(!row.enabled);
    }

    #[tokio::test]
    async fn source_enable_with_empty_models_returns_400() {
        let state = test_state();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        db.upsert_collect_sources(client_id, &["a".into()], 2_000)
            .unwrap();
        let app = crate::api::router(state);

        let path = format!("{CLIENTS}/{client_id}/sources/a");
        let (status, body, _) = call(
            &app,
            Method::PUT,
            &path,
            Some(json!({"enabled": true, "models": []})),
        )
        .await;

        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let row = db
            .list_collect_sources(client_id)
            .unwrap()
            .into_iter()
            .find(|row| row.source_key == "a")
            .unwrap();
        assert!(!row.enabled);
    }

    #[tokio::test]
    async fn settings_toggle_enables_agent_endpoints() {
        let state = test_state();
        let app = crate::api::router(state);

        assert_eq!(agent_status(&app).await, StatusCode::NOT_FOUND);

        let (status, body, _) = call(&app, Method::PUT, SETTINGS, Some(settings_body(true))).await;
        assert_eq!(status, StatusCode::OK, "{body}");

        assert_eq!(agent_status(&app).await, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn get_settings_returns_the_documented_defaults() {
        let state = test_state();
        let app = crate::api::router(state);

        let (status, body, _) = call(&app, Method::GET, SETTINGS, None).await;

        assert_eq!(status, StatusCode::OK, "{body}");
        let data = &body["data"];
        assert_eq!(data["enabled"], false);
        assert_eq!(data["poll_timeout_ms"], 25_000);
        assert_eq!(data["source_timeout_ms"], 5_000);
        assert_eq!(data["budget_ms"], 60_000);
        assert_eq!(data["max_sources_per_job"], 8);
        assert_eq!(data["job_deadline_secs"], 180);
        assert_eq!(data["offline_after_secs"], 180);
        assert_eq!(data["redeliver_after_secs"], 120);
        assert_eq!(data["result_grace_secs"], 60);
    }

    #[tokio::test]
    async fn patch_rejects_revoked_and_revoke_endpoint_works() {
        let state = test_state();
        let db = state.db.clone();
        let (client_id, token) = seed_client(&db, "cli_a", "A");
        let app = crate::api::router(state);
        let path = format!("{CLIENTS}/{client_id}");

        let (status, body, _) = call(
            &app,
            Method::PATCH,
            &path,
            Some(json!({"status": "revoked"})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

        let (status, body, _) = call(&app, Method::POST, &format!("{path}/revoke"), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["data"]["status"], "revoked");
        assert!(authenticate(&db, &token).unwrap().is_none());
    }

    #[tokio::test]
    async fn patch_duplicate_name_returns_409() {
        let state = test_state();
        let db = state.db.clone();
        seed_client(&db, "cli_a", "A");
        let (client_b, _) = seed_client(&db, "cli_b", "B");
        let app = crate::api::router(state);

        let (status, body, _) = call(
            &app,
            Method::PATCH,
            &format!("{CLIENTS}/{client_b}"),
            Some(json!({"name": "A"})),
        )
        .await;

        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"]["code"], "duplicate_record");
    }

    #[tokio::test]
    async fn rotate_returns_new_token_and_old_token_stops_working() {
        let state = test_state();
        let db = state.db.clone();
        let (client_id, old_token) = seed_client(&db, "cli_a", "A");
        let app = crate::api::router(state);

        let (status, body, _) = call(
            &app,
            Method::POST,
            &format!("{CLIENTS}/{client_id}/rotate-token"),
            None,
        )
        .await;

        assert_eq!(status, StatusCode::OK, "{body}");
        let new_token = body["data"]["token"].as_str().unwrap();
        assert_ne!(new_token, old_token);
        assert_eq!(new_token.len(), 64);
        assert!(body["data"]["client"].get("token_hash").is_none());
        assert!(authenticate(&db, &old_token).unwrap().is_none());
        assert!(authenticate(&db, new_token).unwrap().is_some());
    }

    #[tokio::test]
    async fn list_clients_json_has_no_token_or_hash() {
        let state = test_state();
        let db = state.db.clone();
        seed_client(&db, "cli_a", "A");
        seed_client(&db, "cli_b", "B");
        let app = crate::api::router(state);

        let (status, body, raw) = call(&app, Method::GET, CLIENTS, None).await;

        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["data"].as_array().unwrap().len(), 2);
        assert!(!raw.contains("token"), "clients leaked a token: {raw}");
    }

    #[tokio::test]
    async fn each_write_adds_exactly_one_event() {
        let state = test_state();
        let db = state.db.clone();
        let app = crate::api::router(state);
        let count = || db.list_collect_events(100).unwrap().len();

        let before = count();
        let (status, _, _) = call(&app, Method::PUT, SETTINGS, Some(settings_body(true))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(count(), before + 1);

        let before = count();
        let (client_id, _, _) = create_client(&app, "cli_a", "A").await;
        assert_eq!(count(), before + 1);

        let before = count();
        let (status, _, _) = call(
            &app,
            Method::PATCH,
            &format!("{CLIENTS}/{client_id}"),
            Some(json!({"poll_interval_secs": 60})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(count(), before + 1);

        db.upsert_collect_sources(client_id, &["a".into()], 3_000)
            .unwrap();
        let before = count();
        let (status, _, _) = call(
            &app,
            Method::PUT,
            &format!("{CLIENTS}/{client_id}/sources/a"),
            Some(json!({"enabled": true, "models": ["m"]})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(count(), before + 1);

        let before = count();
        let (status, _, _) = call(
            &app,
            Method::POST,
            &format!("{CLIENTS}/{client_id}/rotate-token"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(count(), before + 1);

        let before = count();
        let (status, _, _) = call(
            &app,
            Method::POST,
            &format!("{CLIENTS}/{client_id}/revoke"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(count(), before + 1);

        let events = db.list_collect_events(100).unwrap();
        for kind in [
            "settings_updated",
            "client_created",
            "client_updated",
            "source_updated",
            "client_token_rotated",
            "client_revoked",
        ] {
            assert!(
                events.iter().any(|event| event.kind == kind),
                "missing event {kind}"
            );
        }
        assert!(
            events
                .iter()
                .all(|event| event.actor == "admin" && event.severity == "info")
        );
    }
}
