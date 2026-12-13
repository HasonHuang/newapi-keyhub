use std::collections::{HashMap, HashSet};

use anyhow::Result;

use crate::collect::batch::recompute_batch;
use crate::collect::model::{
    BatchStatus, CollectClient, CollectJob, CollectJobItem, ItemStatus, JobStatus, NewCollectEvent,
    RequestedSubscription,
};
use crate::collect::protocol::{ResultItemStatus, ResultRequest};
use crate::collect::settings::CollectSettings;
use crate::state::AppState;
use crate::store::Db;
use crate::validation::validate_ingest;

/// One whole-result rejection.
///
/// The `code` becomes the protocol error code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApplyError {
    pub code: &'static str,
}

impl std::fmt::Display for ApplyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.code)
    }
}

impl std::error::Error for ApplyError {}

/// The stored job status and item rows after one result.
#[derive(Debug, Clone)]
pub struct AppliedResult {
    pub job_status: JobStatus,
    pub items: Vec<CollectJobItem>,
}

/// Store one result from one collect client.
///
/// The function checks the whole result before it writes a key. A bad result
/// writes only a `result_rejected` event.
pub fn apply_result(
    state: &AppState,
    client: &CollectClient,
    request: &ResultRequest,
    now_ms: i64,
) -> Result<AppliedResult> {
    let db = &state.db;
    let Some(job) = db.collect_job_by_uid(&request.job_uid)? else {
        return Err(ApplyError {
            code: "bad_request",
        }
        .into());
    };
    if job.client_id != client.id {
        return Err(ApplyError {
            code: "bad_request",
        }
        .into());
    }
    if is_terminal(job.status) {
        return Ok(AppliedResult {
            job_status: job.status,
            items: db.collect_job_items(job.id)?,
        });
    }
    if job.status != JobStatus::Delivered {
        write_rejection(db, client, &job, now_ms, "bad_request")?;
        return Err(ApplyError {
            code: "bad_request",
        }
        .into());
    }

    let settings = CollectSettings::load(db)?;
    let grace_ms = (settings.result_grace_secs as i64) * 1_000;
    // The expirer expires a delivered job at deadline + grace. Accept a result
    // only before that instant so both paths agree at the boundary.
    if now_ms >= job.deadline_at_ms + grace_ms {
        return Err(ApplyError {
            code: "job_expired",
        }
        .into());
    }

    // Check the whole result before any write.
    let snapshot: HashMap<&str, &RequestedSubscription> = job
        .requested_subscriptions
        .iter()
        .map(|subscription| (subscription.name.as_str(), subscription))
        .collect();
    let mut seen: HashSet<&str> = HashSet::new();
    for item in &request.items {
        if !snapshot.contains_key(item.name.as_str()) {
            write_rejection(db, client, &job, now_ms, "unexpected_subscription")?;
            return Err(ApplyError {
                code: "unexpected_subscription",
            }
            .into());
        }
        if !seen.insert(item.name.as_str()) {
            write_rejection(db, client, &job, now_ms, "bad_request")?;
            return Err(ApplyError {
                code: "bad_request",
            }
            .into());
        }
    }

    // Fill the snapshot subscriptions that the result does not hold.
    for subscription in &job.requested_subscriptions {
        if !seen.contains(subscription.name.as_str()) {
            db.insert_collect_job_item_if_absent(
                job.id,
                &subscription.name,
                ItemStatus::Skipped,
                &subscription.models,
                Some("missing_item"),
                now_ms,
            )?;
        }
    }

    // Store the provided items in request order.
    for item in &request.items {
        let subscription = snapshot[item.name.as_str()];
        // A retry can replace a failed or skipped row. A success row is final.
        db.remove_non_success_collect_item(job.id, &item.name)?;
        match &item.status {
            ResultItemStatus::Ok => match item.key.as_deref() {
                Some(key) => {
                    match validate_ingest(key, &subscription.name, subscription.models.clone()) {
                        Ok(normalized) => {
                            db.ingest_collect_item(job.id, subscription, &normalized.key, now_ms)?;
                        }
                        Err(_) => {
                            db.insert_collect_job_item_if_absent(
                                job.id,
                                &item.name,
                                ItemStatus::Failed,
                                &[],
                                Some("bad_format"),
                                now_ms,
                            )?;
                        }
                    }
                }
                None => {
                    db.insert_collect_job_item_if_absent(
                        job.id,
                        &item.name,
                        ItemStatus::Failed,
                        &[],
                        Some("bad_format"),
                        now_ms,
                    )?;
                }
            },
            ResultItemStatus::Error { code } => {
                db.insert_collect_job_item_if_absent(
                    job.id,
                    &item.name,
                    ItemStatus::Failed,
                    &[],
                    Some(code),
                    now_ms,
                )?;
            }
        }
    }

    let items = db.collect_job_items(job.id)?;
    let job_status = compute_job_status(&items);
    let batch_id = job.batch_id;
    // A subscription that the client did not report can arrive on a later
    // poll. Keep the job open while the deadline gives the client time to
    // report it. A result for the missing subscription can then turn the skip
    // into a success.
    let waiting = items.iter().any(|item| {
        item.status == ItemStatus::Skipped && item.error_code.as_deref() == Some("unavailable")
    }) && now_ms < job.deadline_at_ms;
    if !waiting {
        db.finish_collect_job(job.id, job_status, now_ms)?;
        if let Some(batch_id) = batch_id
            && let Some(batch) = db.collect_batch(batch_id)?
            && !matches!(batch.status, BatchStatus::Canceled | BatchStatus::Expired)
        {
            recompute_batch(db, batch_id, now_ms)?;
        }
    }

    let failed_error = items
        .iter()
        .filter(|item| item.status == ItemStatus::Failed)
        .find_map(|item| item.error_code.clone());
    // A waiting result is partial only because the client has not reported a
    // subscription yet. Do not record a client failure or clear its previous
    // success and error state.
    if !waiting {
        db.set_collect_client_result(
            client.id,
            job_status == JobStatus::Succeeded,
            failed_error.as_deref(),
            now_ms,
        )?;
    }

    let success = count_status(&items, ItemStatus::Success);
    let failed = count_status(&items, ItemStatus::Failed);
    let skipped = count_status(&items, ItemStatus::Skipped);
    db.insert_collect_event(&NewCollectEvent {
        at_ms: now_ms,
        actor: "agent".into(),
        kind: "result_applied".into(),
        severity: "info".into(),
        client_id: Some(client.id),
        batch_id,
        job_id: Some(job.id),
        detail: format!(
            "items={} success={success} failed={failed} skipped={skipped} job_status={job_status} waiting={waiting}",
            items.len()
        ),
    })?;

    Ok(AppliedResult { job_status, items })
}

