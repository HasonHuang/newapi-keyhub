use std::collections::HashSet;
use std::sync::OnceLock;

use axum::Json;
use axum::body::Bytes;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, Request, State};
use axum::http::header::{
    AUTHORIZATION, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post, put};
use axum::{Router, extract::DefaultBodyLimit};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::assets;
use crate::credentials;
use crate::key_transfer::{self, FileError, TransferFormat};
use crate::model::{ApiKey, IngestOutcome, KeyMode, KeyStatus, PushAttempt, PushRun};
use crate::newapi::{ChannelInfo, NewApiClient, NewApiError};
use crate::push::{self, PushPreview, PushSummary};
use crate::schedule::ScheduleSpec;
use crate::state::AppState;
use crate::store::{
    ApprovalConflict, Db, KeyFilter, MAX_PUSH_HISTORY_DAYS, MAX_PUSH_HISTORY_RUNS,
    PushHistoryRetention, SETTING_NEWAPI_HOST, SETTING_NEWAPI_TOKEN,
};
use crate::validation::{
    ModelInput, validate_ingest, validate_key_update, validate_rule, validate_rule_batch,
};

const SECURITY_POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self'; \
img-src 'self' data:; font-src 'self'; connect-src 'self'; frame-ancestors 'none'; \
base-uri 'none'; form-action 'self'";

pub fn router(state: AppState) -> Router {
    let base_path = state.config.base_path.clone();
    let console = console_router(state.clone());

    if base_path.is_empty() {
        return console.with_state(state);
    }

    // Serve the console under the configured prefix. A request without the
    // trailing slash cannot resolve relative asset and API paths. Redirect it.
    // Nest at `<prefix>/` so the nested `/` route also needs the trailing slash.
    let nested_path = format!("{base_path}/");
    Router::new()
        .route("/", get(redirect_to_prefix))
        .nest(&nested_path, console)
        .fallback(not_found)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            redirect_bare_prefix,
        ))
        .layer(middleware::from_fn(security_headers))
        .with_state(state)
}

/// Redirect to the prefix with a trailing slash.
///
/// The console uses relative URLs. A page without the trailing slash makes
/// the browser resolve `static/...` from the domain root. Keep the slash to
/// make the paths correct. Use `no-cache` so a later prefix change does not
/// leave clients on a cached redirect.
fn redirect_to_slash(base_path: &str) -> Response {
    let mut response = Redirect::permanent(&format!("{base_path}/")).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

async fn redirect_to_prefix(State(state): State<AppState>) -> Response {
    redirect_to_slash(&state.config.base_path)
}

async fn redirect_bare_prefix(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    if request.uri().path() == state.config.base_path {
        return redirect_to_slash(&state.config.base_path);
    }
    next.run(request).await
}

fn console_router(state: AppState) -> Router<AppState> {
    let key_transfer_routes = Router::new()
        .route("/keys/export", get(export_keys))
        .route("/keys/import/preview", post(preview_key_import))
        .route("/keys/import", post(import_keys))
        .layer(DefaultBodyLimit::max(
            key_transfer::IMPORT_REQUEST_BODY_LIMIT,
        ));
    let admin = Router::new()
        .route("/me", get(me))
        .route("/stats", get(stats))
        .route("/keys", get(list_keys).post(create_key))
        .route("/keys/{id}", put(update_key))
        .route("/keys/{id}/invalidate", post(invalidate_key))
        .merge(key_transfer_routes)
        .route("/rules", get(list_rules).post(create_rule))
        .route("/rules/batch", post(create_rules))
        .route("/rules/{id}/batch", put(update_rules))
        .route("/rules/{id}", put(update_rule).delete(delete_rule))
        .route("/newapi/channels", get(list_channels))
        .route("/newapi/test", post(test_newapi_connection))
        .route("/settings", get(get_settings).put(put_settings))
        .route("/admin-token", post(change_admin_token))
        .route("/ingest-token/rotate", post(rotate_ingest_token))
        .route("/schedules", get(get_schedules).put(put_schedules))
        .route("/runs", get(list_runs))
        .route("/runs/{id}", get(get_run))
        .route("/runs/prune", post(prune_runs))
        .route("/push/preview", get(push_preview))
        .route("/push", post(trigger_push))
        .route("/channels/authorizations", get(list_authorizations))
        .route(
            "/channels/{id}/approval",
            put(approve_channel).delete(revoke_approval),
        )
        .merge(crate::collect::admin::admin_router(state.clone()))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_admin));

    let ingest = Router::new()
        .route("/api/v1/keys", post(ingest_key))
        .route("/api/keys", post(ingest_key))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_ingest,
        ));

    let agent = crate::collect::api::agent_router(state.clone());

    Router::new()
        .route("/", get(index))
        .route("/static/style.css", get(style))
        .route("/static/app.js", get(app_js))
        .route("/static/collect.js", get(collect_js))
        .route("/static/favicon.svg", get(favicon))
        .route("/favicon.ico", get(favicon))
        .route("/healthz", get(health))
        .nest("/api/admin", admin)
        .merge(ingest)
        .nest("/api/agent/v1", agent)
        .fallback(not_found)
        .layer(DefaultBodyLimit::max(64 * 1024))
        .layer(middleware::from_fn(security_headers))
}

/* ---------- Envelopes and errors ---------- */

#[derive(Serialize)]
pub(crate) struct SuccessEnvelope<T> {
    ok: bool,
    data: T,
}

pub(crate) fn ok<T: Serialize>(data: T) -> Json<SuccessEnvelope<T>> {
    Json(SuccessEnvelope { ok: true, data })
}

#[derive(Serialize)]
struct ErrorEnvelope {
    ok: bool,
    error: ErrorInfo,
}

#[derive(Serialize)]
struct ErrorInfo {
    code: &'static str,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    field: Option<&'static str>,
}

#[derive(Debug, Clone)]
pub(crate) struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
    field: Option<&'static str>,
}

impl ApiError {
    pub(crate) fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            field: None,
        }
    }

    pub(crate) fn with_field(mut self, field: &'static str) -> Self {
        self.field = Some(field);
        self
    }

    pub(crate) fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "bad_request", message)
    }

    pub(crate) fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "unauthorized", message)
    }

    pub(crate) fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", message)
    }

    pub(crate) fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, code, message)
    }

    fn service_unavailable(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "service_unavailable",
            message,
        )
    }

    fn bad_gateway(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_GATEWAY, "newapi_error", message)
    }

    pub(crate) fn internal(error: impl std::fmt::Display) -> Self {
        tracing::error!(%error, "request failed");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "Internal server error",
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = ErrorEnvelope {
            ok: false,
            error: ErrorInfo {
                code: self.code,
                message: self.message,
                field: self.field,
            },
        };
        (self.status, Json(body)).into_response()
    }
}

pub(crate) type ApiResult<T> = Result<Json<SuccessEnvelope<T>>, ApiError>;

fn json_body<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, ApiError> {
    body.map(|Json(value)| value)
        .map_err(|rejection| ApiError::bad_request(rejection.body_text()))
}

fn parse_bytes<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, ApiError> {
    serde_json::from_slice(bytes).map_err(|error| ApiError::bad_request(error.to_string()))
}

fn store_error(error: anyhow::Error) -> ApiError {
    let text = error.to_string();
    if text.contains("UNIQUE constraint failed") {
        ApiError::conflict("duplicate_record", "The record already exists.")
    } else {
        ApiError::internal(text)
    }
}

/* ---------- Auth ---------- */

pub(crate) fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(AUTHORIZATION)?.to_str().ok()?.trim();
    let (scheme, token) = raw.split_once(' ')?;
    if scheme.eq_ignore_ascii_case("bearer") && !token.trim().is_empty() {
        Some(token.trim().to_string())
    } else {
        None
    }
}

async fn require_admin(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let stored = match state.db.get_setting(credentials::SETTING_ADMIN_TOKEN_HASH) {
        Ok(value) => value,
        Err(error) => return ApiError::internal(error).into_response(),
    };
    if credentials::verify_admin_token(
        bearer_token(request.headers()).as_deref(),
        stored.as_deref(),
    ) {
        return next.run(request).await;
    }
    let mut response =
        ApiError::unauthorized("A valid admin bearer token is required.").into_response();
    response.headers_mut().insert(
        axum::http::header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Bearer"),
    );
    response
}

async fn require_ingest(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let stored = match state.db.get_setting(credentials::SETTING_INGEST_TOKEN) {
        Ok(value) => value,
        Err(error) => return ApiError::internal(error).into_response(),
    };
    if credentials::verify_token(
        bearer_token(request.headers()).as_deref(),
        stored.as_deref().unwrap_or_default(),
    ) {
        return next.run(request).await;
    }
    let mut response =
        ApiError::unauthorized("A valid ingest bearer token is required.").into_response();
    response.headers_mut().insert(
        axum::http::header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Bearer"),
    );
    response
}

/* ---------- Static and health ---------- */

/// Render the console page with the crate version.
///
/// The version comes from `Cargo.toml`. This function replaces the
/// `__APP_VERSION__` placeholder one time and caches the result.
fn index_html() -> &'static str {
    static HTML: OnceLock<String> = OnceLock::new();
    HTML.get_or_init(|| assets::INDEX_HTML.replace("__APP_VERSION__", env!("CARGO_PKG_VERSION")))
}

async fn index() -> Response {
    asset_response("text/html; charset=utf-8", index_html())
}

async fn style() -> Response {
    asset_response("text/css; charset=utf-8", assets::STYLE_CSS)
}

async fn app_js() -> Response {
    asset_response("text/javascript; charset=utf-8", assets::APP_JS)
}

async fn collect_js() -> Response {
    asset_response("text/javascript; charset=utf-8", assets::COLLECT_JS)
}

async fn favicon() -> Response {
    asset_response("image/svg+xml", assets::FAVICON_SVG)
}

