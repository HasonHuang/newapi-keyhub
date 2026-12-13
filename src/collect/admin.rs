use std::collections::HashSet;
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, post, put};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::api::{ApiError, ApiResult, ok};
use crate::collect::auth::{
    NewCollectClient, create_client_with_subscriptions as create_client_record,
    revoke_client as revoke_client_record, rotate_token as rotate_token_record,
};
use crate::collect::batch::{
    BatchCreation, BatchOverrides, NewBatch, create_batch, recompute_batch,
};
use crate::collect::model::{
    BatchStatus, ClientStatus, CollectBatch, CollectBatchSchedule, CollectClient, CollectJob,
    CollectJobItem, CollectSubscription, CollectTrigger, ItemStatus, JobStatus, NewCollectEvent,
};
use crate::collect::scheduler::{FireError, fire_schedule, next_run};
use crate::collect::settings::CollectSettings;
use crate::collect::store::NewCollectBatchSchedule;
use crate::collect::subscription::{
    CollectSubscriptionPatch, validate_client_slug, validate_owned_subscription_name,
    validate_subscription_name,
};
use crate::push::PushSummary;
use crate::state::AppState;

const TOKEN_NOTICE: &str = "此令牌只显示一次。请立即保存。";

/// Settings values in the admin API shape.
#[derive(Clone, Serialize, Deserialize)]
pub struct CollectSettingsView {
    pub enabled: bool,
    #[serde(default)]
    pub allow_new_subscriptions: bool,
    pub poll_timeout_ms: u64,
    pub subscription_timeout_ms: u64,
    pub budget_ms: u64,
    pub max_subscriptions_per_job: u32,
    pub job_deadline_secs: u64,
    pub offline_after_secs: u64,
    pub redeliver_after_secs: u64,
    pub result_grace_secs: u64,
}

impl From<CollectSettings> for CollectSettingsView {
    fn from(value: CollectSettings) -> Self {
        Self {
            enabled: value.enabled,
            allow_new_subscriptions: value.allow_new_subscriptions,
            poll_timeout_ms: value.poll_timeout_ms,
            subscription_timeout_ms: value.subscription_timeout_ms,
            budget_ms: value.budget_ms,
            max_subscriptions_per_job: value.max_subscriptions_per_job,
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
            allow_new_subscriptions: value.allow_new_subscriptions,
            poll_timeout_ms: value.poll_timeout_ms,
            subscription_timeout_ms: value.subscription_timeout_ms,
            budget_ms: value.budget_ms,
            max_subscriptions_per_job: value.max_subscriptions_per_job,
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
    #[serde(default, alias = "subscription_keys")]
    pub subscription_names: Vec<String>,
}

#[derive(Serialize)]
pub struct CollectClientView {
    #[serde(flatten)]
    pub client: CollectClient,
    pub presence: &'static str,
    pub configured_subscription_count: i64,
}

#[derive(Serialize)]
pub struct CollectClientDetail {
    #[serde(flatten)]
    pub client: CollectClient,
    pub token_fingerprint: String,
    pub presence: &'static str,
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
    pub status: Option<String>,
}

#[derive(Deserialize)]
pub struct UpdateSubscriptionRequest {
    pub enabled: Option<bool>,
    pub models: Option<Vec<String>>,
}

#[derive(Deserialize)]
pub struct CreateSubscriptionRequest {
    pub name: String,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Deserialize)]
pub struct CreateBatchRequest {
    pub label: Option<String>,
    pub client_ids: Vec<i64>,
    #[serde(default, alias = "subscription_keys")]
    pub subscription_names: Option<Vec<String>>,
    pub subscription_timeout_ms: Option<u64>,
    pub budget_ms: Option<u64>,
    pub job_deadline_secs: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct ScheduleRequest {
    pub label: Option<String>,
    pub client_ids: Vec<i64>,
    #[serde(default, alias = "subscription_keys")]
    pub subscription_names: Option<Vec<String>>,
    pub subscription_timeout_ms: u64,
    pub budget_ms: u64,
    pub job_deadline_secs: u64,
    pub expression: String,
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[derive(Serialize)]
pub struct ScheduleView {
    #[serde(flatten)]
    pub schedule: CollectBatchSchedule,
    pub next_run_ms: Option<i64>,
}

#[derive(Debug, Deserialize, Default)]
pub struct PushBatchRequest {
    #[serde(default)]
    pub confirm_partial: bool,
}

#[derive(Serialize)]
pub struct SkippedClientView {
    pub client_id: i64,
    pub reason: &'static str,
}

#[derive(Serialize)]
pub struct BatchCreationView {
    pub batch: CollectBatch,
    pub jobs: Vec<CollectJob>,
    pub skipped: Vec<SkippedClientView>,
}

#[derive(Serialize)]
pub struct JobDetailView {
    pub job: CollectJob,
    pub items: Vec<CollectJobItem>,
}

#[derive(Serialize)]
pub struct BatchDetailView {
    pub batch: CollectBatch,
    pub jobs: Vec<JobDetailView>,
}

#[derive(Debug, Deserialize, Default)]
struct BatchListQuery {
    limit: Option<i64>,
    offset: Option<i64>,
}

#[derive(Debug, Deserialize, Default)]
struct EventsQuery {
    limit: Option<i64>,
}

const BATCH_CREATE_LIMIT: usize = 10;
const BATCH_CREATE_WINDOW: Duration = Duration::from_secs(60);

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
            get(get_collect_client)
                .patch(patch_collect_client)
                .delete(delete_collect_client),
        )
        .route(
            "/collect/clients/{id}/rotate-token",
            post(rotate_collect_client_token),
        )
        .route("/collect/clients/{id}/revoke", post(revoke_collect_client))
        .route(
            "/collect/clients/{id}/subscriptions",
            get(list_collect_client_subscriptions).post(create_collect_client_subscription),
        )
        .route(
            "/collect/clients/{id}/subscriptions/{subscription_id}",
            put(update_collect_client_subscription).delete(delete_collect_client_subscription),
        )
        .route(
            "/collect/batches",
            get(list_collect_batches).post(create_collect_batch),
        )
        .route("/collect/batches/{id}", get(get_collect_batch))
        .route("/collect/batches/{id}/retry", post(retry_collect_batch))
        .route("/collect/batches/{id}/cancel", post(cancel_collect_batch))
        .route("/collect/batches/{id}/push", post(push_collect_batch))
        .route(
            "/collect/schedules",
            get(list_collect_schedules).post(create_collect_schedule),
        )
        .route(
            "/collect/schedules/{id}",
            patch(update_collect_schedule).delete(delete_collect_schedule),
        )
        .route("/collect/schedules/{id}/run", post(run_collect_schedule))
        .route("/collect/events", get(list_collect_events))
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
        format!(
            "enabled={} allow_new_subscriptions={}",
            settings.enabled, settings.allow_new_subscriptions
        ),
    )?;
    Ok(ok(CollectSettingsView::from(settings)))
}

async fn list_collect_clients(State(state): State<AppState>) -> ApiResult<Vec<CollectClientView>> {
    let settings = CollectSettings::load(&state.db).map_err(ApiError::internal)?;
    let clients = state
        .db
        .list_collect_clients()
        .map_err(ApiError::internal)?;
    let active: HashSet<i64> = state
        .db
        .collect_client_ids_with_active_job()
        .map_err(ApiError::internal)?
        .into_iter()
        .collect();
    let configured_counts = state
        .db
        .collect_configured_subscription_counts()
        .map_err(ApiError::internal)?;
    let now_ms = crate::now_ms();
    let views = clients
        .into_iter()
        .map(|client| CollectClientView {
            presence: client_presence(
                &client,
                active.contains(&client.id),
                settings.offline_after_secs,
                now_ms,
            ),
            configured_subscription_count: *configured_counts.get(&client.id).unwrap_or(&0),
            client,
        })
        .collect();
    Ok(ok(views))
}