fn is_terminal(status: JobStatus) -> bool {
    matches!(
        status,
        JobStatus::Succeeded
            | JobStatus::Partial
            | JobStatus::Failed
            | JobStatus::Expired
            | JobStatus::Canceled
    )
}

fn compute_job_status(items: &[CollectJobItem]) -> JobStatus {
    let success = count_status(items, ItemStatus::Success);
    if success > 0 && success == items.len() {
        JobStatus::Succeeded
    } else if success > 0 {
        JobStatus::Partial
    } else {
        JobStatus::Failed
    }
}

fn count_status(items: &[CollectJobItem], status: ItemStatus) -> usize {
    items.iter().filter(|item| item.status == status).count()
}

fn write_rejection(
    db: &Db,
    client: &CollectClient,
    job: &CollectJob,
    now_ms: i64,
    code: &str,
) -> Result<()> {
    db.insert_collect_event(&NewCollectEvent {
        at_ms: now_ms,
        actor: "agent".into(),
        kind: "result_rejected".into(),
        severity: "warning".into(),
        client_id: Some(client.id),
        batch_id: job.batch_id,
        job_id: Some(job.id),
        detail: format!("code={code}"),
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collect::auth::{NewCollectClient, create_client};
    use crate::collect::batch::{BatchOverrides, NewBatch, create_batch};
    use crate::collect::model::{
        BatchStatus, CollectClient, CollectTrigger, ItemStatus, JobStatus,
    };
    use crate::collect::protocol::{ResultItem, ResultItemStatus, ResultRequest};
    use crate::collect::runner::take_next_job;
    use crate::collect::settings::CollectSettings;
    use crate::collect::subscription::CollectSubscriptionPatch;
    use crate::config::Config;
    use crate::model::KeyStatus;
    use crate::store::{Db, KeyFilter};

    fn new_state() -> (AppState, Db, CollectClient) {
        let db = Db::in_memory().unwrap();
        db.set_setting("collect_enabled", "true").unwrap();
        let (client, _) = create_client(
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
        let state = AppState::new(config, db.clone()).unwrap();
        (state, db, client)
    }

    fn full(local_name: &str) -> String {
        format!("cli_a/{local_name}")
    }

    fn enable_subscription(db: &Db, client_id: i64, local_name: &str, models: &[&str]) {
        let slug = db.collect_client(client_id).unwrap().unwrap().slug;
        let name = format!("{slug}/{local_name}");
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
                models: Some(models.iter().map(|model| model.to_string()).collect()),
            },
            2_000,
        )
        .unwrap();
    }

    fn new_batch(
        db: &Db,
        client_ids: Vec<i64>,
        now_ms: i64,
    ) -> crate::collect::batch::BatchCreation {
        create_batch(
            db,
            &NewBatch {
                label: None,
                client_ids,
                subscription_names: None,
                trigger: CollectTrigger::Manual,
                parent_batch_id: None,
                schedule_id: None,
                requested_by: None,
                overrides: BatchOverrides::default(),
            },
            &CollectSettings::default(),
            now_ms,
        )
        .unwrap()
    }

    fn deliver_job(
        db: &Db,
        batch_id: i64,
        client_id: i64,
        available: &[&str],
        now_ms: i64,
    ) -> CollectJob {
        let slug = db.collect_client(client_id).unwrap().unwrap().slug;
        let subscriptions: Vec<String> = available
            .iter()
            .map(|key| format!("{slug}/{key}"))
            .collect();
        let job = db
            .collect_batch_jobs(batch_id)
            .unwrap()
            .into_iter()
            .find(|job| job.client_id == client_id)
            .unwrap();
        take_next_job(
            db,
            client_id,
            &subscriptions,
            &CollectSettings::default(),
            now_ms,
        )
        .unwrap()
        .expect("the job must be deliverable");
        db.collect_batch_jobs(batch_id)
            .unwrap()
            .into_iter()
            .find(|known| known.id == job.id)
            .unwrap()
    }

    fn ok_item(name: &str, key: &str) -> ResultItem {
        ResultItem {
            name: full(name),
            status: ResultItemStatus::Ok,
            key: Some(key.into()),
        }
    }

    fn error_item(name: &str, code: &str) -> ResultItem {
        ResultItem {
            name: full(name),
            status: ResultItemStatus::Error { code: code.into() },
            key: None,
        }
    }

    fn result_request(job_uid: &str, items: Vec<ResultItem>) -> ResultRequest {
        ResultRequest {
            job_uid: job_uid.into(),
            items,
        }
    }

    fn active_keys(db: &Db) -> Vec<crate::model::ApiKey> {
        db.list_keys(&KeyFilter {
            status: Some(KeyStatus::Active),
            limit: 50,
            ..Default::default()
        })
        .unwrap()
        .0
    }

    fn item_for<'a>(items: &'a [CollectJobItem], local_name: &str) -> &'a CollectJobItem {
        let name = full(local_name);
        items
            .iter()
            .find(|item| item.name == name)
            .unwrap_or_else(|| panic!("item {name} must exist"))
    }

    fn apply_error_code(result: anyhow::Result<AppliedResult>) -> &'static str {
        let error = result.expect_err("the result must be rejected");
        error
            .downcast_ref::<ApplyError>()
            .expect("the error must be an ApplyError")
            .code
    }

    #[test]
    fn result_ingests_key_and_finishes_job() {
        let (state, db, client) = new_state();
        enable_subscription(&db, client.id, "a", &["server-m"]);
        let batch = new_batch(&db, vec![client.id], 3_000);
        let job = deliver_job(&db, batch.batch.id, client.id, &["a"], 3_001);

        let request = result_request(&job.job_uid, vec![ok_item("a", "sk-1")]);

        let applied = apply_result(&state, &client, &request, 4_000).unwrap();

        assert_eq!(applied.job_status, JobStatus::Succeeded);
        let keys = active_keys(&db);
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].key, "sk-1");
        assert_eq!(keys[0].models, vec!["server-m"]);

        let stored_job = db.collect_job_by_uid(&job.job_uid).unwrap().unwrap();
        assert_eq!(stored_job.status, JobStatus::Succeeded);
        assert_eq!(stored_job.finished_at_ms, Some(4_000));

        let items = db.collect_job_items(job.id).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].status, ItemStatus::Success);
        assert_eq!(items[0].api_key_id, Some(keys[0].id));
        let fingerprint = crate::credentials::hash_token("sk-1");
        assert_eq!(items[0].key_fingerprint.as_deref(), Some(&fingerprint[..8]));
    }

    #[test]
    fn missing_item_is_skipped_and_job_is_partial() {
        let (state, db, client) = new_state();
        enable_subscription(&db, client.id, "a", &["m"]);
        enable_subscription(&db, client.id, "b", &["m"]);
        let batch = new_batch(&db, vec![client.id], 3_000);
        let job = deliver_job(&db, batch.batch.id, client.id, &["a", "b"], 3_001);

        let request = result_request(&job.job_uid, vec![ok_item("a", "sk-1")]);
        let applied = apply_result(&state, &client, &request, 4_000).unwrap();

        assert_eq!(applied.job_status, JobStatus::Partial);
        let b = item_for(&applied.items, "b");
        assert_eq!(b.status, ItemStatus::Skipped);
        assert_eq!(b.error_code.as_deref(), Some("missing_item"));
        let stored = db.collect_client(client.id).unwrap().unwrap();
        assert_eq!(stored.last_error_code, None);
    }

    #[test]
    fn unavailable_item_is_not_overwritten_by_missing_item() {
        let (state, db, client) = new_state();
        enable_subscription(&db, client.id, "a", &["m"]);
        enable_subscription(&db, client.id, "b", &["m"]);
        let batch = new_batch(&db, vec![client.id], 3_000);
        // Deliver only subscription a. The store marks b skipped/unavailable.
        let job = deliver_job(&db, batch.batch.id, client.id, &["a"], 3_001);

        let request = result_request(&job.job_uid, vec![ok_item("a", "sk-1")]);
        apply_result(&state, &client, &request, 50_000).unwrap();

        let items = db.collect_job_items(job.id).unwrap();
        let b = item_for(&items, "b");
        assert_eq!(b.status, ItemStatus::Skipped);
        assert_eq!(b.error_code.as_deref(), Some("unavailable"));
        assert_eq!(b.created_at_ms, 3_001);
    }

    #[test]
    fn redelivery_ingests_a_subscription_that_was_unavailable_at_first_delivery() {
        let (state, db, client) = new_state();
        enable_subscription(&db, client.id, "a", &["m"]);
        enable_subscription(&db, client.id, "b", &["m"]);
        let batch = new_batch(&db, vec![client.id], 3_000);
        // The first delivery marks b skipped/unavailable because the client
        // did not report it. The result upload then fails.
        deliver_job(&db, batch.batch.id, client.id, &["a"], 3_001);

        // The client now reports b as available. The job is redelivered.
        let redelivered = deliver_job(&db, batch.batch.id, client.id, &["a", "b"], 124_001);

        let request = result_request(
            &redelivered.job_uid,
            vec![ok_item("a", "sk-a"), ok_item("b", "sk-b")],
        );
        let applied = apply_result(&state, &client, &request, 125_000).unwrap();

        assert_eq!(applied.job_status, JobStatus::Succeeded);
        let b = item_for(&applied.items, "b");
        assert_eq!(b.status, ItemStatus::Success);
        assert_eq!(active_keys(&db).len(), 2);
    }

    #[test]
    fn result_waits_for_an_unreported_subscription_until_the_deadline() {
        let (state, db, client) = new_state();
        enable_subscription(&db, client.id, "a", &["m"]);
        enable_subscription(&db, client.id, "b", &["m"]);
        let batch = new_batch(&db, vec![client.id], 3_000);
        // The client reports only a. b is skipped as unavailable.
        let job = deliver_job(&db, batch.batch.id, client.id, &["a"], 3_001);

        let request = result_request(&job.job_uid, vec![ok_item("a", "sk-a")]);
        let applied = apply_result(&state, &client, &request, 4_000).unwrap();
        assert_eq!(applied.job_status, JobStatus::Partial);

        // The job stays delivered. A later report can collect b.
        let stored = db.collect_job_by_uid(&job.job_uid).unwrap().unwrap();
        assert_eq!(stored.status, JobStatus::Delivered);
        assert_eq!(stored.finished_at_ms, None);

        // The client now reports b. Only b is redelivered.
        let redelivered = deliver_job(&db, batch.batch.id, client.id, &["a", "b"], 5_000);
        assert_eq!(redelivered.attempt, 2);
        let request = result_request(&redelivered.job_uid, vec![ok_item("b", "sk-b")]);
        let applied = apply_result(&state, &client, &request, 6_000).unwrap();

        assert_eq!(applied.job_status, JobStatus::Succeeded);
        let b = item_for(&applied.items, "b");
        assert_eq!(b.status, ItemStatus::Success);
        let stored = db.collect_job_by_uid(&job.job_uid).unwrap().unwrap();
        assert_eq!(stored.status, JobStatus::Succeeded);
        assert_eq!(stored.finished_at_ms, Some(6_000));
        assert_eq!(active_keys(&db).len(), 2);
        let batch = db.collect_batch(batch.batch.id).unwrap().unwrap();
        assert_eq!(batch.status, BatchStatus::Success);
    }

    #[test]
    fn retry_replaces_a_failed_item_with_a_success() {
        let (state, db, client) = new_state();
        enable_subscription(&db, client.id, "a", &["m"]);
        enable_subscription(&db, client.id, "b", &["m"]);
        let batch = new_batch(&db, vec![client.id], 3_000);
        // The client reports only a. b is skipped as unavailable.
        let job = deliver_job(&db, batch.batch.id, client.id, &["a"], 3_001);

        // The first attempt fails for a. The job waits for b.
        let request = result_request(&job.job_uid, vec![error_item("a", "timeout")]);
        let applied = apply_result(&state, &client, &request, 4_000).unwrap();
        assert_eq!(applied.job_status, JobStatus::Failed);
        let stored = db.collect_job_by_uid(&job.job_uid).unwrap().unwrap();
        assert_eq!(stored.status, JobStatus::Delivered);

        // The client reports b. The retry succeeds for a and b.
        let redelivered = deliver_job(&db, batch.batch.id, client.id, &["a", "b"], 5_000);
        let request = result_request(
            &redelivered.job_uid,
            vec![ok_item("a", "sk-a"), ok_item("b", "sk-b")],
        );
        let applied = apply_result(&state, &client, &request, 6_000).unwrap();

        assert_eq!(applied.job_status, JobStatus::Succeeded);
        assert_eq!(item_for(&applied.items, "a").status, ItemStatus::Success);
        assert_eq!(item_for(&applied.items, "b").status, ItemStatus::Success);
        assert_eq!(active_keys(&db).len(), 2);
        let stored = db.collect_job_by_uid(&job.job_uid).unwrap().unwrap();
        assert_eq!(stored.status, JobStatus::Succeeded);
    }

    #[test]
    fn result_at_the_deadline_finishes_the_job() {
        let (state, db, client) = new_state();
        enable_subscription(&db, client.id, "a", &["m"]);
        enable_subscription(&db, client.id, "b", &["m"]);
        let batch = new_batch(&db, vec![client.id], 3_000);
        let job = deliver_job(&db, batch.batch.id, client.id, &["a"], 3_001);
        let request = result_request(&job.job_uid, vec![ok_item("a", "sk-a")]);

        // The deadline is 3_000 + 180_000. No redelivery is possible after it.
        let applied = apply_result(&state, &client, &request, 183_000).unwrap();

        assert_eq!(applied.job_status, JobStatus::Partial);
        let stored = db.collect_job_by_uid(&job.job_uid).unwrap().unwrap();
        assert_eq!(stored.status, JobStatus::Partial);
        assert_eq!(stored.finished_at_ms, Some(183_000));
    }

    #[test]
    fn unexpected_subscription_rejects_whole_result() {
        let (state, db, client) = new_state();
        enable_subscription(&db, client.id, "a", &["m"]);
        let batch = new_batch(&db, vec![client.id], 3_000);
        let job = deliver_job(&db, batch.batch.id, client.id, &["a"], 3_001);

        let request = result_request(
            &job.job_uid,
            vec![ok_item("a", "sk-1"), ok_item("c", "sk-2")],
        );

        assert_eq!(
            apply_error_code(apply_result(&state, &client, &request, 4_000)),
            "unexpected_subscription"
        );
        assert!(active_keys(&db).is_empty());
        assert!(db.collect_job_items(job.id).unwrap().is_empty());
        let rejected: Vec<_> = db
            .list_collect_events(10)
            .unwrap()
            .into_iter()
            .filter(|event| event.kind == "result_rejected")
            .collect();
        assert_eq!(rejected.len(), 1);
        assert_eq!(rejected[0].severity, "warning");
        assert_eq!(rejected[0].detail, "code=unexpected_subscription");
    }

    #[test]
    fn duplicate_result_does_not_ingest_twice() {
        let (state, db, client) = new_state();
        enable_subscription(&db, client.id, "a", &["m"]);
        let batch = new_batch(&db, vec![client.id], 3_000);
        let job = deliver_job(&db, batch.batch.id, client.id, &["a"], 3_001);
        let request = result_request(&job.job_uid, vec![ok_item("a", "sk-1")]);

        apply_result(&state, &client, &request, 4_000).unwrap();
        let second = apply_result(&state, &client, &request, 5_000).unwrap();

        assert_eq!(second.job_status, JobStatus::Succeeded);
        assert_eq!(active_keys(&db).len(), 1);
        let events = db.list_collect_events(10).unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "result_applied")
                .count(),
            1
        );
    }

    #[test]
    fn server_models_are_the_only_ingest_models() {
        let (state, db, client) = new_state();
        enable_subscription(&db, client.id, "a", &["server-m"]);
        let batch = new_batch(&db, vec![client.id], 3_000);
        let job = deliver_job(&db, batch.batch.id, client.id, &["a"], 3_001);
        let request = result_request(&job.job_uid, vec![ok_item("a", "sk-1")]);

        apply_result(&state, &client, &request, 4_000).unwrap();

        assert_eq!(active_keys(&db)[0].models, vec!["server-m"]);
        let subscription = db
            .list_collect_subscriptions(client.id)
            .unwrap()
            .into_iter()
            .find(|subscription| subscription.name == full("a"))
            .unwrap();
        assert_eq!(subscription.models, vec!["server-m"]);
    }

    #[test]
    fn late_result_within_grace_is_accepted_after_deadline() {
        let (state, db, client) = new_state();
        enable_subscription(&db, client.id, "a", &["m"]);
        let batch = new_batch(&db, vec![client.id], 3_000);
        let job = deliver_job(&db, batch.batch.id, client.id, &["a"], 3_001);
        // Deadline is 3_000 + 180_000. Grace is 10_000.
        let request = result_request(&job.job_uid, vec![ok_item("a", "sk-1")]);

        let applied = apply_result(&state, &client, &request, 192_000).unwrap();

        assert_eq!(applied.job_status, JobStatus::Succeeded);
        assert_eq!(active_keys(&db).len(), 1);
    }

    #[test]
    fn job_expired_after_deadline_and_grace_writes_no_key() {
        let (state, db, client) = new_state();
        enable_subscription(&db, client.id, "a", &["m"]);
        let batch = new_batch(&db, vec![client.id], 3_000);
        let job = deliver_job(&db, batch.batch.id, client.id, &["a"], 3_001);
        let request = result_request(&job.job_uid, vec![ok_item("a", "sk-1")]);

        assert_eq!(
            apply_error_code(apply_result(&state, &client, &request, 193_001)),
            "job_expired"
        );
        assert!(active_keys(&db).is_empty());
        assert!(db.collect_job_items(job.id).unwrap().is_empty());
    }

    #[test]
    fn result_at_the_expiry_boundary_is_rejected() {
        let (state, db, client) = new_state();
        enable_subscription(&db, client.id, "a", &["m"]);
        let batch = new_batch(&db, vec![client.id], 3_000);
        let job = deliver_job(&db, batch.batch.id, client.id, &["a"], 3_001);
        let request = result_request(&job.job_uid, vec![ok_item("a", "sk-1")]);

        // Deadline is 183_000 and grace is 10_000. The expirer expires the
        // job at 193_000. The result must not win that race.
        assert_eq!(
            apply_error_code(apply_result(&state, &client, &request, 193_000)),
            "job_expired"
        );
        assert!(active_keys(&db).is_empty());
    }

    #[test]
    fn audit_event_does_not_contain_key() {
        let (state, db, client) = new_state();
        enable_subscription(&db, client.id, "a", &["m"]);
        let batch = new_batch(&db, vec![client.id], 3_000);
        let job = deliver_job(&db, batch.batch.id, client.id, &["a"], 3_001);
        let request = result_request(&job.job_uid, vec![ok_item("a", "sk-secret-1")]);

        apply_result(&state, &client, &request, 4_000).unwrap();

        for event in db.list_collect_events(10).unwrap() {
            assert!(!event.detail.contains("sk-secret-1"));
        }
        let items = db.collect_job_items(job.id).unwrap();
        assert!(!format!("{items:?}").contains("sk-secret-1"));
    }

    #[test]
    fn bad_format_key_writes_a_failed_item_and_no_key() {
        let (state, db, client) = new_state();
        enable_subscription(&db, client.id, "a", &["m"]);
        let batch = new_batch(&db, vec![client.id], 3_000);
        let job = deliver_job(&db, batch.batch.id, client.id, &["a"], 3_001);
        let request = result_request(&job.job_uid, vec![ok_item("a", "sk\u{1}bad")]);

        let applied = apply_result(&state, &client, &request, 4_000).unwrap();

        assert_eq!(applied.job_status, JobStatus::Failed);
        assert!(active_keys(&db).is_empty());
        let item = item_for(&applied.items, "a");
        assert_eq!(item.status, ItemStatus::Failed);
        assert_eq!(item.error_code.as_deref(), Some("bad_format"));
    }

    #[test]
    fn mixed_job_is_partial_and_batch_recomputes_to_partial() {
        let (state, db, client) = new_state();
        let (other, _) = create_client(
            &db,
            &NewCollectClient {
                slug: "cli_b".into(),
                name: "B".into(),
            },
            1_000,
        )
        .unwrap();
        enable_subscription(&db, client.id, "x", &["m"]);
        enable_subscription(&db, client.id, "y", &["m"]);
        enable_subscription(&db, other.id, "x", &["m"]);
        let batch = new_batch(&db, vec![client.id, other.id], 3_000);
        let job = deliver_job(&db, batch.batch.id, client.id, &["x", "y"], 3_001);
        let other_job = deliver_job(&db, batch.batch.id, other.id, &["x"], 3_001);
        db.finish_collect_job(other_job.id, JobStatus::Succeeded, 3_500)
            .unwrap();

        let request = result_request(
            &job.job_uid,
            vec![ok_item("x", "sk-1"), error_item("y", "timeout")],
        );
        let applied = apply_result(&state, &client, &request, 4_000).unwrap();

        assert_eq!(applied.job_status, JobStatus::Partial);
        let stored = db.collect_batch(batch.batch.id).unwrap().unwrap();
        assert_eq!(stored.status, BatchStatus::Partial);
        assert_eq!(stored.clients_ok, 1);
        assert_eq!(stored.clients_failed, 1);
    }

    #[test]
    fn canceled_batch_does_not_change_status_after_a_late_result() {
        let (state, db, client) = new_state();
        enable_subscription(&db, client.id, "a", &["m"]);
        let batch = new_batch(&db, vec![client.id], 3_000);
        let job = deliver_job(&db, batch.batch.id, client.id, &["a"], 3_001);
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE collect_batches SET status = 'canceled' WHERE id = ?1",
                rusqlite::params![batch.batch.id],
            )?;
            Ok(())
        })
        .unwrap();

        let request = result_request(&job.job_uid, vec![ok_item("a", "sk-1")]);
        let applied = apply_result(&state, &client, &request, 4_000).unwrap();

        assert_eq!(applied.job_status, JobStatus::Succeeded);
        let stored = db.collect_batch(batch.batch.id).unwrap().unwrap();
        assert_eq!(stored.status, BatchStatus::Canceled);
    }

    #[test]
    fn client_result_is_recorded_on_success_and_failure() {
        let (state, db, client) = new_state();
        enable_subscription(&db, client.id, "a", &["m"]);
        let batch = new_batch(&db, vec![client.id], 3_000);
        let job = deliver_job(&db, batch.batch.id, client.id, &["a"], 3_001);
        let request = result_request(&job.job_uid, vec![error_item("a", "timeout")]);

        apply_result(&state, &client, &request, 4_000).unwrap();

        let stored = db.collect_client(client.id).unwrap().unwrap();
        assert_eq!(stored.last_error_code.as_deref(), Some("timeout"));
        assert_eq!(stored.last_error, None);
        assert_eq!(stored.last_success_ms, None);

        let second_batch = new_batch(&db, vec![client.id], 5_000);
        let second_job = deliver_job(&db, second_batch.batch.id, client.id, &["a"], 5_001);
        let success = result_request(&second_job.job_uid, vec![ok_item("a", "sk-2")]);
        apply_result(&state, &client, &success, 6_000).unwrap();

        let stored = db.collect_client(client.id).unwrap().unwrap();
        assert_eq!(stored.last_success_ms, Some(6_000));
        assert_eq!(stored.last_error_code, None);
        assert_eq!(stored.last_error, None);
    }

    #[test]
    fn waiting_result_keeps_previous_client_success() {
        let (state, db, client) = new_state();
        enable_subscription(&db, client.id, "a", &["m"]);
        let first = new_batch(&db, vec![client.id], 1_000);
        let first_job = deliver_job(&db, first.batch.id, client.id, &["a"], 1_001);
        apply_result(
            &state,
            &client,
            &result_request(&first_job.job_uid, vec![ok_item("a", "sk-1")]),
            2_000,
        )
        .unwrap();
        let stored = db.collect_client(client.id).unwrap().unwrap();
        assert_eq!(stored.last_success_ms, Some(2_000));

        // The second job asks for a and b. The client reports only a, so the
        // job stays waiting for b. This is not a client failure.
        enable_subscription(&db, client.id, "b", &["m"]);
        let second = new_batch(&db, vec![client.id], 3_000);
        let second_job = deliver_job(&db, second.batch.id, client.id, &["a"], 3_001);
        let applied = apply_result(
            &state,
            &client,
            &result_request(&second_job.job_uid, vec![ok_item("a", "sk-2")]),
            4_000,
        )
        .unwrap();
        assert_eq!(applied.job_status, JobStatus::Partial);

        let stored = db.collect_client(client.id).unwrap().unwrap();
        assert_eq!(stored.last_success_ms, Some(2_000));
        assert_eq!(stored.last_error_code, None);
    }

    #[test]
    fn queued_job_result_is_rejected() {
        let (state, db, client) = new_state();
        enable_subscription(&db, client.id, "a", &["m"]);
        let batch = new_batch(&db, vec![client.id], 3_000);
        let job = batch.jobs[0].clone();
        assert_eq!(job.status, JobStatus::Queued);

        let request = result_request(&job.job_uid, vec![ok_item("a", "sk-1")]);
        assert_eq!(
            apply_error_code(apply_result(&state, &client, &request, 4_000)),
            "bad_request"
        );

        assert!(active_keys(&db).is_empty());
        let stored = db.collect_job_by_uid(&job.job_uid).unwrap().unwrap();
        assert_eq!(stored.status, JobStatus::Queued);
        let rejected = db
            .list_collect_events(10)
            .unwrap()
            .into_iter()
            .find(|event| event.kind == "result_rejected")
            .expect("a result_rejected event must exist");
        assert_eq!(rejected.detail, "code=bad_request");
    }

    #[test]
    fn padded_key_is_trimmed_before_ingest() {
        let (state, db, client) = new_state();
        enable_subscription(&db, client.id, "a", &["m"]);
        let batch = new_batch(&db, vec![client.id], 3_000);
        let job = deliver_job(&db, batch.batch.id, client.id, &["a"], 3_001);
        let request = result_request(&job.job_uid, vec![ok_item("a", "  sk-1  ")]);

        apply_result(&state, &client, &request, 4_000).unwrap();

        let keys = active_keys(&db);
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].key, "sk-1");
        let fingerprint = crate::credentials::hash_token("sk-1");
        let items = db.collect_job_items(job.id).unwrap();
        assert_eq!(
            item_for(&items, "a").key_fingerprint.as_deref(),
            Some(&fingerprint[..8])
        );
    }

    #[test]
    fn result_for_another_client_is_rejected() {
        let (state, db, client) = new_state();
        let (other, _) = create_client(
            &db,
            &NewCollectClient {
                slug: "cli_b".into(),
                name: "B".into(),
            },
            1_000,
        )
        .unwrap();
        enable_subscription(&db, client.id, "a", &["m"]);
        let batch = new_batch(&db, vec![client.id], 3_000);
        let job = deliver_job(&db, batch.batch.id, client.id, &["a"], 3_001);
        let request = result_request(&job.job_uid, vec![ok_item("a", "sk-1")]);

        assert_eq!(
            apply_error_code(apply_result(&state, &other, &request, 4_000)),
            "bad_request"
        );
        assert!(active_keys(&db).is_empty());
    }
}