fn asset_response(content_type: &'static str, body: &'static str) -> Response {
    let mut response = body.into_response();
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

async fn health(State(state): State<AppState>) -> ApiResult<serde_json::Value> {
    state.db.count_active_keys().map_err(ApiError::internal)?;
    Ok(ok(json!({
        "status": "ok",
        "version": state.version,
        "uptime_secs": state.uptime_secs(),
    })))
}

async fn not_found() -> ApiError {
    ApiError::not_found("Route not found.")
}

/* ---------- Ingest ---------- */

#[derive(Debug, Deserialize)]
struct IngestRequest {
    #[serde(alias = "api_key")]
    key: String,
    subscription: String,
    #[serde(default)]
    model: Option<ModelInput>,
}

async fn ingest_key(
    State(state): State<AppState>,
    body: Result<Json<IngestRequest>, JsonRejection>,
) -> ApiResult<IngestOutcome> {
    let request = json_body(body)?;
    ingest_impl(&state.db, request).map(ok)
}

fn ingest_impl(db: &Db, request: IngestRequest) -> Result<IngestOutcome, ApiError> {
    let models = request.model.map(ModelInput::into_vec).unwrap_or_default();
    let input = validate_ingest(&request.key, &request.subscription, models)
        .map_err(|error| ApiError::bad_request(error.message.clone()).with_field(error.field))?;
    let outcome = db.ingest_key(input, crate::now_ms()).map_err(store_error)?;
    tracing::info!(
        subscription = %outcome.record.subscription,
        models = ?outcome.record.models,
        refreshed = outcome.refreshed,
        replaced = outcome.replaced.is_some(),
        "key reported"
    );
    Ok(outcome)
}

async fn create_key(
    State(state): State<AppState>,
    body: Result<Json<IngestRequest>, JsonRejection>,
) -> ApiResult<IngestOutcome> {
    let request = json_body(body)?;
    ingest_impl(&state.db, request).map(ok)
}

/* ---------- Admin reads ---------- */

async fn me(State(state): State<AppState>) -> ApiResult<serde_json::Value> {
    Ok(ok(json!({
        "version": state.version,
        "timezone": state.timezone(),
        "uptime_secs": state.uptime_secs(),
    })))
}

#[derive(Debug, Deserialize, Default)]
struct KeysQuery {
    status: Option<String>,
    q: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

async fn list_keys(
    State(state): State<AppState>,
    Query(query): Query<KeysQuery>,
) -> ApiResult<serde_json::Value> {
    let status = key_status_filter(query.status.as_deref())?;
    let limit = query.limit.unwrap_or(50).clamp(1, 500);
    let offset = query.offset.unwrap_or(0).max(0);
    let (items, total) = state
        .db
        .list_keys(&KeyFilter {
            status,
            query: query.q,
            limit,
            offset,
        })
        .map_err(ApiError::internal)?;
    Ok(ok(json!({
        "items": items,
        "total": total,
        "limit": limit,
        "offset": offset,
    })))
}

fn key_status_filter(raw: Option<&str>) -> Result<Option<KeyStatus>, ApiError> {
    match raw.unwrap_or("active") {
        "active" => Ok(Some(KeyStatus::Active)),
        "invalidated" => Ok(Some(KeyStatus::Invalidated)),
        "all" => Ok(None),
        other => Err(ApiError::bad_request(format!(
            "Unknown status {other:?}. Use active, invalidated, or all."
        ))
        .with_field("status")),
    }
}

#[derive(Debug, Deserialize)]
struct KeyExportQuery {
    format: Option<String>,
    status: Option<String>,
    q: Option<String>,
}

fn transfer_format(value: Option<&str>) -> Result<TransferFormat, ApiError> {
    value.and_then(TransferFormat::parse).ok_or_else(|| {
        ApiError::bad_request("Unknown format. Use csv or json.").with_field("format")
    })
}

fn transfer_file_error(error: FileError) -> ApiError {
    let status = if error.too_large {
        StatusCode::PAYLOAD_TOO_LARGE
    } else {
        StatusCode::BAD_REQUEST
    };
    ApiError::new(status, error.code, error.message)
}

async fn export_keys(
    State(state): State<AppState>,
    Query(query): Query<KeyExportQuery>,
) -> Result<Response, ApiError> {
    let format = transfer_format(query.format.as_deref())?;
    let filter = KeyFilter {
        status: key_status_filter(query.status.as_deref())?,
        query: query.q,
        limit: 0,
        offset: 0,
    };
    let keys = state.db.export_keys(&filter).map_err(ApiError::internal)?;
    let exported_at_ms = crate::now_ms();
    let (body, content_type) = match format {
        TransferFormat::Csv => (
            key_transfer::encode_csv(&keys).map_err(ApiError::internal)?,
            "text/csv; charset=utf-8",
        ),
        TransferFormat::Json => (
            key_transfer::encode_json(&keys, exported_at_ms)
                .map_err(ApiError::internal)?
                .into_bytes(),
            "application/json; charset=utf-8",
        ),
    };

    let timestamp = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(exported_at_ms)
        .map(|time| time.format("%Y%m%d-%H%M%S").to_string())
        .unwrap_or_else(|| "export".to_string());
    let filename = format!("newapi-keyhub-keys-{timestamp}.{}", format.extension());
    let disposition = format!("attachment; filename=\"{filename}\"");
    let mut response = body.into_response();
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        CONTENT_DISPOSITION,
        HeaderValue::from_str(&disposition).map_err(ApiError::internal)?,
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    Ok(response)
}

#[derive(Debug, Deserialize)]
struct KeyImportPreviewRequest {
    format: String,
    content: String,
}

#[derive(Debug, Deserialize)]
struct KeyImportApplyRequest {
    format: String,
    content: String,
    conflict: String,
}

async fn preview_key_import(
    State(state): State<AppState>,
    body: Result<Json<KeyImportPreviewRequest>, JsonRejection>,
) -> ApiResult<key_transfer::PreviewResponse> {
    let request = json_body(body)?;
    let format = transfer_format(Some(&request.format))?;
    let parsed =
        key_transfer::parse_import_file(format, &request.content).map_err(transfer_file_error)?;
    let active = state.db.active_keys().map_err(ApiError::internal)?;
    Ok(ok(key_transfer::preview_import(&parsed, &active)))
}

async fn import_keys(
    State(state): State<AppState>,
    body: Result<Json<KeyImportApplyRequest>, JsonRejection>,
) -> ApiResult<key_transfer::ImportResult> {
    let request = json_body(body)?;
    let format = transfer_format(Some(&request.format))?;
    let replace_conflicts = match request.conflict.as_str() {
        "skip" => false,
        "replace" => true,
        _ => {
            return Err(
                ApiError::bad_request("conflict must be skip or replace.").with_field("conflict")
            );
        }
    };
    let parsed =
        key_transfer::parse_import_file(format, &request.content).map_err(transfer_file_error)?;
    let inputs: Vec<_> = parsed
        .rows
        .iter()
        .filter_map(|row| match &row.outcome {
            key_transfer::RowOutcome::Valid {
                input,
                invalidated: false,
            } => Some(input),
            _ => None,
        })
        .collect();
    let kinds = if inputs.is_empty() {
        Vec::new()
    } else {
        state
            .db
            .import_keys(&inputs, replace_conflicts, crate::now_ms())
            .map_err(ApiError::internal)?
    };
    let result = key_transfer::import_result(&parsed, &kinds);
    tracing::info!(
        total = result.total_rows,
        new = result.counts.new,
        update = result.counts.update,
        replaced = result.counts.replaced,
        unchanged = result.counts.unchanged,
        skipped = result.counts.skipped_conflict + result.counts.skipped_invalidated,
        invalid = result.counts.invalid,
        "keys imported"
    );
    Ok(ok(result))
}

async fn invalidate_key(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> ApiResult<serde_json::Value> {
    let changed = state
        .db
        .invalidate_key(id, crate::now_ms())
        .map_err(ApiError::internal)?;
    if changed {
        return Ok(ok(json!({"invalidated": true, "id": id})));
    }
    match state.db.get_key(id).map_err(ApiError::internal)? {
        Some(_) => Err(ApiError::conflict(
            "key_not_active",
            "This key is already invalidated.",
        )),
        None => Err(ApiError::not_found("Key not found.")),
    }
}

#[derive(Debug, Deserialize)]
struct KeyUpdateRequest {
    key: String,
}

async fn update_key(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    body: Result<Json<KeyUpdateRequest>, JsonRejection>,
) -> ApiResult<ApiKey> {
    let request = json_body(body)?;
    let key = validate_key_update(&request.key)
        .map_err(|error| ApiError::bad_request(error.message.clone()).with_field(error.field))?;

    match state.db.update_key(id, &key).map_err(ApiError::internal)? {
        Some(record) => Ok(ok(record)),
        None => match state.db.get_key(id).map_err(ApiError::internal)? {
            Some(_) => Err(ApiError::conflict(
                "key_not_active",
                "This key is already invalidated.",
            )),
            None => Err(ApiError::not_found("Key not found.")),
        },
    }
}

async fn list_rules(State(state): State<AppState>) -> ApiResult<serde_json::Value> {
    let items = state.db.list_rules(false).map_err(ApiError::internal)?;
    Ok(ok(json!({"items": items})))
}

#[derive(Debug, Serialize)]
struct ChannelView {
    id: i64,
    name: String,
    is_multi_key: Option<bool>,
    multi_key_size: Option<i64>,
    multi_key_mode: Option<String>,
    disabled_key_count: Option<i64>,
}

impl ChannelView {
    fn from_channel(channel: ChannelInfo) -> Self {
        let is_multi_key = channel.multi_key_state();
        let disabled_key_count = channel.disabled_key_count();
        let multi_key_size = channel
            .channel_info
            .as_ref()
            .and_then(|info| info.multi_key_size);
        let multi_key_mode = channel
            .channel_info
            .as_ref()
            .and_then(|info| info.multi_key_mode.clone());
        Self {
            id: channel.id,
            name: channel.name,
            is_multi_key,
            multi_key_size,
            multi_key_mode,
            disabled_key_count,
        }
    }
}

async fn list_channels(State(state): State<AppState>) -> ApiResult<serde_json::Value> {
    let client = state.newapi_client().map_err(newapi_error)?;
    let channels = client.list_channels().await.map_err(newapi_error)?;
    let items: Vec<ChannelView> = channels
        .into_iter()
        .map(ChannelView::from_channel)
        .collect();
    Ok(ok(json!({"items": items})))
}

#[derive(Debug, Deserialize)]
struct NewApiTestRequest {
    #[serde(default)]
    newapi_host: Option<String>,
    #[serde(default)]
    newapi_token: Option<String>,
}

async fn test_newapi_connection(
    State(state): State<AppState>,
    body: Result<Json<NewApiTestRequest>, JsonRejection>,
) -> ApiResult<serde_json::Value> {
    let request = json_body(body)?;
    let host = match request.newapi_host.as_deref() {
        Some(raw) => normalize_newapi_host(raw)?,
        None => state.newapi_host().trim().trim_end_matches('/').to_string(),
    };
    if host.is_empty() {
        return Err(ApiError::bad_request("NewAPI host is required.").with_field("newapi_host"));
    }
    let token = match request
        .newapi_token
        .as_deref()
        .map(clean_newapi_token)
        .transpose()?
        .filter(|token| !token.is_empty())
    {
        Some(token) => token,
        None => state
            .db
            .get_setting(SETTING_NEWAPI_TOKEN)
            .map_err(ApiError::internal)?
            .unwrap_or_default(),
    };
    if token.trim().is_empty() {
        return Err(ApiError::bad_request("NewAPI token is required.").with_field("newapi_token"));
    }
    let client =
        NewApiClient::new(&host, &token, state.config.newapi_timeout_secs).map_err(newapi_error)?;
    let channels = client.list_channels().await.map_err(newapi_error)?;
    Ok(ok(json!({
        "connected": true,
        "channel_count": channels.len(),
    })))
}

fn newapi_error(error: NewApiError) -> ApiError {
    match &error {
        NewApiError::NotConfigured => ApiError::service_unavailable("NewAPI is not configured."),
        NewApiError::Configuration(_) => ApiError::internal(error.to_string()),
        NewApiError::EmptyKeys | NewApiError::InvalidKeys(_) => {
            ApiError::bad_request(error.to_string())
        }
        NewApiError::Network(_) | NewApiError::Http { .. } | NewApiError::InvalidResponse(_) => {
            ApiError::bad_gateway(error.to_string())
        }
        NewApiError::Rejected(message) => ApiError::bad_gateway(message.clone()),
    }
}

/* ---------- Settings ---------- */

#[derive(Debug, Serialize)]
struct SettingsView {
    newapi_host: String,
    newapi_token_set: bool,
    newapi_configured: bool,
    ingest_token: String,
    push_history_retention: PushHistoryRetention,
}

fn settings_view(state: &AppState) -> Result<SettingsView, ApiError> {
    let host = state
        .db
        .get_setting(SETTING_NEWAPI_HOST)
        .map_err(ApiError::internal)?
        .unwrap_or_default();
    let token = state
        .db
        .get_setting(SETTING_NEWAPI_TOKEN)
        .map_err(ApiError::internal)?
        .unwrap_or_default();
    let ingest_token = credentials::ingest_token(&state.db)
        .map_err(ApiError::internal)?
        .unwrap_or_default();
    let push_history_retention = state
        .db
        .push_history_retention()
        .map_err(ApiError::internal)?;
    let token = token.trim().to_string();
    Ok(SettingsView {
        newapi_configured: !host.trim().is_empty() && !token.is_empty(),
        newapi_host: host,
        newapi_token_set: !token.is_empty(),
        ingest_token,
        push_history_retention,
    })
}

async fn get_settings(State(state): State<AppState>) -> ApiResult<SettingsView> {
    settings_view(&state).map(ok)
}

#[derive(Debug, Deserialize)]
struct SettingsRequest {
    #[serde(default)]
    newapi_host: Option<String>,
    #[serde(default)]
    newapi_token: Option<String>,
    #[serde(default)]
    clear_newapi_token: bool,
    #[serde(default)]
    push_history_retention: Option<PushHistoryRetentionInput>,
}

#[derive(Debug, Deserialize)]
struct PushHistoryRetentionInput {
    days: i64,
    max_runs: i64,
}

fn validate_push_history_retention(
    input: PushHistoryRetentionInput,
) -> Result<PushHistoryRetention, ApiError> {
    if input.days < 0 || input.days > i64::from(MAX_PUSH_HISTORY_DAYS) {
        return Err(ApiError::bad_request(format!(
            "Retention days must be between 0 and {MAX_PUSH_HISTORY_DAYS}."
        ))
        .with_field("push_history_retention"));
    }
    if input.max_runs < 0 || input.max_runs > i64::from(MAX_PUSH_HISTORY_RUNS) {
        return Err(ApiError::bad_request(format!(
            "Retention run count must be between 0 and {MAX_PUSH_HISTORY_RUNS}."
        ))
        .with_field("push_history_retention"));
    }
    Ok(PushHistoryRetention {
        days: input.days as u32,
        max_runs: input.max_runs as u32,
    })
}

async fn put_settings(
    State(state): State<AppState>,
    body: Result<Json<SettingsRequest>, JsonRejection>,
) -> ApiResult<SettingsView> {
    let request = json_body(body)?;
    let retention = request
        .push_history_retention
        .map(validate_push_history_retention)
        .transpose()?;
    if request.clear_newapi_token
        && request
            .newapi_token
            .as_deref()
            .is_some_and(|token| !token.trim().is_empty())
    {
        return Err(
            ApiError::bad_request("Cannot set and clear the NewAPI token in one request.")
                .with_field("newapi_token"),
        );
    }
    let old_host = state
        .db
        .get_setting(SETTING_NEWAPI_HOST)
        .map_err(ApiError::internal)?
        .unwrap_or_default();

    let host = request
        .newapi_host
        .as_deref()
        .map(normalize_newapi_host)
        .transpose()?;
    let token = if request.clear_newapi_token {
        None
    } else {
        request
            .newapi_token
            .as_deref()
            .map(clean_newapi_token)
            .transpose()?
            .filter(|token| !token.is_empty())
    };
    let host_changed = host
        .as_deref()
        .is_some_and(|host| host != old_host.trim_end_matches('/'));
    let scoped = state
        .db
        .update_newapi_settings(
            host.as_deref().filter(|_| host_changed),
            token.as_deref(),
            request.clear_newapi_token,
            host_changed,
        )
        .map_err(ApiError::internal)?;
    if host_changed {
        tracing::info!(
            host_changed = true,
            approvals_scoped = scoped,
            "NewAPI host updated"
        );
    }

    if let Some(retention) = retention {
        state
            .db
            .set_push_history_retention(retention)
            .map_err(ApiError::internal)?;
    }

    settings_view(&state).map(ok)
}

fn normalize_newapi_host(raw: &str) -> Result<String, ApiError> {
    let host = raw.trim().trim_end_matches('/');
    if host.is_empty() {
        return Ok(String::new());
    }
    if host.chars().count() > 2048
        || host.chars().any(char::is_control)
        || host.chars().any(char::is_whitespace)
    {
        return Err(
            ApiError::bad_request("NewAPI host contains invalid characters.")
                .with_field("newapi_host"),
        );
    }
    if !host.starts_with("http://") && !host.starts_with("https://") {
        return Err(
            ApiError::bad_request("NewAPI host must start with http:// or https://.")
                .with_field("newapi_host"),
        );
    }
    let parsed = reqwest::Url::parse(host).map_err(|_| {
        ApiError::bad_request("NewAPI host is not a valid URL.").with_field("newapi_host")
    })?;
    if parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(ApiError::bad_request(
            "NewAPI host must not contain credentials, query, or fragment.",
        )
        .with_field("newapi_host"));
    }
    Ok(host.to_string())
}

fn clean_newapi_token(raw: &str) -> Result<String, ApiError> {
    let token = raw.trim();
    if token.is_empty() {
        return Ok(String::new());
    }
    if token.chars().count() > 4096
        || token.chars().any(char::is_control)
        || token.chars().any(char::is_whitespace)
    {
        return Err(
            ApiError::bad_request("NewAPI token contains invalid characters.")
                .with_field("newapi_token"),
        );
    }
    Ok(token.to_string())
}

#[derive(Debug, Deserialize)]
struct AdminTokenRequest {
    new_token: String,
}

async fn change_admin_token(
    State(state): State<AppState>,
    body: Result<Json<AdminTokenRequest>, JsonRejection>,
) -> ApiResult<serde_json::Value> {
    let request = json_body(body)?;
    let cleanup = credentials::set_admin_token(&state.db, &request.new_token)
        .map_err(|error| ApiError::bad_request(error.to_string()).with_field("new_token"))?;
    tracing::info!("admin token changed");
    Ok(ok(json!({
        "changed": true,
        "credentials_file_removed": !cleanup.removed.is_empty(),
        "credentials_file_errors": cleanup.errors,
    })))
}

async fn rotate_ingest_token(State(state): State<AppState>) -> ApiResult<serde_json::Value> {
    let token = credentials::rotate_ingest_token(&state.db).map_err(ApiError::internal)?;
    tracing::info!("ingest token rotated");
    Ok(ok(json!({"ingest_token": token})))
}

/* ---------- Rules ---------- */

#[derive(Debug, Deserialize)]
struct RuleRequest {
    subscription: String,
    model: String,
    channel_id: i64,
    #[serde(default = "default_true")]
    enabled: bool,
    key_mode: KeyMode,
}

fn default_true() -> bool {
    true
}

async fn create_rule(
    State(state): State<AppState>,
    body: Result<Json<RuleRequest>, JsonRejection>,
) -> ApiResult<crate::model::ChannelRule> {
    let request = json_body(body)?;
    let input = validate_rule(
        &request.subscription,
        &request.model,
        request.channel_id,
        request.enabled,
        request.key_mode,
    )
    .map_err(|error| ApiError::bad_request(error.message.clone()).with_field(error.field))?;
    let rule = state
        .db
        .create_rule(input, crate::now_ms())
        .map_err(store_error)?;
    Ok(ok(rule))
}

#[derive(Debug, Deserialize)]
struct RuleBatchRequest {
    subscription: String,
    models: Vec<String>,
    channel_id: i64,
    #[serde(default = "default_true")]
    enabled: bool,
    key_mode: KeyMode,
}

async fn create_rules(
    State(state): State<AppState>,
    body: Result<Json<RuleBatchRequest>, JsonRejection>,
) -> ApiResult<serde_json::Value> {
    let request = json_body(body)?;
    let input = validate_rule_batch(
        &request.subscription,
        request.models,
        request.channel_id,
        request.enabled,
        request.key_mode,
    )
    .map_err(|error| ApiError::bad_request(error.message.clone()).with_field(error.field))?;
    let outcome = state
        .db
        .create_rules(input, crate::now_ms())
        .map_err(store_error)?;
    let skipped: Vec<serde_json::Value> = outcome
        .skipped_models
        .into_iter()
        .map(|model| json!({"model": model, "reason": "exists"}))
        .collect();
    Ok(ok(json!({"items": outcome.items, "skipped": skipped})))
}

async fn update_rules(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    body: Result<Json<RuleBatchRequest>, JsonRejection>,
) -> ApiResult<serde_json::Value> {
    let request = json_body(body)?;
    let input = validate_rule_batch(
        &request.subscription,
        request.models,
        request.channel_id,
        request.enabled,
        request.key_mode,
    )
    .map_err(|error| ApiError::bad_request(error.message.clone()).with_field(error.field))?;
    let Some(outcome) = state
        .db
        .update_rules(id, input, crate::now_ms())
        .map_err(store_error)?
    else {
        return Err(ApiError::not_found("Rule not found."));
    };
    if let Some(model) = outcome.conflict_model {
        return Err(ApiError::conflict(
            "duplicate_record",
            format!(
                "A rule with model \"{model}\" already exists for this subscription and channel."
            ),
        )
        .with_field("models"));
    }
    let skipped: Vec<serde_json::Value> = outcome
        .skipped_models
        .into_iter()
        .map(|model| json!({"model": model, "reason": "exists"}))
        .collect();
    Ok(ok(json!({
        "item": outcome.updated,
        "items": outcome.created,
        "skipped": skipped,
    })))
}

async fn update_rule(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    body: Result<Json<RuleRequest>, JsonRejection>,
) -> ApiResult<crate::model::ChannelRule> {
    let request = json_body(body)?;
    let input = validate_rule(
        &request.subscription,
        &request.model,
        request.channel_id,
        request.enabled,
        request.key_mode,
    )
    .map_err(|error| ApiError::bad_request(error.message.clone()).with_field(error.field))?;
    match state
        .db
        .update_rule(id, input, crate::now_ms())
        .map_err(store_error)?
    {
        Some(rule) => Ok(ok(rule)),
        None => Err(ApiError::not_found("Rule not found.")),
    }
}

async fn delete_rule(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> ApiResult<serde_json::Value> {
    let deleted = state.db.delete_rule(id).map_err(ApiError::internal)?;
    if deleted {
        Ok(ok(json!({"deleted": true, "id": id})))
    } else {
        Err(ApiError::not_found("Rule not found."))
    }
}

/* ---------- Schedules ---------- */

#[derive(Debug, Clone, Serialize)]
struct ScheduleInfo {
    expression: String,
    valid: bool,
    error: Option<String>,
    next_run_ms: Option<i64>,
}

fn inspect_schedules(expressions: &[String]) -> Vec<ScheduleInfo> {
    let now = chrono::Local::now();
    expressions
        .iter()
        .map(|expression| match ScheduleSpec::parse(expression) {
            Ok(spec) => ScheduleInfo {
                expression: expression.clone(),
                valid: true,
                error: None,
                next_run_ms: spec.next_after(&now).map(|next| next.timestamp_millis()),
            },
            Err(error) => ScheduleInfo {
                expression: expression.clone(),
                valid: false,
                error: Some(error.to_string()),
                next_run_ms: None,
            },
        })
        .collect()
}

async fn get_schedules(State(state): State<AppState>) -> ApiResult<serde_json::Value> {
    let schedules = state
        .db
        .schedules()
        .map_err(ApiError::internal)?
        .unwrap_or_default();
    let items = inspect_schedules(&schedules);
    Ok(ok(json!({
        "items": items,
        "timezone": state.timezone(),
        "schedules": schedules,
    })))
}

#[derive(Debug, Deserialize)]
struct SchedulesRequest {
    schedules: Vec<String>,
}

async fn put_schedules(
    State(state): State<AppState>,
    body: Result<Json<SchedulesRequest>, JsonRejection>,
) -> ApiResult<serde_json::Value> {
    let request = json_body(body)?;
    if request.schedules.len() > 50 {
        return Err(
            ApiError::bad_request("At most 50 schedule entries are allowed.")
                .with_field("schedules"),
        );
    }
    let mut schedules = Vec::new();
    let mut seen = HashSet::new();
    for raw in &request.schedules {
        let expression = raw.trim();
        if expression.is_empty() {
            return Err(ApiError::bad_request("Schedule entries must not be empty.")
                .with_field("schedules"));
        }
        if let Err(error) = ScheduleSpec::parse(expression) {
            return Err(
                ApiError::bad_request(format!("Invalid schedule {expression:?}: {error}"))
                    .with_field("schedules"),
            );
        }
        if seen.insert(expression.to_string()) {
            schedules.push(expression.to_string());
        }
    }
    state
        .db
        .set_schedules(&schedules)
        .map_err(ApiError::internal)?;
    let items = inspect_schedules(&schedules);
    Ok(ok(json!({
        "items": items,
        "timezone": state.timezone(),
        "schedules": schedules,
    })))
}

/* ---------- Push runs ---------- */

#[derive(Debug, Deserialize, Default)]
struct PageQuery {
    limit: Option<i64>,
    offset: Option<i64>,
}

async fn list_runs(
    State(state): State<AppState>,
    Query(query): Query<PageQuery>,
) -> ApiResult<serde_json::Value> {
    let limit = query.limit.unwrap_or(20).clamp(1, 200);
    let offset = query.offset.unwrap_or(0).max(0);
    let (items, total) = state
        .db
        .list_push_runs(limit, offset)
        .map_err(ApiError::internal)?;
    Ok(ok(
        json!({"items": items, "total": total, "limit": limit, "offset": offset}),
    ))
}

async fn get_run(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> ApiResult<serde_json::Value> {
    let run: PushRun = state
        .db
        .get_push_run(id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("Push run not found."))?;
    let attempts: Vec<PushAttempt> = state
        .db
        .list_push_attempts(id)
        .map_err(ApiError::internal)?;
    Ok(ok(json!({"run": run, "attempts": attempts})))
}

async fn prune_runs(State(state): State<AppState>) -> ApiResult<serde_json::Value> {
    match crate::maintenance::prune_now(&state).await {
        Ok(Some(report)) => Ok(ok(json!({
            "runs_deleted": report.runs_deleted,
            "attempts_deleted": report.attempts_deleted,
            "vacuumed": report.vacuumed,
        }))),
        Ok(None) => Err(ApiError::conflict(
            "push_running",
            "A push is running. Try again after it finishes.",
        )),
        Err(error) => Err(ApiError::internal(error)),
    }
}

async fn push_preview(State(state): State<AppState>) -> ApiResult<PushPreview> {
    let preview = push::preview(&state.db).map_err(ApiError::internal)?;
    Ok(ok(preview))
}

#[derive(Debug, Deserialize, Default)]
struct PushRequest {
    #[serde(default)]
    confirm_channels: Option<Vec<i64>>,
}

async fn trigger_push(State(state): State<AppState>, body: Bytes) -> ApiResult<PushSummary> {
    let request: PushRequest = if body.is_empty() {
        PushRequest::default()
    } else {
        parse_bytes(&body)?
    };
    if request
        .confirm_channels
        .as_deref()
        .is_some_and(|channels| !channels.is_empty())
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "confirm_channels_removed",
            "confirm_channels 已移除，请先通过渠道授权接口授权。",
        ));
    }
    run_manual_push(&state).await
}

/// Run one manual push and return its response body.
pub(crate) async fn run_manual_push(state: &AppState) -> ApiResult<PushSummary> {
    run_manual_push_summary(state).await.map(ok)
}

/// Run one manual push and return its summary.
///
/// The caller must validate the request. This function uses the push lock and
/// the manual trigger.
pub(crate) async fn run_manual_push_summary(state: &AppState) -> Result<PushSummary, ApiError> {
    let client = state.newapi_client().map_err(newapi_error)?;
    let guard =
        state.push_lock.clone().try_lock_owned().map_err(|_| {
            ApiError::conflict("push_in_progress", "Another push is already running.")
        })?;
    let db = state.db.clone();
    let max_attempts = state.config.push_max_attempts;
    let retry_delay_ms = state.config.push_retry_delay_ms;
    let task = tokio::spawn(async move {
        let _guard = guard;
        let options = push::PushOptions {
            trigger: crate::model::Trigger::Manual,
            schedule: None,
            max_attempts,
            retry_delay_ms,
        };
        push::run(&db, &client, &options).await
    });
    match task.await {
        Ok(Ok(summary)) => Ok(summary),
        Ok(Err(error)) => Err(ApiError::internal(error)),
        Err(error) => Err(ApiError::internal(error)),
    }
}

async fn list_authorizations(
    State(state): State<AppState>,
) -> ApiResult<push::AuthorizationOverview> {
    push::authorization_overview(&state.db)
        .map(ok)
        .map_err(ApiError::internal)
}

#[derive(Debug, Deserialize)]
struct ApprovalRequest {
    #[serde(default)]
    expected_host: Option<serde_json::Value>,
    #[serde(default)]
    expected_key_mode: Option<serde_json::Value>,
    #[serde(default)]
    enable_all_after_push: Option<serde_json::Value>,
}

fn validate_approval_request(
    request: ApprovalRequest,
) -> Result<(String, KeyMode, bool), ApiError> {
    let expected_host = request
        .expected_host
        .as_ref()
        .and_then(serde_json::Value::as_str)
        .map(|host| host.trim().trim_end_matches('/'))
        .filter(|host| !host.is_empty())
        .ok_or_else(|| {
            ApiError::bad_request("expected_host is required.").with_field("expected_host")
        })?;
    if expected_host
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(ApiError::bad_request("expected_host is invalid.").with_field("expected_host"));
    }
    let expected_mode = request
        .expected_key_mode
        .as_ref()
        .and_then(serde_json::Value::as_str)
        .and_then(KeyMode::parse)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                "invalid_expected_key_mode",
                "expected_key_mode must be replace or append.",
            )
            .with_field("expected_key_mode")
        })?;
    let enable_all_after_push = match request.enable_all_after_push {
        None | Some(serde_json::Value::Null) => expected_mode == KeyMode::Replace,
        Some(serde_json::Value::Bool(value)) => value,
        Some(_) => {
            return Err(
                ApiError::bad_request("enable_all_after_push must be a boolean.")
                    .with_field("enable_all_after_push"),
            );
        }
    };
    Ok((
        expected_host.to_string(),
        expected_mode,
        enable_all_after_push,
    ))
}