async fn create_collect_client(
    State(state): State<AppState>,
    body: Result<Json<CreateClientRequest>, JsonRejection>,
) -> ApiResult<CreateClientResponse> {
    let request = json_body(body)?;
    validate_client_slug(&request.slug)
        .map_err(|error| ApiError::bad_request(error.to_string()).with_field("slug"))?;
    let name = validate_client_name(&request.name)?;
    let mut subscription_names = Vec::new();
    for subscription_name in &request.subscription_names {
        let subscription_name = subscription_name.trim();
        if subscription_name.is_empty() {
            continue;
        }
        validate_owned_subscription_name(&request.slug, subscription_name).map_err(|error| {
            ApiError::bad_request(error.to_string()).with_field("subscription_names")
        })?;
        if !subscription_names
            .iter()
            .any(|known| known == subscription_name)
        {
            subscription_names.push(subscription_name.to_string());
        }
    }
    if subscription_names.len() > 32 {
        return Err(
            ApiError::bad_request("At most 32 pre-declared subscriptions are allowed.")
                .with_field("subscription_names"),
        );
    }
    let (client, token) = create_client_record(
        &state.db,
        &NewCollectClient {
            slug: request.slug,
            name,
        },
        &subscription_names,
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
) -> ApiResult<CollectClientDetail> {
    let client = state
        .db
        .collect_client(client_id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("Client not found."))?;
    let token_fingerprint = state
        .db
        .collect_client_token_fingerprint(client_id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("Client not found."))?;
    let settings = CollectSettings::load(&state.db).map_err(ApiError::internal)?;
    let has_active_job = state
        .db
        .collect_client_ids_with_active_job()
        .map_err(ApiError::internal)?
        .contains(&client_id);
    let presence = client_presence(
        &client,
        has_active_job,
        settings.offline_after_secs,
        crate::now_ms(),
    );
    Ok(ok(CollectClientDetail {
        client,
        token_fingerprint,
        presence,
    }))
}

async fn patch_collect_client(
    State(state): State<AppState>,
    Path(client_id): Path<i64>,
    body: Result<Json<UpdateClientRequest>, JsonRejection>,
) -> ApiResult<CollectClient> {
    let request = json_body(body)?;
    if request.name.is_none() && request.status.is_none() {
        return Err(ApiError::bad_request("At least one field is required."));
    }
    let name = request
        .name
        .as_deref()
        .map(validate_client_name)
        .transpose()?;
    let status = parse_client_status(request.status.as_deref())?;

    let existing = state
        .db
        .collect_client(client_id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("Client not found."))?;
    if existing.status == ClientStatus::Revoked && status.is_some() {
        return Err(ApiError::conflict(
            "client_revoked",
            "A revoked client cannot change status.",
        ));
    }

    let mut fields = Vec::new();
    if name.is_some() {
        fields.push("name");
    }
    if status.is_some() {
        fields.push("status");
    }

    let client = state
        .db
        .update_collect_client(client_id, name.as_deref(), status, crate::now_ms())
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

async fn list_collect_client_subscriptions(
    State(state): State<AppState>,
    Path(client_id): Path<i64>,
) -> ApiResult<Vec<CollectSubscription>> {
    let client = state
        .db
        .collect_client(client_id)
        .map_err(ApiError::internal)?;
    if client.is_none() {
        return Err(ApiError::not_found("Client not found."));
    }
    let subscriptions = state
        .db
        .list_collect_subscriptions(client_id)
        .map_err(ApiError::internal)?;
    Ok(ok(subscriptions))
}

async fn create_collect_client_subscription(
    State(state): State<AppState>,
    Path(client_id): Path<i64>,
    body: Result<Json<CreateSubscriptionRequest>, JsonRejection>,
) -> ApiResult<Vec<CollectSubscription>> {
    let request = json_body(body)?;
    let name = request.name.trim().to_string();
    let client = state
        .db
        .collect_client(client_id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("Client not found."))?;
    validate_owned_subscription_name(&client.slug, &name)
        .map_err(|error| ApiError::bad_request(error.to_string()).with_field("name"))?;
    state
        .db
        .add_collect_subscription(
            client_id,
            &name,
            &request.models,
            request.enabled,
            crate::now_ms(),
        )
        .map_err(subscription_error)?;
    insert_event(
        &state,
        "subscription_added",
        Some(client_id),
        format!("client={client_id} subscription={name}"),
    )?;
    let subscriptions = state
        .db
        .list_collect_subscriptions(client_id)
        .map_err(ApiError::internal)?;
    Ok(ok(subscriptions))
}

async fn update_collect_client_subscription(
    State(state): State<AppState>,
    Path((client_id, subscription_id)): Path<(i64, i64)>,
    body: Result<Json<UpdateSubscriptionRequest>, JsonRejection>,
) -> ApiResult<Vec<CollectSubscription>> {
    let request = json_body(body)?;
    if request.enabled.is_none() && request.models.is_none() {
        return Err(ApiError::bad_request("At least one field is required."));
    }
    let patch = CollectSubscriptionPatch {
        enabled: request.enabled,
        models: request.models,
    };
    let subscription_name = state
        .db
        .list_collect_subscriptions(client_id)
        .map_err(ApiError::internal)?
        .into_iter()
        .find(|subscription| subscription.id == subscription_id)
        .map(|subscription| subscription.name);
    state
        .db
        .update_collect_subscription(client_id, subscription_id, &patch, crate::now_ms())
        .map_err(subscription_error)?;
    insert_event(
        &state,
        "subscription_updated",
        Some(client_id),
        format!(
            "client={client_id} subscription={}",
            subscription_name.unwrap_or_else(|| subscription_id.to_string())
        ),
    )?;
    let subscriptions = state
        .db
        .list_collect_subscriptions(client_id)
        .map_err(ApiError::internal)?;
    Ok(ok(subscriptions))
}

async fn delete_collect_client_subscription(
    State(state): State<AppState>,
    Path((client_id, subscription_id)): Path<(i64, i64)>,
) -> ApiResult<Vec<CollectSubscription>> {
    let subscription_name = state
        .db
        .list_collect_subscriptions(client_id)
        .map_err(ApiError::internal)?
        .into_iter()
        .find(|subscription| subscription.id == subscription_id)
        .map(|subscription| subscription.name);
    let deleted = state
        .db
        .delete_collect_subscription(client_id, subscription_id)
        .map_err(ApiError::internal)?;
    if !deleted {
        return Err(ApiError::not_found("Subscription not found."));
    }
    insert_event(
        &state,
        "subscription_deleted",
        Some(client_id),
        format!(
            "client={client_id} subscription={}",
            subscription_name.unwrap_or_else(|| subscription_id.to_string())
        ),
    )?;
    let subscriptions = state
        .db
        .list_collect_subscriptions(client_id)
        .map_err(ApiError::internal)?;
    Ok(ok(subscriptions))
}

async fn delete_collect_client(
    State(state): State<AppState>,
    Path(client_id): Path<i64>,
) -> ApiResult<serde_json::Value> {
    if state
        .db
        .collect_client_has_active_job(client_id)
        .map_err(ApiError::internal)?
    {
        return Err(ApiError::conflict(
            "client_busy",
            "A client with an active job cannot be deleted. Cancel the batch first.",
        ));
    }
    let batch_ids = state
        .db
        .collect_client_batch_ids(client_id)
        .map_err(ApiError::internal)?;
    let deleted = match state.db.delete_collect_client(client_id) {
        Ok(deleted) => deleted,
        Err(error) if error.to_string().contains("client_busy") => {
            return Err(ApiError::conflict(
                "client_busy",
                "A client with an active job cannot be deleted. Cancel the batch first.",
            ));
        }
        Err(error) => return Err(ApiError::internal(error)),
    };
    if !deleted {
        return Err(ApiError::not_found("Client not found."));
    }
    let now_ms = crate::now_ms();
    for batch_id in batch_ids {
        let Some(batch) = state
            .db
            .collect_batch(batch_id)
            .map_err(ApiError::internal)?
        else {
            continue;
        };
        if matches!(batch.status, BatchStatus::Canceled | BatchStatus::Expired) {
            continue;
        }
        recompute_batch(&state.db, batch_id, now_ms).map_err(ApiError::internal)?;
    }
    insert_event(
        &state,
        "client_deleted",
        None,
        format!("client={client_id}"),
    )?;
    Ok(ok(json!({"deleted": true})))
}

fn validate_selected_subscription_names(
    db: &crate::store::Db,
    client_ids: &[i64],
    names: Option<&Vec<String>>,
) -> Result<Option<Vec<String>>, ApiError> {
    let Some(names) = names else {
        return Ok(None);
    };
    let mut allowed = HashSet::new();
    for client_id in client_ids {
        if let Some(client) = db.collect_client(*client_id).map_err(ApiError::internal)? {
            allowed.insert(client.slug);
        }
    }
    let mut cleaned = Vec::new();
    for raw in names {
        let name = raw.trim();
        if name.is_empty() {
            continue;
        }
        validate_subscription_name(name).map_err(|error| {
            ApiError::bad_request(error.to_string()).with_field("subscription_names")
        })?;
        let Some((slug, _)) = name.split_once('/') else {
            return Err(
                ApiError::bad_request("Subscription names must include a client slug.")
                    .with_field("subscription_names"),
            );
        };
        if !allowed.contains(slug) {
            return Err(ApiError::bad_request(
                "Subscription names must belong to the selected clients.",
            )
            .with_field("subscription_names"));
        }
        if !cleaned.iter().any(|known| known == name) {
            cleaned.push(name.to_string());
        }
    }
    Ok((!cleaned.is_empty()).then_some(cleaned))
}

async fn create_collect_batch(
    State(state): State<AppState>,
    body: Result<Json<CreateBatchRequest>, JsonRejection>,
) -> ApiResult<BatchCreationView> {
    let request = json_body(body)?;
    if request.client_ids.is_empty() {
        return Err(ApiError::bad_request("client_ids must not be empty.").with_field("client_ids"));
    }
    if request.client_ids.len() > 1000 {
        return Err(
            ApiError::bad_request("At most 1000 client ids are allowed.").with_field("client_ids"),
        );
    }
    let overrides = validate_batch_overrides(&request)?;
    let label = validate_batch_label(request.label)?;
    let subscription_names = validate_selected_subscription_names(
        &state.db,
        &request.client_ids,
        request.subscription_names.as_ref(),
    )?;
    check_batch_rate_limit(&state)?;
    let settings = CollectSettings::load(&state.db).map_err(ApiError::internal)?;
    let creation = create_batch(
        &state.db,
        &NewBatch {
            label,
            client_ids: request.client_ids,
            subscription_names,
            trigger: CollectTrigger::Manual,
            parent_batch_id: None,
            schedule_id: None,
            requested_by: Some("admin".to_string()),
            overrides,
        },
        &settings,
        crate::now_ms(),
    )
    .map_err(ApiError::internal)?;
    notify_jobs(&state, &creation);
    insert_batch_event(
        &state,
        "batch_created_manual",
        creation.batch.id,
        format!(
            "clients={} skipped={}",
            creation.jobs.len(),
            creation.skipped.len()
        ),
    )?;
    Ok(ok(batch_creation_view(creation)))
}

async fn list_collect_batches(
    State(state): State<AppState>,
    Query(query): Query<BatchListQuery>,
) -> ApiResult<serde_json::Value> {
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let offset = query.offset.unwrap_or(0).max(0);
    let items = state
        .db
        .list_collect_batches_page(limit as usize, offset as usize)
        .map_err(ApiError::internal)?;
    let total = state
        .db
        .count_collect_batches()
        .map_err(ApiError::internal)?;
    Ok(ok(json!({
        "items": items,
        "total": total,
        "limit": limit,
        "offset": offset,
    })))
}

async fn get_collect_batch(
    State(state): State<AppState>,
    Path(batch_id): Path<i64>,
) -> ApiResult<BatchDetailView> {
    let batch = load_batch(&state, batch_id)?;
    let jobs = state
        .db
        .collect_batch_jobs(batch_id)
        .map_err(ApiError::internal)?;
    let mut details = Vec::with_capacity(jobs.len());
    for job in jobs {
        let items = state
            .db
            .collect_job_items(job.id)
            .map_err(ApiError::internal)?;
        details.push(JobDetailView { job, items });
    }
    Ok(ok(BatchDetailView {
        batch,
        jobs: details,
    }))
}

async fn retry_collect_batch(
    State(state): State<AppState>,
    Path(batch_id): Path<i64>,
) -> ApiResult<BatchCreationView> {
    let parent = load_batch(&state, batch_id)?;
    let jobs = state
        .db
        .collect_batch_jobs(batch_id)
        .map_err(ApiError::internal)?;
    let retryable: HashSet<i64> = jobs
        .iter()
        .filter(|job| {
            matches!(
                job.status,
                JobStatus::Failed | JobStatus::Expired | JobStatus::Partial
            )
        })
        .map(|job| job.client_id)
        .collect();
    if retryable.is_empty() {
        return Err(ApiError::conflict(
            "no_retryable_clients",
            "The batch has no failed, partial, or expired clients.",
        ));
    }
    let client_ids: Vec<i64> = state
        .db
        .collect_batch_job_client_ids(batch_id)
        .map_err(ApiError::internal)?
        .into_iter()
        .filter(|client_id| retryable.contains(client_id))
        .collect();
    // A partial job keeps its successful subscriptions. Retry only the
    // subscriptions that did not succeed.
    let mut retry_subscriptions: std::collections::BTreeSet<String> =
        std::collections::BTreeSet::new();
    for job in jobs.iter().filter(|job| retryable.contains(&job.client_id)) {
        if job.status == JobStatus::Partial {
            let items = state
                .db
                .collect_job_items(job.id)
                .map_err(ApiError::internal)?;
            for subscription in &job.requested_subscriptions {
                let succeeded = items.iter().any(|item| {
                    item.name == subscription.name && item.status == ItemStatus::Success
                });
                if !succeeded {
                    retry_subscriptions.insert(subscription.name.clone());
                }
            }
        } else {
            for subscription in &job.requested_subscriptions {
                retry_subscriptions.insert(subscription.name.clone());
            }
        }
    }
    let subscription_names =
        (!retry_subscriptions.is_empty()).then(|| retry_subscriptions.into_iter().collect());
    check_batch_rate_limit(&state)?;
    let settings = CollectSettings::load(&state.db).map_err(ApiError::internal)?;
    let creation = create_batch(
        &state.db,
        &NewBatch {
            label: parent.label.clone(),
            client_ids,
            subscription_names,
            trigger: CollectTrigger::Retry,
            parent_batch_id: Some(parent.id),
            schedule_id: parent.schedule_id,
            requested_by: Some("admin".to_string()),
            overrides: BatchOverrides {
                subscription_timeout_ms: Some(parent.subscription_timeout_ms),
                budget_ms: Some(parent.budget_ms),
                job_deadline_secs: Some(parent.job_deadline_secs),
            },
        },
        &settings,
        crate::now_ms(),
    )
    .map_err(ApiError::internal)?;
    notify_jobs(&state, &creation);
    insert_batch_event(
        &state,
        "batch_retried",
        creation.batch.id,
        format!("parent={}", parent.id),
    )?;
    Ok(ok(batch_creation_view(creation)))
}

async fn cancel_collect_batch(
    State(state): State<AppState>,
    Path(batch_id): Path<i64>,
) -> ApiResult<CollectBatch> {
    load_batch(&state, batch_id)?;
    state
        .db
        .cancel_collect_batch(batch_id, crate::now_ms())
        .map_err(batch_cancel_error)?;
    insert_batch_event(&state, "batch_canceled", batch_id, String::new())?;
    let batch = load_batch(&state, batch_id)?;
    Ok(ok(batch))
}

async fn push_collect_batch(
    State(state): State<AppState>,
    Path(batch_id): Path<i64>,
    body: Result<Json<PushBatchRequest>, JsonRejection>,
) -> ApiResult<PushSummary> {
    let request = json_body(body)?;
    push_batch(&state, batch_id, request.confirm_partial).await
}

/// Push all current active keys for one batch.
///
/// The batch status gates the push. A `partial` batch needs
/// `confirm_partial`. The push itself does not filter keys by batch.
pub(crate) async fn push_batch(
    state: &AppState,
    batch_id: i64,
    confirm_partial: bool,
) -> ApiResult<PushSummary> {
    let batch = load_batch(state, batch_id)?;
    match batch.status {
        BatchStatus::Success => {}
        BatchStatus::Partial => {
            if !confirm_partial {
                return Err(ApiError::conflict(
                    "confirm_partial_required",
                    "Set confirm_partial=true to push a partial batch.",
                ));
            }
        }
        BatchStatus::Failed | BatchStatus::Canceled | BatchStatus::Expired => {
            return Err(ApiError::conflict(
                "batch_not_pushable",
                "This batch cannot be pushed.",
            ));
        }
        BatchStatus::Queued | BatchStatus::Running => {
            return Err(ApiError::conflict(
                "batch_not_finished",
                "This batch is not finished.",
            ));
        }
    }
    let summary = crate::api::run_manual_push_summary(state).await?;
    state
        .db
        .set_collect_batch_push_run(batch.id, summary.run.id)
        .map_err(ApiError::internal)?;
    insert_batch_event(
        state,
        "batch_pushed",
        batch.id,
        format!(
            "push_run={} status={}",
            summary.run.id,
            summary.run.status.as_str()
        ),
    )?;
    Ok(ok(summary))
}

async fn list_collect_schedules(State(state): State<AppState>) -> ApiResult<serde_json::Value> {
    let schedules = state
        .db
        .list_collect_batch_schedules()
        .map_err(ApiError::internal)?;
    let items: Vec<ScheduleView> = schedules.into_iter().map(schedule_view).collect();
    Ok(ok(json!({"items": items})))
}

async fn create_collect_schedule(
    State(state): State<AppState>,
    body: Result<Json<ScheduleRequest>, JsonRejection>,
) -> ApiResult<ScheduleView> {
    let request = json_body(body)?;
    let input = validate_schedule_request(&state, &request, request.enabled.unwrap_or(true))?;
    let schedule = state
        .db
        .create_collect_batch_schedule(&input, crate::now_ms())
        .map_err(store_error)?;
    insert_event(
        &state,
        "schedule_created",
        None,
        format!(
            "schedule={} expression={}",
            schedule.id, schedule.expression
        ),
    )?;
    Ok(ok(schedule_view(schedule)))
}

async fn update_collect_schedule(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    body: Result<Json<ScheduleRequest>, JsonRejection>,
) -> ApiResult<ScheduleView> {
    let request = json_body(body)?;
    let existing = state
        .db
        .collect_batch_schedule(id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("Schedule not found."))?;
    let enabled = request.enabled.unwrap_or(existing.enabled);
    let input = validate_schedule_request(&state, &request, enabled)?;
    let schedule = state
        .db
        .update_collect_batch_schedule(id, &input, crate::now_ms())
        .map_err(store_error)?
        .ok_or_else(|| ApiError::not_found("Schedule not found."))?;
    insert_event(
        &state,
        "schedule_updated",
        None,
        format!(
            "schedule={} expression={}",
            schedule.id, schedule.expression
        ),
    )?;
    Ok(ok(schedule_view(schedule)))
}

async fn delete_collect_schedule(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> ApiResult<serde_json::Value> {
    if !state
        .db
        .delete_collect_batch_schedule(id)
        .map_err(ApiError::internal)?
    {
        return Err(ApiError::not_found("Schedule not found."));
    }
    insert_event(&state, "schedule_deleted", None, format!("schedule={id}"))?;
    Ok(ok(json!({"deleted": true})))
}

async fn run_collect_schedule(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> ApiResult<BatchCreationView> {
    let schedule = state
        .db
        .collect_batch_schedule(id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("Schedule not found."))?;
    let settings = CollectSettings::load(&state.db).map_err(ApiError::internal)?;
    if !settings.enabled {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "collect_disabled",
            "Collect is disabled.",
        ));
    }
    check_batch_rate_limit(&state)?;
    let creation = fire_schedule(
        &state.db,
        &state.collect_hub,
        &schedule,
        &settings,
        crate::now_ms(),
    )
    .map_err(|error| match error {
        FireError::PreviousBatchRunning => ApiError::new(
            StatusCode::CONFLICT,
            "previous_batch_running",
            "The previous scheduled batch is still running.",
        ),
        FireError::Create(error) => {
            tracing::error!(%error, "scheduled collect run failed");
            ApiError::internal("collect schedule failed")
        }
    })?;
    insert_batch_event(
        &state,
        "schedule_run",
        creation.batch.id,
        format!("schedule={id}"),
    )?;
    Ok(ok(batch_creation_view(creation)))
}

fn schedule_view(schedule: CollectBatchSchedule) -> ScheduleView {
    let next_run_ms = if schedule.enabled {
        next_run(&schedule.expression, &chrono::Local::now()).map(|next| next.timestamp_millis())
    } else {
        None
    };
    ScheduleView {
        schedule,
        next_run_ms,
    }
}

fn validate_schedule_request(
    state: &AppState,
    request: &ScheduleRequest,
    enabled: bool,
) -> Result<NewCollectBatchSchedule, ApiError> {
    use crate::collect::settings::{
        BUDGET_MS_RANGE, JOB_DEADLINE_SECS_RANGE, SUBSCRIPTION_TIMEOUT_MS_RANGE,
    };

    let label = validate_batch_label(request.label.clone())?;
    if request.client_ids.is_empty() {
        return Err(ApiError::bad_request("client_ids must not be empty.").with_field("client_ids"));
    }
    if request.client_ids.len() > 1000 {
        return Err(
            ApiError::bad_request("At most 1000 client ids are allowed.").with_field("client_ids"),
        );
    }
    for client_id in &request.client_ids {
        if state
            .db
            .collect_client(*client_id)
            .map_err(ApiError::internal)?
            .is_none()
        {
            return Err(
                ApiError::bad_request(format!("Client {client_id} does not exist."))
                    .with_field("client_ids"),
            );
        }
    }

    let subscription_names = validate_selected_subscription_names(
        &state.db,
        &request.client_ids,
        request.subscription_names.as_ref(),
    )?;

    if !SUBSCRIPTION_TIMEOUT_MS_RANGE.contains(&request.subscription_timeout_ms) {
        return Err(
            ApiError::bad_request("subscription_timeout_ms must be in 1..=30000.")
                .with_field("subscription_timeout_ms"),
        );
    }
    if !BUDGET_MS_RANGE.contains(&request.budget_ms) {
        return Err(
            ApiError::bad_request("budget_ms must be in 1000..=300000.").with_field("budget_ms")
        );
    }
    if !JOB_DEADLINE_SECS_RANGE.contains(&request.job_deadline_secs) {
        return Err(
            ApiError::bad_request("job_deadline_secs must be in 60..=4200.")
                .with_field("job_deadline_secs"),
        );
    }
    if next_run(&request.expression, &chrono::Local::now()).is_none() {
        return Err(
            ApiError::bad_request("expression must be a valid cron expression.")
                .with_field("expression"),
        );
    }

    Ok(NewCollectBatchSchedule {
        label,
        client_ids: request.client_ids.clone(),
        subscription_names,
        subscription_timeout_ms: request.subscription_timeout_ms,
        budget_ms: request.budget_ms,
        job_deadline_secs: request.job_deadline_secs,
        expression: request.expression.trim().to_string(),
        enabled,
    })
}

async fn list_collect_events(
    State(state): State<AppState>,
    Query(query): Query<EventsQuery>,
) -> ApiResult<serde_json::Value> {
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let events = state
        .db
        .list_collect_events(limit as usize)
        .map_err(ApiError::internal)?;
    Ok(ok(json!({"items": events})))
}

fn load_batch(state: &AppState, batch_id: i64) -> Result<CollectBatch, ApiError> {
    state
        .db
        .collect_batch(batch_id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("Batch not found."))
}

fn batch_creation_view(creation: BatchCreation) -> BatchCreationView {
    BatchCreationView {
        batch: creation.batch,
        jobs: creation.jobs,
        skipped: creation
            .skipped
            .into_iter()
            .map(|skipped| SkippedClientView {
                client_id: skipped.client_id,
                reason: skipped.reason,
            })
            .collect(),
    }
}

fn notify_jobs(state: &AppState, creation: &BatchCreation) {
    for job in &creation.jobs {
        state.collect_hub.notify(job.client_id);
    }
}

fn check_batch_rate_limit(state: &AppState) -> Result<(), ApiError> {
    if !state
        .batch_create_limiter
        .allow(0, BATCH_CREATE_LIMIT, BATCH_CREATE_WINDOW)
    {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Too many batch creation requests. Try again later.",
        ));
    }
    Ok(())
}