fn approval_conflict(error: anyhow::Error, channel_id: i64) -> ApiError {
    if let Some(conflict) = error.downcast_ref::<ApprovalConflict>() {
        return match conflict {
            ApprovalConflict::HostChanged => ApiError::conflict(
                "host_changed",
                "NewAPI host changed. Preview the channel again.",
            ),
            ApprovalConflict::ChannelNotInPlan => ApiError::conflict(
                "channel_not_in_plan",
                format!("Channel #{channel_id} has no matching keys for the current rules."),
            ),
            ApprovalConflict::KeyModeChanged(mode) => ApiError::conflict(
                "key_mode_changed",
                format!(
                    "Channel #{channel_id} current key mode is {mode}. Preview the channel again."
                ),
            ),
        };
    }
    ApiError::internal(error)
}

async fn approve_channel(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    body: Bytes,
) -> ApiResult<serde_json::Value> {
    if id <= 0 {
        return Err(ApiError::bad_request("Channel ID must be positive.").with_field("channel_id"));
    }
    let request: ApprovalRequest = if body.is_empty() {
        ApprovalRequest {
            expected_host: None,
            expected_key_mode: None,
            enable_all_after_push: None,
        }
    } else {
        parse_bytes(&body)?
    };
    let (expected_host, expected_mode, enable_all_after_push) = validate_approval_request(request)?;
    state
        .db
        .approve_channel_checked(
            id,
            &expected_host,
            expected_mode,
            enable_all_after_push,
            crate::now_ms(),
        )
        .map_err(|error| approval_conflict(error, id))?;
    tracing::info!(
        channel_id = id,
        mode = expected_mode.as_str(),
        "channel approved"
    );
    Ok(ok(json!({"approved": true, "channel_id": id})))
}