fn validate_batch_overrides(request: &CreateBatchRequest) -> Result<BatchOverrides, ApiError> {
    use crate::collect::settings::{
        BUDGET_MS_RANGE, JOB_DEADLINE_SECS_RANGE, SUBSCRIPTION_TIMEOUT_MS_RANGE,
    };

    if let Some(value) = request.subscription_timeout_ms
        && !SUBSCRIPTION_TIMEOUT_MS_RANGE.contains(&value)
    {
        return Err(
            ApiError::bad_request("subscription_timeout_ms must be in 1..=30000.")
                .with_field("subscription_timeout_ms"),
        );
    }
    if let Some(value) = request.budget_ms
        && !BUDGET_MS_RANGE.contains(&value)
    {
        return Err(
            ApiError::bad_request("budget_ms must be in 1000..=300000.").with_field("budget_ms")
        );
    }
    if let Some(value) = request.job_deadline_secs
        && !JOB_DEADLINE_SECS_RANGE.contains(&value)
    {
        return Err(
            ApiError::bad_request("job_deadline_secs must be in 60..=4200.")
                .with_field("job_deadline_secs"),
        );
    }
    Ok(BatchOverrides {
        subscription_timeout_ms: request.subscription_timeout_ms,
        budget_ms: request.budget_ms,
        job_deadline_secs: request.job_deadline_secs,
    })
}