async fn revoke_approval(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> ApiResult<serde_json::Value> {
    let revoked = state
        .db
        .revoke_channel_approval(id)
        .map_err(ApiError::internal)?;
    Ok(ok(json!({"revoked": revoked, "channel_id": id})))
}

/* ---------- Stats ---------- */

async fn stats(State(state): State<AppState>) -> ApiResult<serde_json::Value> {
    let active_keys = state.db.count_active_keys().map_err(ApiError::internal)?;
    let invalidated_keys = state
        .db
        .count_invalidated_keys()
        .map_err(ApiError::internal)?;
    let subscriptions = state
        .db
        .count_active_subscriptions()
        .map_err(ApiError::internal)?;
    let rules_total = state.db.count_rules().map_err(ApiError::internal)?;
    let rules_enabled = state.db.count_enabled_rules().map_err(ApiError::internal)?;
    let push_runs_total = state.db.count_push_runs().map_err(ApiError::internal)?;
    let push_attempts_total = state.db.count_push_attempts().map_err(ApiError::internal)?;
    let last_run = state.db.last_push_run().map_err(ApiError::internal)?;
    let schedules = state
        .db
        .schedules()
        .map_err(ApiError::internal)?
        .unwrap_or_default();
    let preview = push::preview(&state.db).map_err(ApiError::internal)?;
    let authorization = push::authorization_overview(&state.db).map_err(ApiError::internal)?;
    let approved_channel_ids: Vec<i64> = state
        .db
        .approved_channel_ids()
        .map_err(ApiError::internal)?
        .into_iter()
        .collect();
    let mut approved_channel_ids = approved_channel_ids;
    approved_channel_ids.sort_unstable();

    Ok(ok(json!({
        "active_keys": active_keys,
        "invalidated_keys": invalidated_keys,
        "subscriptions": subscriptions,
        "rules_total": rules_total,
        "rules_enabled": rules_enabled,
        "push_runs_total": push_runs_total,
        "push_attempts_total": push_attempts_total,
        "database_size_bytes": database_size_bytes(&state.config.database_path),
        "last_run": last_run,
        "next_runs": inspect_schedules(&schedules),
        "schedules": schedules,
        "timezone": state.timezone(),
        "version": state.version,
        "uptime_secs": state.uptime_secs(),
        "newapi_configured": authorization.newapi_configured,
        "newapi_host": state.newapi_host(),
        "bind_addr": state.config.bind_addr,
        "database_path": state.config.database_path.to_string_lossy(),
        "ingest_auth_required": true,
        "approved_channel_ids": approved_channel_ids,
        "unapproved_channel_ids": preview.unapproved_channel_ids,
        "authorization_summary": authorization.summary,
    })))
}

fn database_size_bytes(path: &std::path::Path) -> u64 {
    let main = std::fs::metadata(path)
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    let mut wal_path = path.as_os_str().to_os_string();
    wal_path.push("-wal");
    let wal = std::fs::metadata(std::path::Path::new(&wal_path))
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    main.saturating_add(wal)
}

/* ---------- Middleware ---------- */

async fn security_headers(request: Request, next: Next) -> Response {
    let is_api = request.uri().path().starts_with("/api/");
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        axum::http::header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(SECURITY_POLICY),
    );
    headers.insert(
        axum::http::header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        axum::http::header::X_FRAME_OPTIONS,
        HeaderValue::from_static("DENY"),
    );
    headers.insert(
        axum::http::header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        axum::http::header::HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
    );
    if is_api {
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{HeaderMap, Method, Request};
    use http_body_util::BodyExt;
    use serde_json::Value;
    use tower::ServiceExt;

    use crate::config::Config;
    use crate::credentials;
    use crate::state::AppState;
    use crate::test_support::{MockNewApi, MockReply};

    use super::*;

    const ADMIN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const INGEST: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn test_state(mock: &MockNewApi) -> AppState {
        test_state_with_base(mock, "")
    }

    fn test_state_with_base(mock: &MockNewApi, base_path: &str) -> AppState {
        let db = Db::in_memory().unwrap();
        db.set_schedules(&["00:00:00".to_string()]).unwrap();
        db.set_setting(
            credentials::SETTING_ADMIN_TOKEN_HASH,
            &credentials::hash_token(ADMIN),
        )
        .unwrap();
        db.set_setting(credentials::SETTING_INGEST_TOKEN, INGEST)
            .unwrap();
        db.set_setting(SETTING_NEWAPI_HOST, mock.base_url())
            .unwrap();
        db.set_setting(SETTING_NEWAPI_TOKEN, "newapi-token")
            .unwrap();
        let config = Config {
            bind_addr: "127.0.0.1:0".into(),
            base_path: base_path.into(),
            database_path: ":memory:".into(),
            push_schedules: vec!["00:00:00".into()],
            newapi_timeout_secs: 5,
            push_max_attempts: 2,
            push_retry_delay_ms: 1,
        };
        AppState::new(config, db).unwrap()
    }

    async fn call(
        app: &Router,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder().method(method).uri(path);
        if let Some(token) = token {
            builder = builder.header(AUTHORIZATION, format!("Bearer {token}"));
        }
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
        let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, json)
    }

    async fn get_raw(
        app: &Router,
        path: &str,
        token: Option<&str>,
    ) -> (StatusCode, HeaderMap, Vec<u8>) {
        let mut builder = Request::builder().method(Method::GET).uri(path);
        if let Some(token) = token {
            builder = builder.header(AUTHORIZATION, format!("Bearer {token}"));
        }
        let response = app
            .clone()
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, headers, bytes.to_vec())
    }

    fn normalized_key(
        key: &str,
        subscription: &str,
        models: &[&str],
    ) -> crate::validation::NormalizedIngest {
        crate::validation::NormalizedIngest {
            key: key.into(),
            subscription: subscription.into(),
            models: models.iter().map(|model| (*model).to_string()).collect(),
        }
    }

    fn key_body(key: &str, subscription: &str, model: &str) -> Value {
        json!({"key": key, "subscription": subscription, "model": model})
    }

    fn multi_model_body(key: &str, subscription: &str, models: Value) -> Value {
        json!({"key": key, "subscription": subscription, "model": models})
    }

    fn item_by_channel(body: &Value, channel_id: i64) -> &Value {
        body["data"]["items"]
            .as_array()
            .unwrap_or_else(|| panic!("authorization items missing: {body}"))
            .iter()
            .find(|item| item["channel_id"].as_i64() == Some(channel_id))
            .unwrap_or_else(|| panic!("channel #{channel_id} missing from authorizations: {body}"))
    }

    fn ingest_for_authorization(db: &Db, key: &str, subscription: &str, model: &str) {
        db.ingest_key(
            crate::validation::NormalizedIngest {
                key: key.into(),
                subscription: subscription.into(),
                models: vec![model.into()],
            },
            1_000,
        )
        .unwrap();
    }

    fn create_rule_for_authorization(
        db: &Db,
        subscription: &str,
        model: &str,
        channel_id: i64,
        enabled: bool,
        key_mode: KeyMode,
    ) -> crate::model::ChannelRule {
        db.create_rule(
            crate::validation::RuleInput {
                subscription: subscription.into(),
                model: model.into(),
                channel_id,
                enabled,
                key_mode,
            },
            1_000,
        )
        .unwrap()
    }

    #[tokio::test]
    async fn serves_ui_with_security_headers() {
        let mock = MockNewApi::start().await;
        let app = router(test_state(&mock));
        let response = app
            .clone()
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().contains_key("content-security-policy"));
        assert_eq!(response.headers()["x-frame-options"], "DENY");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let html = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(html.contains("NewAPI KeyHub"));
        assert!(html.contains("<script src=\"static/app.js\" defer></script>"));
        assert!(!html.contains("/static/"));
        assert!(html.contains(&format!("v{}", env!("CARGO_PKG_VERSION"))));
        assert!(!html.contains("__APP_VERSION__"));
    }

    #[tokio::test]
    async fn prefix_path_serves_console_and_redirects() {
        let mock = MockNewApi::start().await;
        let app = router(test_state_with_base(&mock, "/keyhub"));

        for path in ["/", "/keyhub"] {
            let response = app
                .clone()
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::PERMANENT_REDIRECT,
                "path {path}"
            );
            assert_eq!(response.headers()["location"], "/keyhub/");
            assert_eq!(response.headers()["cache-control"], "no-cache");
            assert!(response.headers().contains_key("content-security-policy"));
        }

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/keyhub/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let html = String::from_utf8(bytes.to_vec()).unwrap();
        assert_eq!(status, StatusCode::OK, "body={html}");
        assert!(
            html.contains("<script src=\"static/app.js\" defer></script>"),
            "body={html}"
        );
        assert!(!html.contains("/static/"), "body={html}");

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/keyhub/static/app.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/keyhub/api/admin/me")
                    .header(AUTHORIZATION, format!("Bearer {ADMIN}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "no-store");

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/admin/me")
                    .header(AUTHORIZATION, format!("Bearer {ADMIN}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(response.headers().contains_key("content-security-policy"));

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/keyhub/healthz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let multi = router(test_state_with_base(&mock, "/tools/keyhub"));
        for path in ["/", "/tools/keyhub"] {
            let response = multi
                .clone()
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::PERMANENT_REDIRECT,
                "path {path}"
            );
            assert_eq!(response.headers()["location"], "/tools/keyhub/");
        }
        for path in [
            "/tools/keyhub/",
            "/tools/keyhub/static/app.js",
            "/tools/keyhub/healthz",
        ] {
            let response = multi
                .clone()
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "path {path}");
        }
    }

    #[tokio::test]
    async fn prefix_path_serves_ingest_and_agent() {
        let mock = MockNewApi::start().await;
        let state = test_state_with_base(&mock, "/keyhub");
        crate::collect::settings::CollectSettings {
            enabled: true,
            ..Default::default()
        }
        .save(&state.db)
        .unwrap();
        let (_client, agent_token) = crate::collect::auth::create_client(
            &state.db,
            &crate::collect::auth::NewCollectClient {
                slug: "cli_a".into(),
                name: "A".into(),
            },
            crate::now_ms(),
        )
        .unwrap();
        let app = router(state);

        let (status, body) = call(
            &app,
            Method::POST,
            "/keyhub/api/v1/keys",
            Some(INGEST),
            Some(key_body("sk-prefix-test", "anthropic/console", "m1")),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["record"]["subscription"], "anthropic/console");

        let (status, _) = call(
            &app,
            Method::POST,
            "/api/v1/keys",
            Some(INGEST),
            Some(key_body("sk-unprefixed", "anthropic/console", "m1")),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/keyhub/api/agent/v1/events")
                    .header(AUTHORIZATION, format!("Bearer {agent_token}"))
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"protocol":2,"action":"check"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "no-store");

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/agent/v1/events")
                    .header(AUTHORIZATION, format!("Bearer {agent_token}"))
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"protocol":2,"action":"check"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn ingest_requires_the_ingest_token() {
        let mock = MockNewApi::start().await;
        let app = router(test_state(&mock));
        let (status, _) = call(
            &app,
            Method::POST,
            "/api/v1/keys",
            None,
            Some(key_body("sk-a", "src", "m1")),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let (status, body) = call(
            &app,
            Method::POST,
            "/api/v1/keys",
            Some(INGEST),
            Some(key_body("sk-a", "src", "m1")),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["ok"], true);
        assert_eq!(body["data"]["record"]["subscription"], "src");
        let text = body.to_string();
        assert!(
            !text.contains("sk-a"),
            "ingest response leaked the key: {text}"
        );
    }

    #[tokio::test]
    async fn reporting_a_new_key_invalidates_the_old_one() {
        let mock = MockNewApi::start().await;
        let app = router(test_state(&mock));
        call(
            &app,
            Method::POST,
            "/api/v1/keys",
            Some(INGEST),
            Some(key_body("sk-old", "src", "m1")),
        )
        .await;
        let (_, body) = call(
            &app,
            Method::POST,
            "/api/v1/keys",
            Some(INGEST),
            Some(key_body("sk-new", "src", "m1")),
        )
        .await;
        assert_eq!(body["data"]["replaced"]["id"], 1);
        assert!(!body.to_string().contains("sk-old"));
    }

    #[tokio::test]
    async fn admin_routes_require_the_admin_token() {
        let mock = MockNewApi::start().await;
        let app = router(test_state(&mock));
        let (status, _) = call(&app, Method::GET, "/api/admin/me", None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, body) = call(&app, Method::GET, "/api/admin/me", Some(ADMIN), None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["data"]["version"].is_string());
    }

    #[tokio::test]
    async fn admin_key_list_exposes_full_keys_only_to_admins() {
        let mock = MockNewApi::start().await;
        let app = router(test_state(&mock));
        call(
            &app,
            Method::POST,
            "/api/v1/keys",
            Some(INGEST),
            Some(key_body("sk-secret", "src", "m1")),
        )
        .await;
        let (status, body) = call(
            &app,
            Method::GET,
            "/api/admin/keys?status=all",
            Some(ADMIN),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["items"][0]["key"], "sk-secret");
    }

    #[tokio::test]
    async fn admin_can_edit_active_key_in_place() {
        let mock = MockNewApi::start().await;
        let app = router(test_state(&mock));
        let (_, ingest) = call(
            &app,
            Method::POST,
            "/api/v1/keys",
            Some(INGEST),
            Some(key_body("sk-old", "src", "m1")),
        )
        .await;
        let id = ingest["data"]["record"]["id"].as_i64().unwrap();
        let reported_at = ingest["data"]["record"]["reported_at_ms"].clone();

        let (status, body) = call(
            &app,
            Method::PUT,
            &format!("/api/admin/keys/{id}"),
            Some(ADMIN),
            Some(json!({"key": "sk-new"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["id"], id);
        assert_eq!(body["data"]["key"], "sk-new");
        assert_eq!(body["data"]["subscription"], "src");
        assert_eq!(body["data"]["model"], "m1");
        assert_eq!(body["data"]["models"][0], "m1");
        assert_eq!(body["data"]["status"], "active");
        assert_eq!(body["data"]["reported_at_ms"], reported_at);

        let (status, body) = call(
            &app,
            Method::PUT,
            &format!("/api/admin/keys/{id}"),
            Some(ADMIN),
            Some(json!({
                "key": "sk-new",
                "subscription": "ignored",
                "status": "invalidated"
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["key"], "sk-new");
        assert_eq!(body["data"]["subscription"], "src");
        assert_eq!(body["data"]["status"], "active");
    }

    #[tokio::test]
    async fn editing_an_invalidated_key_returns_conflict() {
        let mock = MockNewApi::start().await;
        let app = router(test_state(&mock));
        let (_, ingest) = call(
            &app,
            Method::POST,
            "/api/v1/keys",
            Some(INGEST),
            Some(key_body("sk-old", "src", "m1")),
        )
        .await;
        let id = ingest["data"]["record"]["id"].as_i64().unwrap();
        let (status, _) = call(
            &app,
            Method::POST,
            &format!("/api/admin/keys/{id}/invalidate"),
            Some(ADMIN),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, body) = call(
            &app,
            Method::PUT,
            &format!("/api/admin/keys/{id}"),
            Some(ADMIN),
            Some(json!({"key": "sk-new"})),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "key_not_active");
    }

    #[tokio::test]
    async fn editing_a_missing_key_returns_not_found() {
        let mock = MockNewApi::start().await;
        let app = router(test_state(&mock));
        let (status, body) = call(
            &app,
            Method::PUT,
            "/api/admin/keys/99999",
            Some(ADMIN),
            Some(json!({"key": "sk-new"})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["code"], "not_found");
    }

    #[tokio::test]
    async fn editing_a_key_rejects_invalid_values() {
        let mock = MockNewApi::start().await;
        let app = router(test_state(&mock));
        let (_, ingest) = call(
            &app,
            Method::POST,
            "/api/v1/keys",
            Some(INGEST),
            Some(key_body("sk-old", "src", "m1")),
        )
        .await;
        let id = ingest["data"]["record"]["id"].as_i64().unwrap();

        for value in ["   ", "sk-a\nsk-b"] {
            let (status, body) = call(
                &app,
                Method::PUT,
                &format!("/api/admin/keys/{id}"),
                Some(ADMIN),
                Some(json!({"key": value})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(body["error"]["field"], "key");
        }

        let (status, _) = call(
            &app,
            Method::PUT,
            &format!("/api/admin/keys/{id}"),
            Some(ADMIN),
            Some(json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn rules_crud_and_duplicate_conflict() {
        let mock = MockNewApi::start().await;
        let app = router(test_state(&mock));
        let rule = json!({"subscription": "*", "model": "*", "channel_id": 2, "enabled": true, "key_mode": "replace"});
        let (status, body) = call(
            &app,
            Method::POST,
            "/api/admin/rules",
            Some(ADMIN),
            Some(rule.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let id = body["data"]["id"].as_i64().unwrap();
        let (status, _) = call(
            &app,
            Method::POST,
            "/api/admin/rules",
            Some(ADMIN),
            Some(rule),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, _) = call(
            &app,
            Method::DELETE,
            &format!("/api/admin/rules/{id}"),
            Some(ADMIN),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn rules_batch_creates_one_rule_per_model_and_skips_existing() {
        let mock = MockNewApi::start().await;
        let app = router(test_state(&mock));
        let request = json!({
            "subscription": "n101",
            "models": ["plus", "pro", "plus"],
            "channel_id": 1,
            "enabled": true,
            "key_mode": "append"
        });
        let (status, body) = call(
            &app,
            Method::POST,
            "/api/admin/rules/batch",
            Some(ADMIN),
            Some(request.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["items"].as_array().unwrap().len(), 2);
        assert_eq!(body["data"]["items"][0]["model"], "plus");
        assert_eq!(body["data"]["items"][0]["enabled"], true);
        assert_eq!(body["data"]["items"][0]["key_mode"], "append");
        assert_eq!(body["data"]["items"][1]["model"], "pro");
        assert_eq!(body["data"]["items"][1]["enabled"], true);
        assert_eq!(body["data"]["items"][1]["key_mode"], "append");
        assert_eq!(body["data"]["skipped"], json!([]));

        let (status, body) = call(
            &app,
            Method::POST,
            "/api/admin/rules/batch",
            Some(ADMIN),
            Some(request),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["items"], json!([]));
        assert_eq!(body["data"]["skipped"][0]["model"], "plus");
        assert_eq!(body["data"]["skipped"][1]["model"], "pro");
        assert_eq!(body["data"]["skipped"][0]["reason"], "exists");

        let (status, body) = call(&app, Method::GET, "/api/admin/rules", Some(ADMIN), None).await;
        assert_eq!(status, StatusCode::OK);
        let items = body["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert!(
            items
                .iter()
                .all(|item| item["enabled"] == true && item["key_mode"] == "append")
        );
    }

    #[tokio::test]
    async fn rules_batch_rejects_empty_models() {
        let mock = MockNewApi::start().await;
        let app = router(test_state(&mock));
        let (status, body) = call(
            &app,
            Method::POST,
            "/api/admin/rules/batch",
            Some(ADMIN),
            Some(json!({
                "subscription": "n101",
                "models": [],
                "channel_id": 1,
                "enabled": true,
                "key_mode": "append"
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["field"], "models");
    }

    #[tokio::test]
    async fn rules_batch_update_sets_first_model_and_creates_rest() {
        let mock = MockNewApi::start().await;
        let app = router(test_state(&mock));
        let (_, created) = call(
            &app,
            Method::POST,
            "/api/admin/rules/batch",
            Some(ADMIN),
            Some(json!({
                "subscription": "n101",
                "models": ["plus"],
                "channel_id": 1,
                "enabled": true,
                "key_mode": "append"
            })),
        )
        .await;
        let id = created["data"]["items"][0]["id"].as_i64().unwrap();

        let (status, body) = call(
            &app,
            Method::PUT,
            &format!("/api/admin/rules/{id}/batch"),
            Some(ADMIN),
            Some(json!({
                "subscription": "n101",
                "models": ["pro", "plus"],
                "channel_id": 1,
                "enabled": true,
                "key_mode": "append"
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["item"]["id"], id);
        assert_eq!(body["data"]["item"]["model"], "pro");
        assert_eq!(body["data"]["items"].as_array().unwrap().len(), 1);
        assert_eq!(body["data"]["items"][0]["model"], "plus");
        assert_eq!(body["data"]["skipped"], json!([]));

        let (status, body) = call(&app, Method::GET, "/api/admin/rules", Some(ADMIN), None).await;
        assert_eq!(status, StatusCode::OK);
        let items = body["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|item| item["subscription"] == "n101"));
    }

    #[tokio::test]
    async fn rules_batch_update_rejects_first_model_conflict() {
        let mock = MockNewApi::start().await;
        let app = router(test_state(&mock));
        let request = json!({
            "subscription": "n101",
            "models": ["plus", "pro"],
            "channel_id": 1,
            "enabled": true,
            "key_mode": "append"
        });
        let (_, created) = call(
            &app,
            Method::POST,
            "/api/admin/rules/batch",
            Some(ADMIN),
            Some(request),
        )
        .await;
        let plus_id = created["data"]["items"][0]["id"].as_i64().unwrap();
        let pro_id = created["data"]["items"][1]["id"].as_i64().unwrap();

        let (status, body) = call(
            &app,
            Method::PUT,
            &format!("/api/admin/rules/{pro_id}/batch"),
            Some(ADMIN),
            Some(json!({
                "subscription": "n101",
                "models": ["plus", "base"],
                "channel_id": 1,
                "enabled": true,
                "key_mode": "append"
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "duplicate_record");
        assert_eq!(body["error"]["field"], "models");

        let (_, body) = call(&app, Method::GET, "/api/admin/rules", Some(ADMIN), None).await;
        let items = body["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(
            items.iter().find(|item| item["id"] == plus_id).unwrap()["model"],
            "plus"
        );
        assert_eq!(
            items.iter().find(|item| item["id"] == pro_id).unwrap()["model"],
            "pro"
        );
    }

    #[tokio::test]
    async fn schedules_are_validated_and_returned_with_next_run() {
        let mock = MockNewApi::start().await;
        let app = router(test_state(&mock));
        let (status, body) = call(
            &app,
            Method::PUT,
            "/api/admin/schedules",
            Some(ADMIN),
            Some(json!({"schedules": ["00:00:00", "*/10 * * * * *"]})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["items"][0]["valid"], true);
        assert!(body["data"]["items"][0]["next_run_ms"].is_number());

        let (status, _) = call(
            &app,
            Method::PUT,
            "/api/admin/schedules",
            Some(ADMIN),
            Some(json!({"schedules": ["25:99:99"]})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, _) = call(
            &app,
            Method::PUT,
            "/api/admin/schedules",
            Some(ADMIN),
            Some(json!({"schedules": []})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn preview_and_push_require_channel_confirmation() {
        let mock = MockNewApi::start().await;
        let app = router(test_state(&mock));
        call(
            &app,
            Method::POST,
            "/api/v1/keys",
            Some(INGEST),
            Some(key_body("sk-a", "src", "m1")),
        )
        .await;
        call(
            &app,
            Method::POST,
            "/api/admin/rules",
            Some(ADMIN),
            Some(
                json!({"subscription": "*", "model": "*", "channel_id": 2, "enabled": true, "key_mode": "replace"}),
            ),
        )
        .await;

        let (status, body) = call(
            &app,
            Method::GET,
            "/api/admin/push/preview",
            Some(ADMIN),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["host"], mock.base_url());
        assert_eq!(body["data"]["channels"][0]["approved"], false);
        assert_eq!(
            body["data"]["channels"][0]["approved_key_mode"],
            Value::Null
        );
        assert_eq!(body["data"]["channels"][0]["key_mode"], "replace");
        assert_eq!(
            body["data"]["channels"][0]["requires_reauthorization"],
            false
        );
        assert_eq!(body["data"]["channels"][0]["matching_key_count"], 1);
        assert_eq!(body["data"]["channels"][0]["replace_key_count"], 1);
        assert_eq!(body["data"]["channels"][0]["append_key_count"], 0);
        assert_eq!(body["data"]["unapproved_channel_ids"], json!([2]));
        assert_eq!(
            body["data"]["requires_reauthorization_channel_ids"],
            json!([])
        );

        let (status, body) = call(
            &app,
            Method::POST,
            "/api/admin/push",
            Some(ADMIN),
            Some(json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["run"]["status"], "skipped");
        assert!(mock.put_requests().is_empty());

        let (status, body) = call(
            &app,
            Method::POST,
            "/api/admin/push",
            Some(ADMIN),
            Some(json!({"confirm_channels": []})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["run"]["status"], "skipped");

        let (status, body) = call(
            &app,
            Method::POST,
            "/api/admin/push",
            Some(ADMIN),
            Some(json!({"confirm_channels": [2]})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["code"], "confirm_channels_removed");
        assert!(mock.put_requests().is_empty());

        let (status, _) = call(
            &app,
            Method::PUT,
            "/api/admin/channels/2/approval",
            Some(ADMIN),
            Some(json!({
                "expected_host": mock.base_url(),
                "expected_key_mode": "replace",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, body) = call(
            &app,
            Method::POST,
            "/api/admin/push",
            Some(ADMIN),
            Some(json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["run"]["status"], "success");
        assert_eq!(mock.put_requests().len(), 1);
    }

    #[tokio::test]
    async fn approving_a_channel_without_enabled_rules_is_rejected() {
        let mock = MockNewApi::start().await;
        let app = router(test_state(&mock));
        call(
            &app,
            Method::POST,
            "/api/v1/keys",
            Some(INGEST),
            Some(key_body("sk-a", "src", "m1")),
        )
        .await;
        call(
            &app,
            Method::POST,
            "/api/admin/rules",
            Some(ADMIN),
            Some(
                json!({"subscription": "*", "model": "*", "channel_id": 2, "enabled": true, "key_mode": "replace"}),
            ),
        )
        .await;

        let (status, body) = call(
            &app,
            Method::PUT,
            "/api/admin/channels/9/approval",
            Some(ADMIN),
            Some(json!({
                "expected_host": mock.base_url(),
                "expected_key_mode": "replace",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "channel_not_in_plan");

        let (status, body) = call(
            &app,
            Method::PUT,
            "/api/admin/channels/2/approval",
            Some(ADMIN),
            Some(json!({
                "expected_host": mock.base_url(),
                "expected_key_mode": "replace",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["approved"], true);

        let (_, authorizations) = call(
            &app,
            Method::GET,
            "/api/admin/channels/authorizations",
            Some(ADMIN),
            None,
        )
        .await;
        let item = item_by_channel(&authorizations, 2);
        assert_eq!(item["approved"], true);
        assert_eq!(item["state"], "approved");
    }

    #[tokio::test]
    async fn approval_allows_preauthorization_without_matching_keys() {
        let mock = MockNewApi::start().await;
        let state = test_state(&mock);
        let db = state.db.clone();
        create_rule_for_authorization(&db, "missing", "*", 3, true, KeyMode::Replace);

        let app = router(state);
        let (_, authorizations) = call(
            &app,
            Method::GET,
            "/api/admin/channels/authorizations",
            Some(ADMIN),
            None,
        )
        .await;
        let waiting = item_by_channel(&authorizations, 3);
        assert_eq!(waiting["state"], "waiting_for_keys");
        assert_eq!(waiting["key_mode"], Value::Null);
        assert_eq!(waiting["preauthorize_key_mode"], "replace");
        assert_eq!(waiting["matching_key_count"], 0);

        let (status, body) = call(
            &app,
            Method::PUT,
            "/api/admin/channels/3/approval",
            Some(ADMIN),
            Some(json!({
                "expected_host": mock.base_url(),
                "expected_key_mode": "replace",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["approved"], true);

        let (_, authorizations) = call(
            &app,
            Method::GET,
            "/api/admin/channels/authorizations",
            Some(ADMIN),
            None,
        )
        .await;
        let approved = item_by_channel(&authorizations, 3);
        assert_eq!(approved["state"], "approved_waiting_for_keys");
        assert_eq!(approved["approved_key_mode"], "replace");
    }

    #[tokio::test]
    async fn approval_defaults_enable_all_by_key_mode() {
        let mock = MockNewApi::start().await;
        let state = test_state(&mock);
        let db = state.db.clone();
        create_rule_for_authorization(&db, "replace", "*", 2, true, KeyMode::Replace);
        create_rule_for_authorization(&db, "append", "*", 3, true, KeyMode::Append);
        let app = router(state);

        let (status, body) = call(
            &app,
            Method::PUT,
            "/api/admin/channels/2/approval",
            Some(ADMIN),
            Some(json!({
                "expected_host": mock.base_url(),
                "expected_key_mode": "replace",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["approved"], true);

        let (status, body) = call(
            &app,
            Method::PUT,
            "/api/admin/channels/3/approval",
            Some(ADMIN),
            Some(json!({
                "expected_host": mock.base_url(),
                "expected_key_mode": "append",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["approved"], true);

        let (_, authorizations) = call(
            &app,
            Method::GET,
            "/api/admin/channels/authorizations",
            Some(ADMIN),
            None,
        )
        .await;
        assert_eq!(
            item_by_channel(&authorizations, 2)["enable_all_after_push"],
            true
        );
        assert_eq!(
            item_by_channel(&authorizations, 3)["enable_all_after_push"],
            false
        );
    }

    #[tokio::test]
    async fn approval_stores_an_explicit_enable_all_choice() {
        let mock = MockNewApi::start().await;
        let state = test_state(&mock);
        let db = state.db.clone();
        create_rule_for_authorization(&db, "append", "*", 3, true, KeyMode::Append);
        let app = router(state);

        let (status, body) = call(
            &app,
            Method::PUT,
            "/api/admin/channels/3/approval",
            Some(ADMIN),
            Some(json!({
                "expected_host": mock.base_url(),
                "expected_key_mode": "append",
                "enable_all_after_push": true,
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["approved"], true);

        let (_, authorizations) = call(
            &app,
            Method::GET,
            "/api/admin/channels/authorizations",
            Some(ADMIN),
            None,
        )
        .await;
        assert_eq!(
            item_by_channel(&authorizations, 3)["enable_all_after_push"],
            true
        );
    }

    #[tokio::test]
    async fn approval_rejects_a_non_boolean_enable_all_choice() {
        let mock = MockNewApi::start().await;
        let state = test_state(&mock);
        let db = state.db.clone();
        create_rule_for_authorization(&db, "replace", "*", 3, true, KeyMode::Replace);
        let app = router(state);

        let (status, body) = call(
            &app,
            Method::PUT,
            "/api/admin/channels/3/approval",
            Some(ADMIN),
            Some(json!({
                "expected_host": mock.base_url(),
                "expected_key_mode": "replace",
                "enable_all_after_push": "yes",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["field"], "enable_all_after_push");
        assert!(db.approved_channels().unwrap().is_empty());
    }

    #[tokio::test]
    async fn authorization_list_reports_waiting_and_requires_reauth() {
        let mock = MockNewApi::start().await;
        let state = test_state(&mock);
        let db = state.db.clone();
        ingest_for_authorization(&db, "sk-a", "src-a", "m1");

        // Channel 2: enabled replace rule with a matching key.
        create_rule_for_authorization(&db, "src-a", "m1", 2, true, KeyMode::Replace);
        // Channel 3: enabled rule with no matching key.
        create_rule_for_authorization(&db, "missing", "*", 3, true, KeyMode::Replace);
        // Channel 4: only a disabled rule.
        create_rule_for_authorization(&db, "src-a", "m1", 4, false, KeyMode::Append);
        // Channel 5: approved append, but the plan uses replace.
        create_rule_for_authorization(&db, "src-a", "m1", 5, true, KeyMode::Replace);
        db.approve_channels(&[5], KeyMode::Append, 1_500).unwrap();
        // Channel 6: approved replace and the plan uses replace.
        create_rule_for_authorization(&db, "src-a", "m1", 6, true, KeyMode::Replace);
        db.approve_channels(&[6], KeyMode::Replace, 1_600).unwrap();
        // Channel 7: approved with an enabled rule but no matching keys.
        create_rule_for_authorization(&db, "missing-2", "*", 7, true, KeyMode::Replace);
        db.approve_channels(&[7], KeyMode::Replace, 1_700).unwrap();
        // Channel 8: approved without any rules.
        db.approve_channels(&[8], KeyMode::Append, 1_800).unwrap();

        let app = router(state);
        let (status, body) = call(
            &app,
            Method::GET,
            "/api/admin/channels/authorizations",
            Some(ADMIN),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["host"], mock.base_url());
        assert_eq!(body["data"]["newapi_configured"], true);

        let ready = item_by_channel(&body, 2);
        assert_eq!(ready["approved"], false);
        assert_eq!(ready["approved_at_ms"], Value::Null);
        assert_eq!(ready["approved_key_mode"], Value::Null);
        assert_eq!(ready["key_mode"], "replace");
        assert_eq!(ready["matching_key_count"], 1);
        assert_eq!(ready["replace_key_count"], 1);
        assert_eq!(ready["append_key_count"], 0);
        assert_eq!(ready["enabled_rule_count"], 1);
        assert_eq!(ready["disabled_rule_count"], 0);
        assert_eq!(ready["state"], "ready_to_authorize");
        let rules = ready["rules"].as_array().unwrap();
        assert_eq!(rules.len(), 1);
        assert!(rules[0]["id"].is_number());
        assert_eq!(rules[0]["subscription"], "src-a");
        assert_eq!(rules[0]["model"], "m1");
        assert_eq!(rules[0]["enabled"], true);
        assert_eq!(rules[0]["key_mode"], "replace");

        let waiting = item_by_channel(&body, 3);
        assert_eq!(waiting["state"], "waiting_for_keys");
        assert_eq!(waiting["key_mode"], Value::Null);
        assert_eq!(waiting["preauthorize_key_mode"], "replace");
        assert_eq!(waiting["matching_key_count"], 0);
        assert_eq!(waiting["replace_key_count"], 0);
        assert_eq!(waiting["append_key_count"], 0);
        assert_eq!(waiting["enabled_rule_count"], 1);

        let disabled = item_by_channel(&body, 4);
        assert_eq!(disabled["state"], "rules_disabled");
        assert_eq!(disabled["preauthorize_key_mode"], Value::Null);
        assert_eq!(disabled["enabled_rule_count"], 0);
        assert_eq!(disabled["disabled_rule_count"], 1);
        assert_eq!(disabled["key_mode"], Value::Null);
        assert_eq!(disabled["rules"][0]["enabled"], false);
        assert_eq!(disabled["rules"][0]["key_mode"], "append");

        let reauth = item_by_channel(&body, 5);
        assert_eq!(reauth["approved"], true);
        assert_eq!(reauth["approved_at_ms"], 1_500);
        assert_eq!(reauth["approved_key_mode"], "append");
        assert_eq!(reauth["key_mode"], "replace");
        assert_eq!(reauth["state"], "requires_reauthorization");

        let approved = item_by_channel(&body, 6);
        assert_eq!(approved["state"], "approved");
        assert_eq!(approved["approved_key_mode"], "replace");

        let approved_waiting = item_by_channel(&body, 7);
        assert_eq!(approved_waiting["state"], "approved_waiting_for_keys");
        assert_eq!(approved_waiting["key_mode"], Value::Null);

        let no_plan = item_by_channel(&body, 8);
        assert_eq!(no_plan["state"], "approved_no_plan");
        assert_eq!(no_plan["approved_key_mode"], "append");
        assert_eq!(no_plan["key_mode"], Value::Null);
        assert!(no_plan["rules"].as_array().unwrap().is_empty());

        assert_eq!(
            body["data"]["summary"],
            json!({
                "ready_to_authorize": 1,
                "waiting_for_keys": 1,
                "requires_reauthorization": 1,
                "rules_disabled": 1,
                "approved": 1,
                "approved_waiting_for_keys": 1,
                "approved_no_plan": 1,
                "approved_total": 4,
                "actionable_total": 2,
            })
        );
    }

    #[tokio::test]
    async fn approval_requires_expected_host_and_mode() {
        let mock = MockNewApi::start().await;
        let state = test_state(&mock);
        let db = state.db.clone();
        ingest_for_authorization(&db, "sk-a", "src", "m1");
        create_rule_for_authorization(&db, "src", "m1", 2, true, KeyMode::Replace);
        let app = router(state);
        let path = "/api/admin/channels/2/approval";

        let (status, body) = call(&app, Method::PUT, path, Some(ADMIN), Some(json!({}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["field"], "expected_host");

        let (status, body) = call(&app, Method::PUT, path, Some(ADMIN), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["field"], "expected_host");

        let (status, body) = call(
            &app,
            Method::PUT,
            path,
            Some(ADMIN),
            Some(json!({"expected_host": "   "})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["field"], "expected_host");

        let (status, body) = call(
            &app,
            Method::PUT,
            path,
            Some(ADMIN),
            Some(json!({"expected_host": mock.base_url()})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["code"], "invalid_expected_key_mode");

        for mode in [Value::Null, json!(""), json!("sideways"), json!(3)] {
            let (status, body) = call(
                &app,
                Method::PUT,
                path,
                Some(ADMIN),
                Some(json!({
                    "expected_host": mock.base_url(),
                    "expected_key_mode": mode,
                })),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "mode {mode} must be rejected"
            );
            assert_eq!(body["error"]["code"], "invalid_expected_key_mode");
        }

        let (status, body) = call(
            &app,
            Method::PUT,
            path,
            Some(ADMIN),
            Some(json!({
                "expected_host": "https://other.example",
                "expected_key_mode": "replace",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "host_changed");

        let (status, body) = call(
            &app,
            Method::PUT,
            path,
            Some(ADMIN),
            Some(json!({
                "expected_host": mock.base_url(),
                "expected_key_mode": "append",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "key_mode_changed");
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("replace")
        );

        assert!(
            db.approved_channels().unwrap().is_empty(),
            "failed checks must not store an approval"
        );

        let (status, body) = call(
            &app,
            Method::PUT,
            path,
            Some(ADMIN),
            Some(json!({
                "expected_host": format!("{}/", mock.base_url()),
                "expected_key_mode": "replace",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["approved"], true);
        assert_eq!(
            db.approved_channels().unwrap()[0].approved_key_mode,
            KeyMode::Replace
        );
    }

    #[tokio::test]
    async fn approval_does_not_downgrade_replace_to_append() {
        let mock = MockNewApi::start().await;
        let state = test_state(&mock);
        let db = state.db.clone();
        ingest_for_authorization(&db, "sk-a", "src", "m1");
        let replace_rule =
            create_rule_for_authorization(&db, "src", "m1", 2, true, KeyMode::Replace);
        let append_rule = create_rule_for_authorization(&db, "src", "m1", 3, true, KeyMode::Append);
        let app = router(state);

        let (status, _) = call(
            &app,
            Method::PUT,
            "/api/admin/channels/2/approval",
            Some(ADMIN),
            Some(json!({
                "expected_host": mock.base_url(),
                "expected_key_mode": "replace",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        // The plan switches to append.
        let (status, body) = call(
            &app,
            Method::PUT,
            &format!("/api/admin/rules/{}", replace_rule.id),
            Some(ADMIN),
            Some(json!({
                "subscription": "src",
                "model": "m1",
                "channel_id": 2,
                "enabled": true,
                "key_mode": "append",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["key_mode"], "append");

        // Approving append must keep the existing replace approval.
        let (status, _) = call(
            &app,
            Method::PUT,
            "/api/admin/channels/2/approval",
            Some(ADMIN),
            Some(json!({
                "expected_host": mock.base_url(),
                "expected_key_mode": "append",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (_, authorizations) = call(
            &app,
            Method::GET,
            "/api/admin/channels/authorizations",
            Some(ADMIN),
            None,
        )
        .await;
        let item = item_by_channel(&authorizations, 2);
        assert_eq!(item["approved_key_mode"], "replace");
        assert_eq!(item["key_mode"], "append");
        assert_eq!(item["state"], "approved");

        // An append approval upgrades to replace when the plan becomes replace.
        let (status, _) = call(
            &app,
            Method::PUT,
            "/api/admin/channels/3/approval",
            Some(ADMIN),
            Some(json!({
                "expected_host": mock.base_url(),
                "expected_key_mode": "append",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, _) = call(
            &app,
            Method::PUT,
            &format!("/api/admin/rules/{}", append_rule.id),
            Some(ADMIN),
            Some(json!({
                "subscription": "src",
                "model": "m1",
                "channel_id": 3,
                "enabled": true,
                "key_mode": "replace",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, _) = call(
            &app,
            Method::PUT,
            "/api/admin/channels/3/approval",
            Some(ADMIN),
            Some(json!({
                "expected_host": mock.base_url(),
                "expected_key_mode": "replace",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (_, authorizations) = call(
            &app,
            Method::GET,
            "/api/admin/channels/authorizations",
            Some(ADMIN),
            None,
        )
        .await;
        assert_eq!(
            item_by_channel(&authorizations, 3)["approved_key_mode"],
            "replace"
        );
    }

    #[tokio::test]
    async fn rule_requests_require_key_mode() {
        let mock = MockNewApi::start().await;
        let state = test_state(&mock);
        let db = state.db.clone();
        let existing = create_rule_for_authorization(&db, "src", "m1", 2, true, KeyMode::Replace);
        let app = router(state);

        let (status, body) = call(
            &app,
            Method::POST,
            "/api/admin/rules",
            Some(ADMIN),
            Some(json!({"subscription": "src", "model": "*", "channel_id": 3})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("key_mode")
        );

        let (status, _) = call(
            &app,
            Method::PUT,
            &format!("/api/admin/rules/{}", existing.id),
            Some(ADMIN),
            Some(json!({
                "subscription": "src",
                "model": "m1",
                "channel_id": 2,
                "enabled": true,
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, _) = call(
            &app,
            Method::POST,
            "/api/admin/rules",
            Some(ADMIN),
            Some(json!({
                "subscription": "src",
                "model": "m3",
                "channel_id": 4,
                "enabled": true,
                "key_mode": "sideways",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, body) = call(
            &app,
            Method::POST,
            "/api/admin/rules",
            Some(ADMIN),
            Some(json!({
                "subscription": "src",
                "model": "m2",
                "channel_id": 3,
                "enabled": true,
                "key_mode": "append",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["key_mode"], "append");

        let (_, rules) = call(&app, Method::GET, "/api/admin/rules", Some(ADMIN), None).await;
        let stored = rules["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|rule| rule["channel_id"] == 3)
            .unwrap();
        assert_eq!(stored["key_mode"], "append");

        let (status, body) = call(
            &app,
            Method::PUT,
            &format!("/api/admin/rules/{}", existing.id),
            Some(ADMIN),
            Some(json!({
                "subscription": "src",
                "model": "m1",
                "channel_id": 2,
                "enabled": true,
                "key_mode": "replace",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["key_mode"], "replace");
    }

    #[tokio::test]
    async fn stats_include_authorization_summary() {
        let mock = MockNewApi::start().await;
        let state = test_state(&mock);
        ingest_for_authorization(&state.db, "sk-a", "src", "m1");
        create_rule_for_authorization(&state.db, "src", "m1", 2, true, KeyMode::Replace);
        let app = router(state);

        let (status, body) = call(&app, Method::GET, "/api/admin/stats", Some(ADMIN), None).await;
        assert_eq!(status, StatusCode::OK);
        let summary = &body["data"]["authorization_summary"];
        assert_eq!(summary["ready_to_authorize"], 1);
        assert_eq!(summary["waiting_for_keys"], 0);
        assert_eq!(summary["requires_reauthorization"], 0);
        assert_eq!(summary["rules_disabled"], 0);
        assert_eq!(summary["approved"], 0);
        assert_eq!(summary["approved_waiting_for_keys"], 0);
        assert_eq!(summary["approved_no_plan"], 0);
        assert_eq!(summary["approved_total"], 0);
        assert_eq!(summary["actionable_total"], 1);
        assert_eq!(body["data"]["unapproved_channel_ids"], json!([2]));
        assert_eq!(body["data"]["newapi_configured"], true);
    }

    #[tokio::test]
    async fn stats_expose_approval_and_ingest_auth_state() {
        let mock = MockNewApi::start().await;
        let state = test_state(&mock);
        state
            .db
            .create_rule(
                crate::validation::RuleInput {
                    subscription: "*".into(),
                    model: "*".into(),
                    channel_id: 2,
                    enabled: true,
                    key_mode: KeyMode::Replace,
                },
                1_000,
            )
            .unwrap();
        let app = router(state);
        call(
            &app,
            Method::POST,
            "/api/v1/keys",
            Some(INGEST),
            Some(key_body("sk-a", "src", "m1")),
        )
        .await;
        let (status, body) = call(&app, Method::GET, "/api/admin/stats", Some(ADMIN), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["unapproved_channel_ids"][0], 2);
        assert_eq!(body["data"]["ingest_auth_required"], true);
        assert_eq!(body["data"]["newapi_configured"], true);
        assert_eq!(body["data"]["newapi_host"], mock.base_url());
    }

    #[tokio::test]
    async fn multi_model_ingest_accepts_arrays_without_leaking_the_key() {
        let mock = MockNewApi::start().await;
        let app = router(test_state(&mock));
        let (status, body) = call(
            &app,
            Method::POST,
            "/api/v1/keys",
            Some(INGEST),
            Some(multi_model_body(
                "sk-multi",
                "src",
                json!(["gpt-4o", "gpt-4o-mini", "gpt-4o"]),
            )),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["record"]["model"], "gpt-4o");
        assert_eq!(
            body["data"]["record"]["models"],
            json!(["gpt-4o", "gpt-4o-mini"])
        );
        assert!(!body.to_string().contains("sk-multi"));

        let (status, _) = call(
            &app,
            Method::POST,
            "/api/v1/keys",
            Some(INGEST),
            Some(multi_model_body("sk-empty", "src2", json!([]))),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn newapi_settings_save_clear_and_host_change_scope_approvals() {
        let mock = MockNewApi::start().await;
        let state = test_state(&mock);
        state
            .db
            .approve_channels(&[2], KeyMode::Replace, 1_000)
            .unwrap();
        let app = router(state);

        let (status, body) = call(
            &app,
            Method::PUT,
            "/api/admin/settings",
            Some(ADMIN),
            Some(json!({
                "newapi_host": "https://newapi.example.test/",
                "newapi_token": "newapi-token-new"
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["newapi_host"], "https://newapi.example.test");
        assert_eq!(body["data"]["newapi_token_set"], true);
        assert_eq!(body["data"]["newapi_configured"], true);

        let (status, _) = call(
            &app,
            Method::PUT,
            "/api/admin/settings",
            Some(ADMIN),
            Some(json!({"newapi_host": "https://other.example.test"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (_, approvals) = call(
            &app,
            Method::GET,
            "/api/admin/channels/authorizations",
            Some(ADMIN),
            None,
        )
        .await;
        assert!(approvals["data"]["items"].as_array().unwrap().is_empty());

        let (status, body) = call(
            &app,
            Method::PUT,
            "/api/admin/settings",
            Some(ADMIN),
            Some(json!({"clear_newapi_token": true})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["newapi_token_set"], false);
        assert_eq!(body["data"]["newapi_configured"], false);

        let (status, _) = call(
            &app,
            Method::PUT,
            "/api/admin/settings",
            Some(ADMIN),
            Some(json!({"newapi_host": "http://user@example.test"})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, _) = call(
            &app,
            Method::PUT,
            "/api/admin/settings",
            Some(ADMIN),
            Some(json!({"newapi_host": "ftp://bad.example"})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn invalid_newapi_token_does_not_change_host_or_approvals() {
        let mock = MockNewApi::start().await;
        let state = test_state(&mock);
        let db = state.db.clone();
        let app = router(state);
        let (status, _) = call(
            &app,
            Method::PUT,
            "/api/admin/settings",
            Some(ADMIN),
            Some(json!({
                "newapi_host": "https://keep.example",
                "newapi_token": "newapi-token-keep"
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        db.approve_channels(&[3], KeyMode::Replace, 1_000).unwrap();

        let (status, _) = call(
            &app,
            Method::PUT,
            "/api/admin/settings",
            Some(ADMIN),
            Some(json!({
                "newapi_host": "https://should-not-apply.example",
                "newapi_token": "bad token"
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (_, settings) = call(&app, Method::GET, "/api/admin/settings", Some(ADMIN), None).await;
        assert_eq!(settings["data"]["newapi_host"], "https://keep.example");
        let (_, approvals) = call(
            &app,
            Method::GET,
            "/api/admin/channels/authorizations",
            Some(ADMIN),
            None,
        )
        .await;
        assert_eq!(approvals["data"]["items"][0]["channel_id"], 3);
    }

    #[tokio::test]
    async fn newapi_token_with_clear_is_rejected_and_keeps_stored_token() {
        let mock = MockNewApi::start().await;
        let state = test_state(&mock);
        let db = state.db.clone();
        let app = router(state);
        let (status, body) = call(
            &app,
            Method::PUT,
            "/api/admin/settings",
            Some(ADMIN),
            Some(json!({
                "newapi_host": "https://should-not-apply.example",
                "newapi_token": "newapi-token-new",
                "clear_newapi_token": true
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["field"], "newapi_token");
        assert_eq!(
            db.get_setting(SETTING_NEWAPI_TOKEN).unwrap().as_deref(),
            Some("newapi-token")
        );
        let (_, settings) = call(&app, Method::GET, "/api/admin/settings", Some(ADMIN), None).await;
        assert_eq!(settings["data"]["newapi_host"], mock.base_url());
        assert_eq!(settings["data"]["newapi_token_set"], true);
    }

    #[tokio::test]
    async fn admin_token_and_ingest_token_changes_take_effect_immediately() {
        let mock = MockNewApi::start().await;
        let app = router(test_state(&mock));
        let new_admin = "cccccccccccccccccccccccccccccccc";
        let (status, _) = call(
            &app,
            Method::POST,
            "/api/admin/admin-token",
            Some(ADMIN),
            Some(json!({"new_token": new_admin})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = call(&app, Method::GET, "/api/admin/me", Some(ADMIN), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = call(&app, Method::GET, "/api/admin/me", Some(new_admin), None).await;
        assert_eq!(status, StatusCode::OK);

        let (_, settings) = call(
            &app,
            Method::GET,
            "/api/admin/settings",
            Some(new_admin),
            None,
        )
        .await;
        let old_ingest = settings["data"]["ingest_token"]
            .as_str()
            .unwrap()
            .to_string();
        let (status, rotated) = call(
            &app,
            Method::POST,
            "/api/admin/ingest-token/rotate",
            Some(new_admin),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let new_ingest = rotated["data"]["ingest_token"].as_str().unwrap();

        let (status, _) = call(
            &app,
            Method::POST,
            "/api/v1/keys",
            Some(&old_ingest),
            Some(key_body("sk-a", "src", "m1")),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = call(
            &app,
            Method::POST,
            "/api/v1/keys",
            Some(new_ingest),
            Some(key_body("sk-a", "src", "m1")),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn channel_list_exposes_multi_key_metadata() {
        let mock = MockNewApi::start().await;
        mock.queue_list(MockReply::ok(
            json!({
                "success": true,
                "data": {
                    "items": [
                        {
                            "id": 1,
                            "name": "Multi",
                            "type": 1,
                            "status": 1,
                            "channel_info": {
                                "is_multi_key": true,
                                "multi_key_size": 2,
                                "multi_key_mode": "polling",
                                "multi_key_status_list": {"1": 2}
                            }
                        },
                        {"id": 2, "name": "Unknown", "type": 14, "status": 1}
                    ],
                    "total": 2
                }
            })
            .to_string(),
        ));
        let app = router(test_state(&mock));
        let (status, body) = call(
            &app,
            Method::GET,
            "/api/admin/newapi/channels",
            Some(ADMIN),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body["data"]["items"][0],
            json!({
                "id": 1,
                "name": "Multi",
                "is_multi_key": true,
                "multi_key_size": 2,
                "multi_key_mode": "polling",
                "disabled_key_count": 1
            })
        );
        assert_eq!(body["data"]["items"][1]["id"], 2);
        assert_eq!(body["data"]["items"][1]["name"], "Unknown");
        assert_eq!(body["data"]["items"][1]["is_multi_key"], Value::Null);
        assert_eq!(body["data"]["items"][1]["multi_key_size"], Value::Null);
        assert_eq!(body["data"]["items"][1]["multi_key_mode"], Value::Null);
        assert_eq!(body["data"]["items"][1]["disabled_key_count"], Value::Null);
    }

    #[tokio::test]
    async fn newapi_test_uses_form_values_without_saving() {
        let mock = MockNewApi::start().await;
        let state = test_state(&mock);
        let db = state.db.clone();
        let app = router(state);
        let (status, body) = call(
            &app,
            Method::POST,
            "/api/admin/newapi/test",
            Some(ADMIN),
            Some(json!({
                "newapi_host": mock.base_url(),
                "newapi_token": "form-token"
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"], json!({"connected": true, "channel_count": 2}));
        let requests = mock.requests();
        assert_eq!(
            requests[0].headers.get(AUTHORIZATION).unwrap(),
            "Bearer form-token"
        );
        assert_eq!(
            db.get_setting(SETTING_NEWAPI_TOKEN).unwrap().as_deref(),
            Some("newapi-token")
        );
    }

    #[tokio::test]
    async fn newapi_test_reports_connection_failure() {
        let mock = MockNewApi::start().await;
        mock.queue_list(MockReply::status(StatusCode::UNAUTHORIZED));
        let app = router(test_state(&mock));
        let (status, body) = call(
            &app,
            Method::POST,
            "/api/admin/newapi/test",
            Some(ADMIN),
            Some(json!({"newapi_host": mock.base_url()})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(body["error"]["code"], "newapi_error");
    }

    #[tokio::test]
    async fn health_endpoint_works_without_auth() {
        let mock = MockNewApi::start().await;
        let app = router(test_state(&mock));
        let (status, body) = call(&app, Method::GET, "/healthz", None, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["status"], "ok");
    }

    #[tokio::test]
    async fn settings_include_default_push_history_retention() {
        let mock = MockNewApi::start().await;
        let app = router(test_state(&mock));
        let (status, body) =
            call(&app, Method::GET, "/api/admin/settings", Some(ADMIN), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["push_history_retention"]["days"], 90);
        assert_eq!(body["data"]["push_history_retention"]["max_runs"], 2000);
    }

    #[tokio::test]
    async fn settings_save_push_history_retention_and_reject_invalid_values() {
        let mock = MockNewApi::start().await;
        let state = test_state(&mock);
        let db = state.db.clone();
        let app = router(state);

        let (status, body) = call(
            &app,
            Method::PUT,
            "/api/admin/settings",
            Some(ADMIN),
            Some(json!({
                "push_history_retention": {"days": 7, "max_runs": 50}
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["push_history_retention"]["days"], 7);
        assert_eq!(body["data"]["push_history_retention"]["max_runs"], 50);
        assert_eq!(
            db.push_history_retention().unwrap(),
            PushHistoryRetention {
                days: 7,
                max_runs: 50
            }
        );

        let (status, body) = call(
            &app,
            Method::PUT,
            "/api/admin/settings",
            Some(ADMIN),
            Some(json!({
                "push_history_retention": {"days": 4000, "max_runs": 50}
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["field"], "push_history_retention");
    }

    #[tokio::test]
    async fn stats_include_push_history_counts_and_database_size() {
        let mock = MockNewApi::start().await;
        let app = router(test_state(&mock));
        let (status, body) = call(&app, Method::GET, "/api/admin/stats", Some(ADMIN), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["push_runs_total"], 0);
        assert_eq!(body["data"]["push_attempts_total"], 0);
        assert!(body["data"]["database_size_bytes"].is_u64());
    }

    #[tokio::test]
    async fn prune_runs_requires_admin_and_removes_old_history() {
        let mock = MockNewApi::start().await;
        let state = test_state(&mock);
        let db = state.db.clone();
        let old = crate::now_ms() - 100 * 86_400_000;
        let run_id = db
            .create_push_run(crate::model::Trigger::Manual, None, old)
            .unwrap();
        db.finish_push_run(
            run_id,
            crate::model::RunStatus::Success,
            1,
            1,
            0,
            1,
            None,
            old,
        )
        .unwrap();
        db.insert_push_attempt(crate::store::NewPushAttempt {
            run_id,
            channel_id: 2,
            key_count: 1,
            attempts: 1,
            http_status: Some(200),
            success: true,
            response: None,
            error: None,
            enable_all_attempted: false,
            enable_all_success: None,
            enable_all_http_status: None,
            enable_all_count: None,
            enable_all_attempts: 0,
            enable_all_error: None,
            duration_ms: 1,
            created_at_ms: old,
        })
        .unwrap();

        let app = router(state);

        let (status, _) = call(&app, Method::POST, "/api/admin/runs/prune", None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let (status, body) = call(
            &app,
            Method::POST,
            "/api/admin/runs/prune",
            Some(ADMIN),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["runs_deleted"], 1);
        assert_eq!(body["data"]["attempts_deleted"], 1);
        assert_eq!(db.count_push_runs().unwrap(), 0);
        assert_eq!(db.count_push_attempts().unwrap(), 0);
    }
    #[tokio::test]
    async fn key_transfer_endpoints_require_admin_session() {
        let mock = MockNewApi::start().await;
        let app = router(test_state(&mock));
        let preview = json!({
            "format": "csv",
            "content": "subscription,models,key\nsub,model-a,key-one\n"
        });
        let apply = json!({
            "format": "csv",
            "content": "subscription,models,key\nsub,model-a,key-one\n",
            "conflict": "skip"
        });

        for (method, path, token, body) in [
            (Method::GET, "/api/admin/keys/export?format=csv", None, None),
            (
                Method::GET,
                "/api/admin/keys/export?format=csv",
                Some(INGEST),
                None,
            ),
            (
                Method::POST,
                "/api/admin/keys/import/preview",
                None,
                Some(preview.clone()),
            ),
            (
                Method::POST,
                "/api/admin/keys/import/preview",
                Some(INGEST),
                Some(preview),
            ),
            (
                Method::POST,
                "/api/admin/keys/import",
                None,
                Some(apply.clone()),
            ),
            (
                Method::POST,
                "/api/admin/keys/import",
                Some(INGEST),
                Some(apply),
            ),
        ] {
            let (status, _) = call(&app, method, path, token, body).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
        }
    }

    #[tokio::test]
    async fn key_export_honors_filters_and_sets_download_headers() {
        let mock = MockNewApi::start().await;
        let state = test_state(&mock);
        let db = state.db.clone();
        db.ingest_key(
            normalized_key("sk-alpha-secret", "alpha", &["model-a"]),
            1_000,
        )
        .unwrap();
        let retired = db
            .ingest_key(
                normalized_key("sk-retired-secret", "beta", &["model-a"]),
                2_000,
            )
            .unwrap();
        db.invalidate_key(retired.record.id, 3_000).unwrap();
        let app = router(state);

        let (status, headers, bytes) =
            get_raw(&app, "/api/admin/keys/export?format=csv", Some(ADMIN)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            headers.get("content-type").unwrap(),
            "text/csv; charset=utf-8"
        );
        let disposition = headers
            .get("content-disposition")
            .unwrap()
            .to_str()
            .unwrap();
        assert!(disposition.starts_with("attachment; filename=\"newapi-keyhub-keys-"));
        assert!(disposition.ends_with(".csv\""));
        assert_eq!(headers.get("cache-control").unwrap(), "no-store");
        assert_eq!(headers.get("x-content-type-options").unwrap(), "nosniff");
        assert_eq!(&bytes[..3], &[0xEF, 0xBB, 0xBF]);
        let csv = std::str::from_utf8(&bytes[3..]).unwrap();
        assert!(csv.starts_with("subscription,models,key,status,reported_at\r\n"));
        assert!(csv.contains("alpha"));
        assert!(csv.contains("sk-alpha-secret"));
        assert!(!csv.contains("beta"));
        assert!(!csv.contains("sk-retired-secret"));

        let (status, _, bytes) = get_raw(
            &app,
            "/api/admin/keys/export?format=json&status=all&q=beta",
            Some(ADMIN),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let document: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(document["format"], "newapi-keyhub.keys");
        assert_eq!(document["version"], 1);
        assert_eq!(document["keys"].as_array().unwrap().len(), 1);
        assert_eq!(document["keys"][0]["subscription"], "beta");
        assert_eq!(document["keys"][0]["status"], "invalidated");
        assert_eq!(document["keys"][0]["key"], "sk-retired-secret");
    }

    #[tokio::test]
    async fn key_import_preview_is_read_only_and_masks_keys() {
        let mock = MockNewApi::start().await;
        let state = test_state(&mock);
        let db = state.db.clone();
        db.ingest_key(
            normalized_key("sk-current-secret", "sub", &["model-a"]),
            1_000,
        )
        .unwrap();
        let app = router(state);
        let content = "subscription,models,key,status\n\
sub,model-a,sk-new-secret,active\n\
fresh,model-a,sk-fresh-secret,active\n\
bad,model-a,,active\n\
old,model-a,sk-old-secret,invalidated\n";

        let (status, body) = call(
            &app,
            Method::POST,
            "/api/admin/keys/import/preview",
            Some(ADMIN),
            Some(json!({"format": "csv", "content": content})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let data = &body["data"];
        assert_eq!(data["total_rows"], 4);
        assert_eq!(data["counts"]["new"], 1);
        assert_eq!(data["counts"]["conflict"], 1);
        assert_eq!(data["counts"]["invalidated"], 1);
        assert_eq!(data["counts"]["invalid"], 1);
        assert_eq!(data["rows"][0]["category"], "conflict");
        assert_eq!(data["rows"][0]["current_key_hint"], "…cret");
        assert_eq!(data["rows"][0]["key_hint"], "…cret");
        assert!(data["rows"][1].get("current_key_hint").is_none());
        assert_eq!(data["rows"][2]["category"], "invalid");
        assert!(data["rows"][2]["reason"].as_str().unwrap().contains("Key"));

        let response_text = body.to_string();
        for secret in [
            "sk-current-secret",
            "sk-new-secret",
            "sk-fresh-secret",
            "sk-old-secret",
        ] {
            assert!(!response_text.contains(secret), "preview leaked {secret}");
        }
        let active = db.active_keys().unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].key, "sk-current-secret");
    }

    #[tokio::test]
    async fn key_import_skip_keeps_existing_keys_and_imports_new_rows() {
        let mock = MockNewApi::start().await;
        let state = test_state(&mock);
        let db = state.db.clone();
        let current = db
            .ingest_key(
                normalized_key("sk-current-secret", "sub", &["model-a"]),
                1_000,
            )
            .unwrap();
        db.ingest_key(
            normalized_key("sk-same-secret", "same", &["model-a"]),
            1_000,
        )
        .unwrap();
        let app = router(state);
        let content = "subscription,models,key,status\n\
sub,model-a,sk-new-secret,active\n\
same,model-a,sk-same-secret,active\n\
fresh,model-b,sk-fresh-secret,active\n\
bad,model-a,,active\n";

        let (status, body) = call(
            &app,
            Method::POST,
            "/api/admin/keys/import",
            Some(ADMIN),
            Some(json!({"format": "csv", "content": content, "conflict": "skip"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let data = &body["data"];
        assert_eq!(data["counts"]["new"], 1);
        assert_eq!(data["counts"]["unchanged"], 1);
        assert_eq!(data["counts"]["skipped_conflict"], 1);
        assert_eq!(data["counts"]["invalid"], 1);
        assert_eq!(data["counts"]["replaced"], 0);
        assert_eq!(data["changed"], true);
        assert_eq!(data["failures"].as_array().unwrap().len(), 1);
        assert_eq!(data["failures"][0]["line"], 4);

        let current_after = db.get_key(current.record.id).unwrap().unwrap();
        assert_eq!(current_after.status, KeyStatus::Active);
        assert_eq!(current_after.key, "sk-current-secret");
        assert_eq!(current_after.replaced_by_id, None);
        let active = db.active_keys().unwrap();
        assert_eq!(active.len(), 3);
        assert!(active.iter().any(|key| key.subscription == "fresh"
            && key.key == "sk-fresh-secret"
            && key.models == vec!["model-b".to_string()]));
        assert!(!active.iter().any(|key| key.subscription == "bad"));
    }

    #[tokio::test]
    async fn key_import_replace_uses_normal_invalidation_history() {
        let mock = MockNewApi::start().await;
        let state = test_state(&mock);
        let db = state.db.clone();
        let current = db
            .ingest_key(
                normalized_key("sk-current-secret", "sub", &["model-a"]),
                1_000,
            )
            .unwrap();
        let updated = db
            .ingest_key(
                normalized_key("sk-same-secret", "update", &["model-a"]),
                1_000,
            )
            .unwrap();
        let app = router(state);
        let content = "subscription,models,key,status\n\
sub,model-a,sk-new-secret,active\n\
update,model-b,sk-same-secret,active\n\
newsub,model-a,sk-newsub-secret,active\n";

        let (status, body) = call(
            &app,
            Method::POST,
            "/api/admin/keys/import",
            Some(ADMIN),
            Some(json!({"format": "csv", "content": content, "conflict": "replace"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let data = &body["data"];
        assert_eq!(data["counts"]["new"], 1);
        assert_eq!(data["counts"]["update"], 1);
        assert_eq!(data["counts"]["replaced"], 1);
        assert_eq!(data["counts"]["skipped_conflict"], 0);
        assert_eq!(data["changed"], true);

        let old = db.get_key(current.record.id).unwrap().unwrap();
        assert_eq!(old.status, KeyStatus::Invalidated);
        assert!(old.invalidated_at_ms.is_some());
        let replacement_id = old.replaced_by_id.expect("replacement link");
        let replacement = db.get_key(replacement_id).unwrap().unwrap();
        assert_eq!(replacement.status, KeyStatus::Active);
        assert_eq!(replacement.key, "sk-new-secret");

        let updated_after = db.get_key(updated.record.id).unwrap().unwrap();
        assert_eq!(updated_after.key, "sk-same-secret");
        assert_eq!(updated_after.models, vec!["model-b".to_string()]);
        assert_eq!(updated_after.status, KeyStatus::Active);
    }

    #[tokio::test]
    async fn key_import_restores_record_only_keys_and_escaped_model_names() {
        let mock = MockNewApi::start().await;
        let state = test_state(&mock);
        let db = state.db.clone();
        let app = router(state);
        let content = "subscription,models,key\n\
record-only,,sk-record-secret\n\
model-sub,\"vendor/model\\,beta\",sk-model-secret\n";

        let (status, body) = call(
            &app,
            Method::POST,
            "/api/admin/keys/import",
            Some(ADMIN),
            Some(json!({"format": "csv", "content": content, "conflict": "skip"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["counts"]["new"], 2);
        let active = db.active_keys().unwrap();
        assert_eq!(active.len(), 2);
        let record_only = active
            .iter()
            .find(|key| key.subscription == "record-only")
            .unwrap();
        assert!(record_only.models.is_empty());
        let escaped = active
            .iter()
            .find(|key| key.subscription == "model-sub")
            .unwrap();
        assert_eq!(escaped.models, vec!["vendor/model,beta".to_string()]);
    }

    #[tokio::test]
    async fn key_import_rejects_duplicate_subscriptions_without_writing() {
        let mock = MockNewApi::start().await;
        let state = test_state(&mock);
        let db = state.db.clone();
        db.ingest_key(
            normalized_key("sk-keep-secret", "keep", &["model-a"]),
            1_000,
        )
        .unwrap();
        let app = router(state);
        let content = "subscription,models,key\n\
dup,model-a,sk-one-secret\n\
dup,model-b,sk-two-secret\n";

        for path in ["/api/admin/keys/import/preview", "/api/admin/keys/import"] {
            let mut request = json!({"format": "csv", "content": content});
            if path.ends_with("/import") {
                request["conflict"] = json!("replace");
            }
            let (status, body) = call(&app, Method::POST, path, Some(ADMIN), Some(request)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
            assert_eq!(body["error"]["code"], "duplicate_subscription");
            assert!(!body.to_string().contains("sk-one-secret"));
            assert!(!body.to_string().contains("sk-two-secret"));
        }
        let active = db.active_keys().unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].subscription, "keep");
    }

    #[tokio::test]
    async fn key_import_accepts_files_larger_than_the_default_request_limit() {
        let mock = MockNewApi::start().await;
        let app = router(test_state(&mock));
        let mut content = String::from("subscription,models,key\n");
        for index in 0..3_000 {
            content.push_str(&format!("sub-{index},model-a,sk-key-{index}\n"));
        }
        assert!(content.len() > 64 * 1024);
        let (status, body) = call(
            &app,
            Method::POST,
            "/api/admin/keys/import/preview",
            Some(ADMIN),
            Some(json!({"format": "csv", "content": content})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["total_rows"], 3_000);
        assert_eq!(body["data"]["counts"]["new"], 3_000);
    }
}