fn validate_batch_label(raw: Option<String>) -> Result<Option<String>, ApiError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let label = raw.trim();
    if label.is_empty() {
        return Ok(None);
    }
    if label.chars().count() > 100 || label.chars().any(char::is_control) {
        return Err(ApiError::bad_request(
            "Label must be 1-100 characters without control characters.",
        )
        .with_field("label"));
    }
    Ok(Some(label.to_string()))
}

fn insert_batch_event(
    state: &AppState,
    kind: &str,
    batch_id: i64,
    detail: String,
) -> Result<(), ApiError> {
    state
        .db
        .insert_collect_event(&NewCollectEvent {
            at_ms: crate::now_ms(),
            actor: "admin".to_string(),
            kind: kind.to_string(),
            severity: "info".to_string(),
            client_id: None,
            batch_id: Some(batch_id),
            job_id: None,
            detail,
        })
        .map_err(ApiError::internal)?;
    Ok(())
}

fn batch_cancel_error(error: anyhow::Error) -> ApiError {
    let text = error.to_string();
    if text.contains("不存在") {
        ApiError::not_found(text)
    } else if text.contains("不能取消") {
        ApiError::conflict("batch_not_cancelable", text)
    } else {
        ApiError::internal(text)
    }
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

/// A client is stale before it is offline. The spec sets this value.
const STALE_AFTER_SECS: i64 = 120;

/// One client presence value for the admin UI.
fn client_presence(
    client: &CollectClient,
    has_active_job: bool,
    offline_after_secs: u64,
    now_ms: i64,
) -> &'static str {
    if has_active_job {
        return "collecting";
    }
    let Some(last_seen_ms) = client.last_seen_ms else {
        return "offline";
    };
    let age_ms = now_ms.saturating_sub(last_seen_ms);
    if age_ms > offline_after_secs as i64 * 1_000 {
        "offline"
    } else if age_ms > STALE_AFTER_SECS * 1_000 {
        "stale"
    } else {
        "online"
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

fn subscription_error(error: anyhow::Error) -> ApiError {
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
    use std::time::{Duration, Instant};

    use axum::Router;
    use axum::body::Body;
    use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
    use axum::http::{Method, Request, StatusCode};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::client_presence;

    use crate::collect::auth::{
        NewCollectClient, authenticate, create_client as create_client_record,
    };
    use crate::collect::batch::{
        BatchCreation, BatchOverrides, NewBatch, create_batch, recompute_batch,
    };
    use crate::collect::model::{
        BatchStatus, CollectTrigger, ItemStatus, JobStatus, NewCollectEvent, RequestedSubscription,
    };
    use crate::collect::settings::CollectSettings;
    use crate::collect::subscription::CollectSubscriptionPatch;
    use crate::config::Config;
    use crate::credentials;
    use crate::state::AppState;
    use crate::store::{Db, SETTING_NEWAPI_HOST, SETTING_NEWAPI_TOKEN};

    const ADMIN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const CLIENTS: &str = "/api/admin/collect/clients";
    const SETTINGS: &str = "/api/admin/collect/settings";
    const BATCHES: &str = "/api/admin/collect/batches";
    const SCHEDULES: &str = "/api/admin/collect/schedules";
    const COLLECT_EVENTS: &str = "/api/admin/collect/events";

    fn test_state() -> AppState {
        let db = Db::in_memory().unwrap();
        db.set_setting(
            credentials::SETTING_ADMIN_TOKEN_HASH,
            &credentials::hash_token(ADMIN),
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

    fn test_state_collect() -> AppState {
        let state = test_state();
        state.db.set_setting("collect_enabled", "true").unwrap();
        state
    }

    fn configure_newapi(state: &AppState) {
        state
            .db
            .set_setting(SETTING_NEWAPI_HOST, "http://127.0.0.1:1")
            .unwrap();
        state.db.set_setting(SETTING_NEWAPI_TOKEN, "token").unwrap();
    }

    fn seed_subscription(db: &Db, client_id: i64, local_name: &str) -> i64 {
        let client = db.collect_client(client_id).unwrap().unwrap();
        let name = format!("{}/{local_name}", client.slug);
        db.upsert_collect_subscriptions(client_id, std::slice::from_ref(&name), 2_000)
            .unwrap();
        db.list_collect_subscriptions(client_id)
            .unwrap()
            .into_iter()
            .find(|subscription| subscription.name == name)
            .unwrap()
            .id
    }

    fn enable_subscription(db: &Db, client_id: i64, local_name: &str) {
        let subscription_id = seed_subscription(db, client_id, local_name);
        db.update_collect_subscription(
            client_id,
            subscription_id,
            &CollectSubscriptionPatch {
                enabled: Some(true),
                models: Some(vec!["m".into()]),
            },
            2_000,
        )
        .unwrap();
    }

    fn manual_batch(client_ids: Vec<i64>) -> NewBatch {
        NewBatch {
            label: None,
            client_ids,
            subscription_names: None,
            trigger: CollectTrigger::Manual,
            parent_batch_id: None,
            schedule_id: None,
            requested_by: Some("admin".into()),
            overrides: BatchOverrides::default(),
        }
    }

    /// Create one partial batch. The first client succeeds and the second
    /// client fails. Jobs are ordered by client id.
    fn partial_batch(db: &Db, first: i64, second: i64) -> BatchCreation {
        let mut creation = create_batch(
            db,
            &manual_batch(vec![first, second]),
            &CollectSettings::default(),
            5_000,
        )
        .unwrap();
        db.finish_collect_job(creation.jobs[0].id, JobStatus::Succeeded, 6_000)
            .unwrap();
        db.finish_collect_job(creation.jobs[1].id, JobStatus::Failed, 6_000)
            .unwrap();
        creation.batch = recompute_batch(db, creation.batch.id, 7_000).unwrap();
        creation
    }

    /// Finish all jobs of one batch with success and recompute it.
    fn mark_batch_success(db: &Db, creation: &BatchCreation) {
        for job in &creation.jobs {
            db.finish_collect_job(job.id, JobStatus::Succeeded, 6_000)
                .unwrap();
        }
        recompute_batch(db, creation.batch.id, 7_000).unwrap();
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
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"{"protocol":2,"action":"poll","timeout_ms":0}"#,
            ))
            .unwrap();
        app.clone().oneshot(request).await.unwrap().status()
    }

    fn settings_body(enabled: bool) -> Value {
        json!({
            "enabled": enabled,
            "poll_timeout_ms": 25_000,
            "subscription_timeout_ms": 5_000,
            "budget_ms": 60_000,
            "max_subscriptions_per_job": 8,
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
                .contains("只显示一次")
        );
        assert!(body["data"]["client"].get("token_hash").is_none());
        assert!(authenticate(&db, token).unwrap().is_some());
    }

    #[tokio::test]
    async fn create_client_predeclares_subscriptions() {
        let state = test_state();
        let db = state.db.clone();
        let app = crate::api::router(state);

        let (status, body, _) = call(
            &app,
            Method::POST,
            CLIENTS,
            Some(json!({
                "slug": "cli_a",
                "name": "A",
                "subscription_names": ["cli_a/claude", "cli_a/codex"],
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let client_id = body["data"]["client"]["id"].as_i64().unwrap();

        let (status, body, _) = call(
            &app,
            Method::GET,
            &format!("{CLIENTS}/{client_id}/subscriptions"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let subscriptions = body["data"].as_array().unwrap();
        assert_eq!(subscriptions.len(), 2);
        assert!(
            subscriptions
                .iter()
                .all(|subscription| subscription["enabled"] == false)
        );
        assert!(
            subscriptions
                .iter()
                .all(|subscription| subscription["available"] == false)
        );
        assert_eq!(subscriptions[0]["name"], "cli_a/claude");
        assert_eq!(subscriptions[1]["name"], "cli_a/codex");

        db.upsert_collect_subscriptions(
            client_id,
            &["cli_a/claude".into(), "cli_a/codex".into()],
            10,
        )
        .unwrap();
        let subscriptions = db.list_collect_subscriptions(client_id).unwrap();
        assert!(
            subscriptions
                .iter()
                .all(|subscription| subscription.available)
        );
        assert!(
            subscriptions
                .iter()
                .all(|subscription| !subscription.enabled)
        );
    }

    #[tokio::test]
    async fn client_list_and_detail_report_presence() {
        let state = test_state();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        db.touch_collect_client_seen(client_id, crate::now_ms())
            .unwrap();
        let app = crate::api::router(state);

        let (status, body, _) = call(&app, Method::GET, CLIENTS, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["data"][0]["presence"], "online");

        let (status, body, _) =
            call(&app, Method::GET, &format!("{CLIENTS}/{client_id}"), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["data"]["presence"], "online");
    }

    #[test]
    fn presence_uses_active_job_and_last_seen_age() {
        let state = test_state();
        let (client_id, _) = seed_client(&state.db, "cli_a", "A");
        let mut client = state.db.collect_client(client_id).unwrap().unwrap();
        client.last_seen_ms = Some(10_000);

        assert_eq!(client_presence(&client, false, 180, 10_000), "online");
        assert_eq!(
            client_presence(&client, false, 180, 10_000 + 120_001),
            "stale"
        );
        assert_eq!(
            client_presence(&client, false, 180, 10_000 + 180_001),
            "offline"
        );
        assert_eq!(
            client_presence(&client, false, 60, 10_000 + 61_000),
            "offline"
        );
        assert_eq!(
            client_presence(&client, true, 180, 10_000 + 999_999),
            "collecting"
        );

        client.last_seen_ms = None;
        assert_eq!(client_presence(&client, false, 180, 10_000), "offline");
    }

    #[tokio::test]
    async fn client_list_reports_configured_subscription_count() {
        let state = test_state();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        let app = crate::api::router(state);

        let (status, body, _) = call(&app, Method::GET, CLIENTS, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["data"][0]["configured_subscription_count"], 0);

        enable_subscription(&db, client_id, "x");
        let (status, body, _) = call(&app, Method::GET, CLIENTS, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["data"][0]["configured_subscription_count"], 1);

        db.mark_all_collect_subscriptions_unavailable(client_id, 10)
            .unwrap();
        let (status, body, _) = call(&app, Method::GET, CLIENTS, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["data"][0]["configured_subscription_count"], 1);
    }

    #[tokio::test]
    async fn client_detail_shows_token_fingerprint_only() {
        let state = test_state();
        let db = state.db.clone();
        let app = crate::api::router(state);
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        let expected: String = db
            .with_conn(|conn| {
                Ok(conn.query_row(
                    "SELECT substr(token_hash, 1, 8) FROM collect_clients WHERE id = ?1",
                    [client_id],
                    |row| row.get(0),
                )?)
            })
            .unwrap();

        let (status, body, raw) =
            call(&app, Method::GET, &format!("{CLIENTS}/{client_id}"), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["data"]["token_fingerprint"], expected);
        assert_eq!(body["data"]["token_fingerprint"].as_str().unwrap().len(), 8);
        assert!(!raw.contains("token_hash"), "{raw}");

        let (_, _, raw) = call(&app, Method::GET, CLIENTS, None).await;
        assert!(!raw.contains("token_fingerprint"), "{raw}");
    }

    #[tokio::test]
    async fn enable_subscription_requires_models() {
        let state = test_state();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        let subscription_id = seed_subscription(&db, client_id, "a");
        let app = crate::api::router(state);

        let path = format!("{CLIENTS}/{client_id}/subscriptions/{subscription_id}");
        let (status, body, _) =
            call(&app, Method::PUT, &path, Some(json!({"enabled": true}))).await;

        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let row = db
            .list_collect_subscriptions(client_id)
            .unwrap()
            .into_iter()
            .find(|row| row.id == subscription_id)
            .unwrap();
        assert!(!row.enabled);
    }

    #[tokio::test]
    async fn subscription_enable_with_empty_models_returns_400() {
        let state = test_state();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        let subscription_id = seed_subscription(&db, client_id, "a");
        let app = crate::api::router(state);

        let path = format!("{CLIENTS}/{client_id}/subscriptions/{subscription_id}");
        let (status, body, _) = call(
            &app,
            Method::PUT,
            &path,
            Some(json!({"enabled": true, "models": []})),
        )
        .await;

        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let row = db
            .list_collect_subscriptions(client_id)
            .unwrap()
            .into_iter()
            .find(|row| row.id == subscription_id)
            .unwrap();
        assert!(!row.enabled);
    }

    #[tokio::test]
    async fn subscription_models_are_validated_and_deduplicated() {
        let state = test_state();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        let subscription_id = seed_subscription(&db, client_id, "a");
        let app = crate::api::router(state);
        let path = format!("{CLIENTS}/{client_id}/subscriptions/{subscription_id}");

        let too_many: Vec<String> = (0..33).map(|index| format!("m{index}")).collect();
        let (status, _, body) = call(
            &app,
            Method::PUT,
            &path,
            Some(json!({ "models": too_many })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("model"), "{body}");

        let (status, _, body) = call(
            &app,
            Method::PUT,
            &path,
            Some(json!({ "models": ["m".repeat(257)] })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("model"), "{body}");

        let (status, _, body) = call(
            &app,
            Method::PUT,
            &path,
            Some(json!({ "models": ["bad\u{1}"] })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("model"), "{body}");

        let (status, _, body) = call(
            &app,
            Method::PUT,
            &path,
            Some(json!({ "models": ["m1", "m1", " m2 "] })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let row = db
            .list_collect_subscriptions(client_id)
            .unwrap()
            .into_iter()
            .find(|row| row.id == subscription_id)
            .unwrap();
        assert_eq!(row.models, vec!["m1".to_string(), "m2".to_string()]);
    }

    #[tokio::test]
    async fn create_and_delete_subscription_endpoints_work() {
        let state = test_state();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        let app = crate::api::router(state);

        let (status, body, _) = call(
            &app,
            Method::POST,
            &format!("{CLIENTS}/{client_id}/subscriptions"),
            Some(json!({
                "name": "cli_a/console",
                "models": ["m1", "m2"],
                "enabled": false,
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let subscriptions = body["data"].as_array().unwrap();
        assert_eq!(subscriptions.len(), 1);
        assert_eq!(subscriptions[0]["name"], "cli_a/console");
        assert_eq!(subscriptions[0]["available"], false);
        assert_eq!(subscriptions[0]["enabled"], false);
        assert_eq!(subscriptions[0]["models"], json!(["m1", "m2"]));
        let subscription_id = subscriptions[0]["id"].as_i64().unwrap();

        let (status, body, _) = call(
            &app,
            Method::PUT,
            &format!("{CLIENTS}/{client_id}/subscriptions/{subscription_id}"),
            Some(json!({"enabled": true})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["data"][0]["enabled"], true);

        let (status, body, _) = call(
            &app,
            Method::DELETE,
            &format!("{CLIENTS}/{client_id}/subscriptions/{subscription_id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body["data"].as_array().unwrap().is_empty());
        let events = db.list_collect_events(20).unwrap();
        assert!(events.iter().any(|event| {
            event.kind == "subscription_updated" && event.detail.contains("cli_a/console")
        }));
        assert!(events.iter().any(|event| {
            event.kind == "subscription_deleted" && event.detail.contains("cli_a/console")
        }));
    }

    #[tokio::test]
    async fn create_client_rejects_legacy_short_subscription_keys() {
        let state = test_state();
        let app = crate::api::router(state);

        let (status, body, _) = call(
            &app,
            Method::POST,
            CLIENTS,
            Some(json!({
                "slug": "cli_a",
                "name": "A",
                "subscription_keys": ["console"],
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["field"], "subscription_names");
    }

    #[tokio::test]
    async fn create_subscription_rejects_a_foreign_name() {
        let state = test_state();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        let app = crate::api::router(state);

        let (status, body, _) = call(
            &app,
            Method::POST,
            &format!("{CLIENTS}/{client_id}/subscriptions"),
            Some(json!({"name": "cli_b/console", "models": ["m1"]})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["field"], "name");
    }

    #[tokio::test]
    async fn delete_client_recomputes_affected_batches() {
        let state = test_state();
        let db = state.db.clone();
        let (client_a, _) = seed_client(&db, "cli_a", "A");
        let (client_b, _) = seed_client(&db, "cli_b", "B");
        enable_subscription(&db, client_a, "x");
        enable_subscription(&db, client_b, "x");
        let app = crate::api::router(state);

        let (status, body, _) = call(
            &app,
            Method::POST,
            BATCHES,
            Some(json!({"client_ids": [client_a, client_b]})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let batch_id = body["data"]["batch"]["id"].as_i64().unwrap();
        let jobs = db.collect_batch_jobs(batch_id).unwrap();
        let job_a = jobs
            .iter()
            .find(|job| job.client_id == client_a)
            .unwrap()
            .id;
        let job_b = jobs
            .iter()
            .find(|job| job.client_id == client_b)
            .unwrap()
            .id;
        db.finish_collect_job(job_a, JobStatus::Failed, 10).unwrap();
        db.finish_collect_job(job_b, JobStatus::Succeeded, 10)
            .unwrap();
        let batch = recompute_batch(&db, batch_id, 20).unwrap();
        assert_eq!(batch.status, crate::collect::model::BatchStatus::Partial);
        assert_eq!(batch.clients_total, 2);

        let (status, body, _) =
            call(&app, Method::DELETE, &format!("{CLIENTS}/{client_a}"), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let batch = db.collect_batch(batch_id).unwrap().unwrap();
        assert_eq!(batch.status, crate::collect::model::BatchStatus::Success);
        assert_eq!(batch.clients_total, 1);
        assert_eq!(batch.clients_ok, 1);
        assert_eq!(batch.clients_failed, 0);
    }

    #[tokio::test]
    async fn delete_client_blocks_active_jobs_and_removes_subscriptions() {
        let state = test_state();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        enable_subscription(&db, client_id, "x");
        let app = crate::api::router(state);

        let (status, body, _) = call(
            &app,
            Method::POST,
            BATCHES,
            Some(json!({"client_ids": [client_id]})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let batch_id = body["data"]["batch"]["id"].as_i64().unwrap();

        let (status, body, _) = call(
            &app,
            Method::DELETE,
            &format!("{CLIENTS}/{client_id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"]["code"], "client_busy");
        assert!(db.delete_collect_client(client_id).is_err());

        let (status, _, _) = call(
            &app,
            Method::POST,
            &format!("{BATCHES}/{batch_id}/cancel"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, body, _) = call(
            &app,
            Method::DELETE,
            &format!("{CLIENTS}/{client_id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["data"]["deleted"], true);
        assert!(db.collect_client(client_id).unwrap().is_none());
        assert!(db.list_collect_subscriptions(client_id).unwrap().is_empty());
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
        assert_eq!(data["subscription_timeout_ms"], 5_000);
        assert_eq!(data["budget_ms"], 60_000);
        assert_eq!(data["max_subscriptions_per_job"], 8);
        assert_eq!(data["job_deadline_secs"], 180);
        assert_eq!(data["offline_after_secs"], 180);
        assert_eq!(data["redeliver_after_secs"], 120);
        assert_eq!(data["result_grace_secs"], 10);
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
    async fn patch_cannot_restore_a_revoked_client() {
        let state = test_state();
        let db = state.db.clone();
        let (client_id, token) = seed_client(&db, "cli_a", "A");
        let app = crate::api::router(state);
        let path = format!("{CLIENTS}/{client_id}");

        let (status, body, _) = call(&app, Method::POST, &format!("{path}/revoke"), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");

        let (status, body, _) = call(
            &app,
            Method::PATCH,
            &path,
            Some(json!({"status": "active"})),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"]["code"], "client_revoked");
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
            Some(json!({"name": "A2"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(count(), before + 1);

        let subscription_id = seed_subscription(&db, client_id, "a");
        let before = count();
        let (status, _, _) = call(
            &app,
            Method::PUT,
            &format!("{CLIENTS}/{client_id}/subscriptions/{subscription_id}"),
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
            "subscription_updated",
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

    #[tokio::test]
    async fn create_batch_returns_jobs_and_skipped() {
        let state = test_state_collect();
        let db = state.db.clone();
        let (eligible, _) = seed_client(&db, "cli_a", "A");
        let (no_subscriptions, _) = seed_client(&db, "cli_b", "B");
        enable_subscription(&db, eligible, "a");
        let app = crate::api::router(state);

        let (status, body, _) = call(
            &app,
            Method::POST,
            BATCHES,
            Some(json!({
                "label": " incident ",
                "client_ids": [eligible, no_subscriptions],
            })),
        )
        .await;

        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["data"]["batch"]["label"], "incident");
        assert_eq!(body["data"]["batch"]["trigger"], "manual");
        assert_eq!(body["data"]["jobs"].as_array().unwrap().len(), 1);
        assert_eq!(body["data"]["jobs"][0]["client_id"], eligible);
        let skipped = body["data"]["skipped"].as_array().unwrap();
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0]["client_id"], no_subscriptions);
        assert_eq!(skipped[0]["reason"], "no_subscriptions");

        let events = db.list_collect_events(10).unwrap();
        let created = events
            .iter()
            .find(|event| event.kind == "batch_created_manual")
            .expect("batch_created_manual event must exist");
        assert_eq!(created.actor, "admin");
        assert_eq!(
            created.batch_id,
            Some(body["data"]["batch"]["id"].as_i64().unwrap())
        );
        assert_eq!(created.detail, "clients=1 skipped=1");
    }

    #[tokio::test]
    async fn partial_batch_push_requires_confirm_partial() {
        let state = test_state_collect();
        configure_newapi(&state);
        let db = state.db.clone();
        let (first, _) = seed_client(&db, "cli_a", "A");
        let (second, _) = seed_client(&db, "cli_b", "B");
        enable_subscription(&db, first, "x");
        enable_subscription(&db, second, "x");
        let creation = partial_batch(&db, first, second);
        assert_eq!(creation.batch.status, BatchStatus::Partial);
        let app = crate::api::router(state);
        let path = format!("{BATCHES}/{}/push", creation.batch.id);

        let (status, body, _) = call(&app, Method::POST, &path, Some(json!({}))).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"]["code"], "confirm_partial_required");
        assert!(
            db.collect_batch(creation.batch.id)
                .unwrap()
                .unwrap()
                .push_run_id
                .is_none()
        );

        let (status, body, _) = call(
            &app,
            Method::POST,
            &path,
            Some(json!({"confirm_partial": true})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body["data"]["run"]["id"].is_number());
        assert!(
            db.collect_batch(creation.batch.id)
                .unwrap()
                .unwrap()
                .push_run_id
                .is_some()
        );
    }

    #[tokio::test]
    async fn retry_creates_child_batch_with_failed_clients() {
        let state = test_state_collect();
        let db = state.db.clone();
        let (first, _) = seed_client(&db, "cli_a", "A");
        let (second, _) = seed_client(&db, "cli_b", "B");
        enable_subscription(&db, first, "x");
        enable_subscription(&db, second, "x");
        let creation = partial_batch(&db, first, second);
        let app = crate::api::router(state);

        let (status, body, _) = call(
            &app,
            Method::POST,
            &format!("{BATCHES}/{}/retry", creation.batch.id),
            None,
        )
        .await;

        assert_eq!(status, StatusCode::OK, "{body}");
        let child = &body["data"]["batch"];
        assert_eq!(child["parent_batch_id"], creation.batch.id);
        assert_eq!(child["trigger"], "retry");
        assert_eq!(child["label"], Value::Null);
        let jobs = body["data"]["jobs"].as_array().unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0]["client_id"], second);
        assert_eq!(jobs[0]["status"], "queued");

        let events = db.list_collect_events(10).unwrap();
        let retried = events
            .iter()
            .find(|event| event.kind == "batch_retried")
            .expect("batch_retried event must exist");
        assert_eq!(retried.batch_id, child["id"].as_i64());
        assert_eq!(retried.detail, format!("parent={}", creation.batch.id));
    }

    #[tokio::test]
    async fn retry_keeps_successful_subscriptions_of_a_partial_job() {
        let state = test_state_collect();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        enable_subscription(&db, client_id, "x");
        enable_subscription(&db, client_id, "y");
        let creation = create_batch(
            &db,
            &manual_batch(vec![client_id]),
            &CollectSettings::default(),
            5_000,
        )
        .unwrap();
        let job_id = creation.jobs[0].id;
        db.insert_collect_job_item_if_absent(
            job_id,
            "cli_a/x",
            ItemStatus::Success,
            &["m".into()],
            None,
            6_000,
        )
        .unwrap();
        db.insert_collect_job_item_if_absent(
            job_id,
            "cli_a/y",
            ItemStatus::Failed,
            &[],
            Some("timeout"),
            6_000,
        )
        .unwrap();
        db.finish_collect_job(job_id, JobStatus::Partial, 6_000)
            .unwrap();
        recompute_batch(&db, creation.batch.id, 7_000).unwrap();
        let app = crate::api::router(state);

        let (status, body, _) = call(
            &app,
            Method::POST,
            &format!("{BATCHES}/{}/retry", creation.batch.id),
            None,
        )
        .await;

        assert_eq!(status, StatusCode::OK, "{body}");
        let jobs = body["data"]["jobs"].as_array().unwrap();
        assert_eq!(jobs.len(), 1);
        let names: Vec<&str> = jobs[0]["requested_subscriptions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|subscription| subscription["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["cli_a/y"]);
    }

    #[tokio::test]
    async fn retry_keeps_the_parent_subscription_filter() {
        let state = test_state_collect();
        let db = state.db.clone();
        let (first, _) = seed_client(&db, "cli_a", "A");
        let (second, _) = seed_client(&db, "cli_b", "B");
        for client in [first, second] {
            enable_subscription(&db, client, "x");
            enable_subscription(&db, client, "y");
        }
        let mut input = manual_batch(vec![first, second]);
        input.subscription_names = Some(vec!["cli_a/x".into(), "cli_b/x".into()]);
        let mut creation = create_batch(&db, &input, &CollectSettings::default(), 5_000).unwrap();
        db.finish_collect_job(creation.jobs[0].id, JobStatus::Succeeded, 6_000)
            .unwrap();
        db.finish_collect_job(creation.jobs[1].id, JobStatus::Failed, 6_000)
            .unwrap();
        creation.batch = recompute_batch(&db, creation.batch.id, 7_000).unwrap();
        let app = crate::api::router(state);

        let (status, body, _) = call(
            &app,
            Method::POST,
            &format!("{BATCHES}/{}/retry", creation.batch.id),
            None,
        )
        .await;

        assert_eq!(status, StatusCode::OK, "{body}");
        let jobs = body["data"]["jobs"].as_array().unwrap();
        assert_eq!(jobs.len(), 1);
        let names: Vec<&str> = jobs[0]["requested_subscriptions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|subscription| subscription["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["cli_b/x"]);
    }

    #[tokio::test]
    async fn create_batch_rejects_out_of_range_overrides() {
        let state = test_state_collect();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        enable_subscription(&db, client_id, "x");
        let app = crate::api::router(state);

        for (field, value) in [
            ("subscription_timeout_ms", json!(0)),
            ("budget_ms", json!(999)),
            ("job_deadline_secs", json!(59)),
        ] {
            let mut request = json!({"client_ids": [client_id]});
            request[field] = value;
            let (status, body, _) = call(&app, Method::POST, BATCHES, Some(request)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{field}: {body}");
            assert_eq!(body["error"]["field"], field);
        }
    }

    #[tokio::test]
    async fn retry_inherits_batch_overrides() {
        let state = test_state_collect();
        let db = state.db.clone();
        let (first, _) = seed_client(&db, "cli_a", "A");
        let (second, _) = seed_client(&db, "cli_b", "B");
        enable_subscription(&db, first, "x");
        enable_subscription(&db, second, "x");
        let mut input = manual_batch(vec![first, second]);
        input.overrides = BatchOverrides {
            subscription_timeout_ms: Some(7_000),
            budget_ms: Some(50_000),
            job_deadline_secs: Some(300),
        };
        let mut creation = create_batch(&db, &input, &CollectSettings::default(), 5_000).unwrap();
        db.finish_collect_job(creation.jobs[0].id, JobStatus::Succeeded, 6_000)
            .unwrap();
        db.finish_collect_job(creation.jobs[1].id, JobStatus::Failed, 6_000)
            .unwrap();
        creation.batch = recompute_batch(&db, creation.batch.id, 7_000).unwrap();
        let app = crate::api::router(state);

        let (status, body, _) = call(
            &app,
            Method::POST,
            &format!("{BATCHES}/{}/retry", creation.batch.id),
            None,
        )
        .await;

        assert_eq!(status, StatusCode::OK, "{body}");
        let child = &body["data"]["batch"];
        assert_eq!(child["subscription_timeout_ms"], 7_000);
        assert_eq!(child["budget_ms"], 50_000);
        assert_eq!(child["job_deadline_secs"], 300);
        let jobs = body["data"]["jobs"].as_array().unwrap();
        assert_eq!(jobs[0]["budget_ms"], 50_000);
    }

    #[tokio::test]
    async fn schedule_crud_and_run_now() {
        let state = test_state_collect();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        enable_subscription(&db, client_id, "x");
        let app = crate::api::router(state);

        let (status, body, _) = call(
            &app,
            Method::POST,
            SCHEDULES,
            Some(json!({
                "label": "每 30 分钟",
                "client_ids": [client_id],
                "subscription_names": ["cli_a/x"],
                "subscription_timeout_ms": 7000,
                "budget_ms": 50000,
                "job_deadline_secs": 300,
                "expression": "0 */30 * * * *",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let schedule_id = body["data"]["id"].as_i64().unwrap();
        assert!(body["data"]["next_run_ms"].is_number());
        assert_eq!(body["data"]["enabled"], true);

        let (status, body, _) = call(&app, Method::GET, SCHEDULES, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["data"]["items"].as_array().unwrap().len(), 1);

        let (status, body, _) = call(
            &app,
            Method::PATCH,
            &format!("{SCHEDULES}/{schedule_id}"),
            Some(json!({
                "label": "每 10 分钟",
                "client_ids": [client_id],
                "subscription_names": ["cli_a/x"],
                "subscription_timeout_ms": 7000,
                "budget_ms": 50000,
                "job_deadline_secs": 300,
                "expression": "0 */10 * * * *",
                "enabled": false,
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["data"]["enabled"], false);
        assert_eq!(body["data"]["next_run_ms"], Value::Null);

        let (status, body, _) = call(
            &app,
            Method::POST,
            &format!("{SCHEDULES}/{schedule_id}/run"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["data"]["batch"]["trigger"], "schedule");
        assert_eq!(body["data"]["batch"]["subscription_timeout_ms"], 7000);
        assert_eq!(body["data"]["batch"]["budget_ms"], 50000);
        assert_eq!(body["data"]["batch"]["job_deadline_secs"], 300);

        let (status, _, _) = call(
            &app,
            Method::DELETE,
            &format!("{SCHEDULES}/{schedule_id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (_, body, _) = call(&app, Method::GET, SCHEDULES, None).await;
        assert!(body["data"]["items"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn schedule_rejects_invalid_expression_and_client() {
        let state = test_state_collect();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        let app = crate::api::router(state);
        let base = json!({
            "client_ids": [client_id],
            "subscription_timeout_ms": 5000,
            "budget_ms": 60000,
            "job_deadline_secs": 180,
            "expression": "not a cron",
        });

        let (status, body, _) = call(&app, Method::POST, SCHEDULES, Some(base)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["field"], "expression");

        let (status, body, _) = call(
            &app,
            Method::POST,
            SCHEDULES,
            Some(json!({
                "client_ids": [999],
                "subscription_timeout_ms": 5000,
                "budget_ms": 60000,
                "job_deadline_secs": 180,
                "expression": "0 */30 * * * *",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["field"], "client_ids");
    }

    #[tokio::test]
    async fn batch_rejects_short_or_foreign_subscription_names() {
        let state = test_state_collect();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        enable_subscription(&db, client_id, "x");
        let app = crate::api::router(state);

        for body in [
            json!({"client_ids": [client_id], "subscription_names": ["console"]}),
            json!({"client_ids": [client_id], "subscription_keys": ["x"]}),
            json!({"client_ids": [client_id], "subscription_names": ["cli_b/x"]}),
        ] {
            let (status, response, _) = call(&app, Method::POST, BATCHES, Some(body)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
            assert_eq!(response["error"]["field"], "subscription_names");
        }

        let (status, response, _) = call(
            &app,
            Method::POST,
            BATCHES,
            Some(json!({
                "client_ids": [client_id],
                "subscription_names": ["cli_a/x"],
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{response}");
    }

    #[tokio::test]
    async fn schedule_rejects_a_foreign_subscription_name() {
        let state = test_state_collect();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        enable_subscription(&db, client_id, "x");
        let app = crate::api::router(state);

        let (status, body, _) = call(
            &app,
            Method::POST,
            SCHEDULES,
            Some(json!({
                "client_ids": [client_id],
                "subscription_names": ["cli_b/x"],
                "subscription_timeout_ms": 5000,
                "budget_ms": 60000,
                "job_deadline_secs": 180,
                "expression": "0 */30 * * * *",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["field"], "subscription_names");
    }

    #[tokio::test]
    async fn schedule_patch_without_enabled_keeps_state() {
        let state = test_state_collect();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        enable_subscription(&db, client_id, "x");
        let app = crate::api::router(state);
        let payload = json!({
            "label": "每 30 分钟",
            "client_ids": [client_id],
            "subscription_names": ["cli_a/x"],
            "subscription_timeout_ms": 7000,
            "budget_ms": 50000,
            "job_deadline_secs": 300,
            "expression": "0 */30 * * * *",
            "enabled": false,
        });
        let (status, body, _) = call(&app, Method::POST, SCHEDULES, Some(payload)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let schedule_id = body["data"]["id"].as_i64().unwrap();

        let (status, body, _) = call(
            &app,
            Method::PATCH,
            &format!("{SCHEDULES}/{schedule_id}"),
            Some(json!({
                "label": "每 30 分钟",
                "client_ids": [client_id],
                "subscription_names": ["cli_a/x"],
                "subscription_timeout_ms": 7000,
                "budget_ms": 50000,
                "job_deadline_secs": 300,
                "expression": "0 */30 * * * *",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["data"]["enabled"], false);
    }

    #[tokio::test]
    async fn run_now_rejects_when_previous_batch_is_running() {
        let state = test_state_collect();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        enable_subscription(&db, client_id, "x");
        let app = crate::api::router(state);
        let payload = json!({
            "client_ids": [client_id],
            "subscription_timeout_ms": 5000,
            "budget_ms": 60000,
            "job_deadline_secs": 180,
            "expression": "0 */30 * * * *",
        });
        let (status, body, _) = call(&app, Method::POST, SCHEDULES, Some(payload)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let schedule_id = body["data"]["id"].as_i64().unwrap();

        let (status, _, _) = call(
            &app,
            Method::POST,
            &format!("{SCHEDULES}/{schedule_id}/run"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, body, _) = call(
            &app,
            Method::POST,
            &format!("{SCHEDULES}/{schedule_id}/run"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"]["code"], "previous_batch_running");
    }

    #[tokio::test]
    async fn run_now_rejects_when_collect_is_disabled() {
        let state = test_state_collect();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        enable_subscription(&db, client_id, "x");
        let app = crate::api::router(state);
        let payload = json!({
            "client_ids": [client_id],
            "subscription_timeout_ms": 5000,
            "budget_ms": 60000,
            "job_deadline_secs": 180,
            "expression": "0 */30 * * * *",
        });
        let (status, body, _) = call(&app, Method::POST, SCHEDULES, Some(payload)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let schedule_id = body["data"]["id"].as_i64().unwrap();
        db.set_setting("collect_enabled", "false").unwrap();

        let (status, body, _) = call(
            &app,
            Method::POST,
            &format!("{SCHEDULES}/{schedule_id}/run"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"]["code"], "collect_disabled");
    }

    #[tokio::test]
    async fn cancel_marks_active_jobs_canceled() {
        let state = test_state_collect();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        enable_subscription(&db, client_id, "x");
        let creation = create_batch(
            &db,
            &manual_batch(vec![client_id]),
            &CollectSettings::default(),
            5_000,
        )
        .unwrap();
        let app = crate::api::router(state);

        let (status, body, _) = call(
            &app,
            Method::POST,
            &format!("{BATCHES}/{}/cancel", creation.batch.id),
            None,
        )
        .await;

        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["data"]["status"], "canceled");
        let batch = db.collect_batch(creation.batch.id).unwrap().unwrap();
        assert_eq!(batch.status, BatchStatus::Canceled);
        let jobs = db.collect_batch_jobs(creation.batch.id).unwrap();
        assert_eq!(jobs[0].status, JobStatus::Canceled);

        let events = db.list_collect_events(10).unwrap();
        assert!(events.iter().any(|event| event.kind == "batch_canceled"));
    }

    #[tokio::test]
    async fn batch_creation_is_rate_limited() {
        let state = test_state_collect();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        enable_subscription(&db, client_id, "x");
        let app = crate::api::router(state);
        let body = json!({"client_ids": [client_id]});

        for attempt in 1..=10 {
            let (status, response, _) = call(&app, Method::POST, BATCHES, Some(body.clone())).await;
            assert_eq!(status, StatusCode::OK, "attempt {attempt}: {response}");
        }

        let (status, body, _) = call(&app, Method::POST, BATCHES, Some(body)).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
        assert_eq!(body["error"]["code"], "rate_limited");
    }

    #[tokio::test]
    async fn list_batches_respects_limit_and_offset() {
        let state = test_state_collect();
        let db = state.db.clone();
        let first =
            create_batch(&db, &manual_batch(vec![]), &CollectSettings::default(), 100).unwrap();
        let second =
            create_batch(&db, &manual_batch(vec![]), &CollectSettings::default(), 200).unwrap();
        let third =
            create_batch(&db, &manual_batch(vec![]), &CollectSettings::default(), 300).unwrap();
        let app = crate::api::router(state);

        let (status, body, _) = call(
            &app,
            Method::GET,
            &format!("{BATCHES}?limit=1&offset=1"),
            None,
        )
        .await;

        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["data"]["total"], 3);
        assert_eq!(body["data"]["limit"], 1);
        assert_eq!(body["data"]["offset"], 1);
        let items = body["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], second.batch.id);
        assert!(third.batch.id > first.batch.id);
    }

    #[tokio::test]
    async fn batch_detail_returns_items_without_full_key() {
        let state = test_state_collect();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        enable_subscription(&db, client_id, "x");
        let creation = create_batch(
            &db,
            &manual_batch(vec![client_id]),
            &CollectSettings::default(),
            5_000,
        )
        .unwrap();
        let job = &creation.jobs[0];
        let subscription: RequestedSubscription = job.requested_subscriptions[0].clone();
        db.ingest_collect_item(job.id, &subscription, "sk-secret-key", 9_000)
            .unwrap();
        let app = crate::api::router(state);

        let (status, body, raw) = call(
            &app,
            Method::GET,
            &format!("{BATCHES}/{}", creation.batch.id),
            None,
        )
        .await;

        assert_eq!(status, StatusCode::OK, "{body}");
        let jobs = body["data"]["jobs"].as_array().unwrap();
        assert_eq!(jobs.len(), 1);
        let items = jobs[0]["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["name"], "cli_a/x");
        assert!(items[0]["key_fingerprint"].is_string());
        assert!(
            !raw.contains("sk-secret-key"),
            "detail leaked the full key: {raw}"
        );
    }

    #[tokio::test]
    async fn retry_without_failed_clients_returns_conflict() {
        let state = test_state_collect();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        enable_subscription(&db, client_id, "x");
        let creation = create_batch(
            &db,
            &manual_batch(vec![client_id]),
            &CollectSettings::default(),
            5_000,
        )
        .unwrap();
        let app = crate::api::router(state);

        let (status, body, _) = call(
            &app,
            Method::POST,
            &format!("{BATCHES}/{}/retry", creation.batch.id),
            None,
        )
        .await;

        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"]["code"], "no_retryable_clients");
    }

    #[tokio::test]
    async fn push_on_queued_batch_returns_conflict() {
        let state = test_state_collect();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        enable_subscription(&db, client_id, "x");
        let creation = create_batch(
            &db,
            &manual_batch(vec![client_id]),
            &CollectSettings::default(),
            5_000,
        )
        .unwrap();
        let app = crate::api::router(state);

        let (status, body, _) = call(
            &app,
            Method::POST,
            &format!("{BATCHES}/{}/push", creation.batch.id),
            Some(json!({})),
        )
        .await;

        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"]["code"], "batch_not_finished");
    }

    #[tokio::test]
    async fn push_on_success_batch_stores_push_run_id() {
        let state = test_state_collect();
        configure_newapi(&state);
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        enable_subscription(&db, client_id, "x");
        let creation = create_batch(
            &db,
            &manual_batch(vec![client_id]),
            &CollectSettings::default(),
            5_000,
        )
        .unwrap();
        mark_batch_success(&db, &creation);
        let app = crate::api::router(state);

        let (status, body, _) = call(
            &app,
            Method::POST,
            &format!("{BATCHES}/{}/push", creation.batch.id),
            Some(json!({})),
        )
        .await;

        assert_eq!(status, StatusCode::OK, "{body}");
        let run_id = body["data"]["run"]["id"].as_i64().unwrap();
        assert_eq!(
            db.collect_batch(creation.batch.id)
                .unwrap()
                .unwrap()
                .push_run_id,
            Some(run_id)
        );
        let events = db.list_collect_events(10).unwrap();
        let pushed = events
            .iter()
            .find(|event| event.kind == "batch_pushed")
            .expect("batch_pushed event must exist");
        assert_eq!(pushed.batch_id, Some(creation.batch.id));
        assert!(pushed.detail.contains(&format!("push_run={run_id}")));
    }

    #[tokio::test]
    async fn cancel_on_terminal_batch_returns_conflict_and_keeps_status() {
        let state = test_state_collect();
        let db = state.db.clone();
        let (client_id, _) = seed_client(&db, "cli_a", "A");
        enable_subscription(&db, client_id, "x");
        let creation = create_batch(
            &db,
            &manual_batch(vec![client_id]),
            &CollectSettings::default(),
            5_000,
        )
        .unwrap();
        mark_batch_success(&db, &creation);
        let app = crate::api::router(state);

        let (status, body, _) = call(
            &app,
            Method::POST,
            &format!("{BATCHES}/{}/cancel", creation.batch.id),
            None,
        )
        .await;

        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"]["code"], "batch_not_cancelable");
        assert_eq!(
            db.collect_batch(creation.batch.id).unwrap().unwrap().status,
            BatchStatus::Success
        );
    }

    #[tokio::test]
    async fn events_endpoint_clamps_limit_to_200() {
        let state = test_state_collect();
        let db = state.db.clone();
        for at_ms in 0..205 {
            db.insert_collect_event(&NewCollectEvent {
                at_ms,
                actor: "admin".into(),
                kind: "test".into(),
                severity: "info".into(),
                client_id: None,
                batch_id: None,
                job_id: None,
                detail: String::new(),
            })
            .unwrap();
        }
        let app = crate::api::router(state);

        let (status, body, _) = call(
            &app,
            Method::GET,
            &format!("{COLLECT_EVENTS}?limit=500"),
            None,
        )
        .await;

        assert_eq!(status, StatusCode::OK, "{body}");
        let items = body["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 200);
        assert_eq!(items[0]["at_ms"], 204);
    }

    #[tokio::test]
    async fn create_batch_notifies_waiting_poll() {
        let state = test_state_collect();
        let db = state.db.clone();
        let (client_id, token) = seed_client(&db, "cli_a", "A");
        enable_subscription(&db, client_id, "a");
        let app = crate::api::router(state.clone());

        let poll_app = app.clone();
        let poll_token = token.clone();
        let poll = tokio::spawn(async move {
            let request = Request::builder()
                .method(Method::POST)
                .uri("/api/agent/v1/events")
                .header(AUTHORIZATION, format!("Bearer {poll_token}"))
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"protocol":2,"action":"poll","timeout_ms":5000}"#,
                ))
                .unwrap();
            let response = poll_app.clone().oneshot(request).await.unwrap();
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            String::from_utf8_lossy(&bytes).into_owned()
        });
        tokio::time::sleep(Duration::from_millis(100)).await;

        let started = Instant::now();
        let (status, body, _) = call(
            &app,
            Method::POST,
            BATCHES,
            Some(json!({"client_ids": [client_id]})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let poll_body = poll.await.unwrap();
        let elapsed = started.elapsed();

        let poll_body: Value = serde_json::from_str(&poll_body).unwrap();
        assert_eq!(poll_body["action"], "collect");
        assert!(
            elapsed < Duration::from_secs(2),
            "the poll did not wake early: {elapsed:?}"
        );
    }
}
