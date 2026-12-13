use std::collections::HashSet;
use std::time::Duration;

use anyhow::Result;
use tokio::sync::watch;

use crate::collect::batch::recompute_batch;
use crate::collect::model::{CollectJob, ItemStatus, JobStatus, RequestedSubscription};
use crate::collect::settings::CollectSettings;
use crate::state::AppState;
use crate::store::Db;

/// One job that is ready for a collect client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliverableJob {
    pub job: CollectJob,
    pub subscriptions: Vec<RequestedSubscription>,
    pub budget_ms: u64,
}

/// Pick the next job for one client.
///
/// A queued job comes first. A delivered job comes back when the redelivery
/// delay passed, or when the client now reports a subscription that the job
/// skipped at delivery. The function never expires or fails a job. A job
/// without a reported subscription stays queued for the next poll.
pub fn take_next_job(
    db: &Db,
    client_id: i64,
    current_subscriptions: &[String],
    settings: &CollectSettings,
    now_ms: i64,
) -> Result<Option<DeliverableJob>> {
    let candidate = match db.next_queued_collect_job(client_id)? {
        Some(job) => job,
        None => {
            let cutoff_ms = now_ms - (settings.redeliver_after_secs as i64) * 1_000;
            match db.next_redeliverable_collect_job(client_id, cutoff_ms, now_ms)? {
                Some(job) => job,
                None => match redeliverable_after_a_new_report(
                    db,
                    client_id,
                    current_subscriptions,
                    now_ms,
                )? {
                    Some(job) => job,
                    None => return Ok(None),
                },
            }
        }
    };

    let remaining_ms = candidate.deadline_at_ms - now_ms;
    if remaining_ms <= 0 {
        return Ok(None);
    }
    let budget_ms = candidate.budget_ms.min(remaining_ms as u64);
    if budget_ms == 0 {
        return Ok(None);
    }

    let items = db.collect_job_items(candidate.id)?;
    let succeeded: HashSet<&str> = items
        .iter()
        .filter(|item| item.status == ItemStatus::Success)
        .map(|item| item.name.as_str())
        .collect();
    let subscriptions: Vec<RequestedSubscription> = candidate
        .requested_subscriptions
        .iter()
        .filter(|subscription| !succeeded.contains(subscription.name.as_str()))
        .filter(|subscription| current_subscriptions.contains(&subscription.name))
        .cloned()
        .collect();
    if subscriptions.is_empty() {
        // The client did not report a requested subscription yet. Keep the
        // job queued. A later poll can deliver it. Do not write skip items:
        // the job is still waiting for the client.
        return Ok(None);
    }

    // Record only the requested subscriptions that this delivery does not
    // include. A later report can replace a skip with a result.
    for subscription in &candidate.requested_subscriptions {
        if succeeded.contains(subscription.name.as_str())
            || current_subscriptions.contains(&subscription.name)
        {
            continue;
        }
        db.insert_skipped_collect_item(candidate.id, subscription, now_ms)?;
    }

    let job = db.mark_collect_job_delivered(candidate.id, now_ms)?;
    if let Some(batch_id) = job.batch_id {
        db.start_collect_batch_if_queued(batch_id, now_ms)?;
    }
    Ok(Some(DeliverableJob {
        job,
        subscriptions,
        budget_ms,
    }))
}

/// Find a delivered job that the client can continue after a new report.
///
/// A subscription that was skipped as `unavailable` can become available on a
/// later poll. The job then goes back to the client before the regular
/// redelivery delay. A job without a skipped match waits for the delay.
fn redeliverable_after_a_new_report(
    db: &Db,
    client_id: i64,
    current_subscriptions: &[String],
    now_ms: i64,
) -> Result<Option<CollectJob>> {
    if current_subscriptions.is_empty() {
        return Ok(None);
    }
    let Some(job) = db.active_collect_job(client_id)? else {
        return Ok(None);
    };
    if job.status != JobStatus::Delivered || job.deadline_at_ms <= now_ms {
        return Ok(None);
    }
    let newly_reported = db.collect_job_items(job.id)?.into_iter().any(|item| {
        item.status == ItemStatus::Skipped
            && item.error_code.as_deref() == Some("unavailable")
            && current_subscriptions.contains(&item.name)
    });
    Ok(newly_reported.then_some(job))
}

/// Expire jobs after their deadline. Queued jobs expire at the deadline.
/// Delivered jobs expire after the deadline plus the result grace.
pub fn expire_jobs(db: &Db, settings: &CollectSettings, now_ms: i64) -> Result<Vec<i64>> {
    let grace_ms = (settings.result_grace_secs as i64) * 1_000;
    let batch_ids = db.expire_collect_jobs(grace_ms, now_ms)?;
    for batch_id in &batch_ids {
        recompute_batch(db, *batch_id, now_ms)?;
    }
    Ok(batch_ids)
}

/// Recover delivered jobs after a service restart.
pub fn recover_orphans(db: &Db, _settings: &CollectSettings, now_ms: i64) -> Result<Vec<i64>> {
    let batch_ids = db.recover_collect_orphans(now_ms)?;
    for batch_id in &batch_ids {
        recompute_batch(db, *batch_id, now_ms)?;
    }
    Ok(batch_ids)
}

/// Run the collect job expirer.
pub async fn run_expirer(state: AppState, mut shutdown: watch::Receiver<bool>) {
    tracing::info!("collect expirer started");
    loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
        }

        let settings = match CollectSettings::load(&state.db) {
            Ok(settings) => settings,
            Err(error) => {
                tracing::warn!(%error, "cannot read collect settings");
                continue;
            }
        };
        if !settings.enabled {
            continue;
        }

        match expire_jobs(&state.db, &settings, crate::now_ms()) {
            Ok(batch_ids) => {
                tracing::debug!(batches = batch_ids.len(), "collect jobs expired");
            }
            Err(error) => tracing::warn!(%error, "cannot expire collect jobs"),
        }
    }
    tracing::info!("collect expirer stopped");
}

#[cfg(test)]
mod tests {
    use rusqlite::params;

    use super::*;
    use crate::collect::auth::{NewCollectClient, create_client};
    use crate::collect::batch::{BatchCreation, BatchOverrides, NewBatch, create_batch};
    use crate::collect::model::{BatchStatus, CollectTrigger, ItemStatus, JobStatus};
    use crate::collect::subscription::CollectSubscriptionPatch;

    fn new_client(db: &Db, slug: &str, now_ms: i64) -> i64 {
        create_client(
            db,
            &NewCollectClient {
                slug: slug.into(),
                name: slug.into(),
            },
            now_ms,
        )
        .unwrap()
        .0
        .id
    }

    fn enable_subscription(db: &Db, client_id: i64, local_name: &str) {
        let client = db.collect_client(client_id).unwrap().unwrap();
        let name = format!("{}/{local_name}", client.slug);
        db.upsert_collect_subscriptions(client_id, std::slice::from_ref(&name), 10)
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
            20,
        )
        .unwrap();
    }

    fn make_batch(
        db: &Db,
        client_ids: Vec<i64>,
        settings: &CollectSettings,
        now_ms: i64,
    ) -> BatchCreation {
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
            settings,
            now_ms,
        )
        .unwrap()
    }

    fn set_job_succeeded(db: &Db, job_id: i64, now_ms: i64) {
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE collect_jobs SET status = 'succeeded', finished_at_ms = ?2
                  WHERE id = ?1",
                params![job_id, now_ms],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn set_job_item_success(db: &Db, job_id: i64, name: &str, now_ms: i64) {
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO collect_job_items (job_id, name, status, models, created_at_ms)
                 VALUES (?1, ?2, 'success', '[\"m\"]', ?3)
                 ON CONFLICT(job_id, name) DO UPDATE SET status = 'success'",
                params![job_id, name, now_ms],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn job_status(db: &Db, job_id: i64) -> JobStatus {
        db.with_conn(|conn| {
            let raw: String = conn.query_row(
                "SELECT status FROM collect_jobs WHERE id = ?1",
                params![job_id],
                |row| row.get(0),
            )?;
            Ok(JobStatus::parse(&raw).unwrap())
        })
        .unwrap()
    }

    #[test]
    fn take_next_job_filters_unavailable_subscriptions_and_marks_delivered() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client, "a");
        enable_subscription(&db, client, "b");
        let creation = make_batch(&db, vec![client], &settings, 0);
        let job_id = creation.jobs[0].id;

        let deliverable = take_next_job(&db, client, &["cli_a/a".to_string()], &settings, 1_000)
            .unwrap()
            .unwrap();

        assert_eq!(deliverable.job.id, job_id);
        assert_eq!(deliverable.job.status, JobStatus::Delivered);
        assert_eq!(deliverable.job.attempt, 1);
        assert_eq!(deliverable.job.delivered_at_ms, Some(1_000));
        assert_eq!(deliverable.subscriptions.len(), 1);
        assert_eq!(deliverable.subscriptions[0].name, "cli_a/a");
        assert_eq!(deliverable.budget_ms, 60_000);

        let items = db.collect_job_items(job_id).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "cli_a/b");
        assert_eq!(items[0].status, ItemStatus::Skipped);
        assert_eq!(items[0].error_code.as_deref(), Some("unavailable"));

        let batch = db.collect_batch(creation.batch.id).unwrap().unwrap();
        assert_eq!(batch.status, BatchStatus::Running);
        assert_eq!(batch.started_at_ms, Some(1_000));
    }

    #[test]
    fn delivery_records_start_time_after_a_client_has_no_reported_subscriptions() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let waiting_client = new_client(&db, "cli_a", 1);
        let delivered_client = new_client(&db, "cli_b", 1);
        enable_subscription(&db, waiting_client, "a");
        enable_subscription(&db, delivered_client, "a");
        let creation = make_batch(&db, vec![waiting_client, delivered_client], &settings, 0);

        // Client A reports no subscriptions. Its job stays queued. The batch
        // has no delivery, so it does not start.
        let none = take_next_job(&db, waiting_client, &[], &settings, 1_000).unwrap();
        assert!(none.is_none());
        let batch = db.collect_batch(creation.batch.id).unwrap().unwrap();
        assert_eq!(batch.status, BatchStatus::Queued);
        assert_eq!(batch.started_at_ms, None);
        let waiting_job = creation
            .jobs
            .iter()
            .find(|job| job.client_id == waiting_client)
            .unwrap();
        let stored = db
            .collect_job_by_uid(&waiting_job.job_uid)
            .unwrap()
            .unwrap();
        assert_eq!(stored.status, JobStatus::Queued);

        // Client B takes its job. The start time must be recorded now.
        take_next_job(&db, delivered_client, &["cli_b/a".into()], &settings, 2_000)
            .unwrap()
            .unwrap();
        let batch = db.collect_batch(creation.batch.id).unwrap().unwrap();
        assert_eq!(batch.status, BatchStatus::Running);
        assert_eq!(batch.started_at_ms, Some(2_000));
    }

    #[test]
    fn no_reported_subscription_keeps_the_job_queued() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client, "a");
        enable_subscription(&db, client, "b");
        let creation = make_batch(&db, vec![client], &settings, 0);
        let job_id = creation.jobs[0].id;

        let deliverable = take_next_job(&db, client, &[], &settings, 1_000).unwrap();

        assert!(deliverable.is_none());
        let jobs = db.collect_batch_jobs(creation.batch.id).unwrap();
        assert_eq!(jobs[0].status, JobStatus::Queued);
        assert_eq!(jobs[0].attempt, 0);
        assert_eq!(jobs[0].finished_at_ms, None);
        assert!(db.collect_job_items(job_id).unwrap().is_empty());

        let batch = db.collect_batch(creation.batch.id).unwrap().unwrap();
        assert_eq!(batch.status, BatchStatus::Queued);
        assert_eq!(batch.finished_at_ms, None);
        assert_eq!(batch.clients_failed, 0);
    }

    #[test]
    fn a_later_report_delivers_the_waiting_job() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client, "max");
        let creation = make_batch(&db, vec![client], &settings, 0);
        let job_id = creation.jobs[0].id;

        // The client reports a different subscription. The job waits.
        assert!(
            take_next_job(&db, client, &["cli_a/other".into()], &settings, 1_000)
                .unwrap()
                .is_none()
        );
        assert_eq!(job_status(&db, job_id), JobStatus::Queued);
        assert!(db.collect_job_items(job_id).unwrap().is_empty());

        // The client reports the requested subscription. The same job is
        // delivered without a new batch.
        let deliverable = take_next_job(&db, client, &["cli_a/max".into()], &settings, 2_000)
            .unwrap()
            .expect("the job must be delivered after the report");
        assert_eq!(deliverable.job.id, job_id);
        assert_eq!(deliverable.subscriptions[0].name, "cli_a/max");
        assert_eq!(job_status(&db, job_id), JobStatus::Delivered);
    }

    #[test]
    fn redelivery_does_not_repeat_a_succeeded_subscription() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client, "a");
        enable_subscription(&db, client, "b");
        let creation = make_batch(&db, vec![client], &settings, 0);
        let job_id = creation.jobs[0].id;

        // The first delivery includes a. b is skipped as unavailable.
        take_next_job(&db, client, &["cli_a/a".into()], &settings, 1_000)
            .unwrap()
            .unwrap();
        set_job_item_success(&db, job_id, "cli_a/a", 1_500);

        // The client now reports b. The redelivery holds only b.
        let deliverable = take_next_job(
            &db,
            client,
            &["cli_a/a".into(), "cli_a/b".into()],
            &settings,
            2_000,
        )
        .unwrap()
        .expect("the pending subscription must be delivered early");
        let names: Vec<&str> = deliverable
            .subscriptions
            .iter()
            .map(|subscription| subscription.name.as_str())
            .collect();
        assert_eq!(names, ["cli_a/b"]);
    }

    #[test]
    fn a_new_report_redelivers_before_the_redelivery_delay() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client, "a");
        enable_subscription(&db, client, "b");
        make_batch(&db, vec![client], &settings, 0);

        take_next_job(&db, client, &["cli_a/a".into()], &settings, 1_000)
            .unwrap()
            .unwrap();

        // The regular redelivery delay is 120 seconds.
        assert!(
            take_next_job(&db, client, &["cli_a/a".into()], &settings, 2_000)
                .unwrap()
                .is_none()
        );
        // A matching skipped subscription allows an early redelivery.
        let deliverable = take_next_job(
            &db,
            client,
            &["cli_a/a".into(), "cli_a/b".into()],
            &settings,
            3_000,
        )
        .unwrap()
        .expect("the new report must allow an early redelivery");
        let names: Vec<&str> = deliverable
            .subscriptions
            .iter()
            .map(|subscription| subscription.name.as_str())
            .collect();
        assert_eq!(names, ["cli_a/a", "cli_a/b"]);
    }

    #[test]
    fn redelivery_increments_attempt_only_on_second_delivery() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client, "a");
        let creation = make_batch(&db, vec![client], &settings, 0);
        let job_id = creation.jobs[0].id;

        let first = take_next_job(&db, client, &["cli_a/a".into()], &settings, 1_000)
            .unwrap()
            .unwrap();
        assert_eq!(first.job.attempt, 1);

        // The redelivery delay is 120 seconds. This call is too early.
        assert!(
            take_next_job(&db, client, &["cli_a/a".into()], &settings, 2_000)
                .unwrap()
                .is_none()
        );

        let second = take_next_job(&db, client, &["cli_a/a".into()], &settings, 121_000)
            .unwrap()
            .unwrap();
        assert_eq!(second.job.id, job_id);
        assert_eq!(second.job.status, JobStatus::Delivered);
        assert_eq!(second.job.attempt, 2);
        assert_eq!(second.job.delivered_at_ms, Some(121_000));
    }

    #[test]
    fn take_next_job_never_expires_after_deadline() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let delivered_client = new_client(&db, "cli_a", 1);
        let queued_client = new_client(&db, "cli_b", 1);
        enable_subscription(&db, delivered_client, "a");
        enable_subscription(&db, queued_client, "a");
        let batch = make_batch(&db, vec![delivered_client, queued_client], &settings, 0);
        let delivered_job = batch
            .jobs
            .iter()
            .find(|job| job.client_id == delivered_client)
            .unwrap()
            .id;
        let queued_job = batch
            .jobs
            .iter()
            .find(|job| job.client_id == queued_client)
            .unwrap()
            .id;

        take_next_job(&db, delivered_client, &["cli_a/a".into()], &settings, 1_000)
            .unwrap()
            .unwrap();

        // The deadline is 180 seconds. Grace is 10 seconds. This time is
        // after the deadline and before the grace end.
        let after_deadline = 180_001;
        assert!(
            take_next_job(
                &db,
                delivered_client,
                &["cli_a/a".into()],
                &settings,
                after_deadline
            )
            .unwrap()
            .is_none()
        );
        assert!(
            take_next_job(
                &db,
                queued_client,
                &["cli_b/a".into()],
                &settings,
                after_deadline
            )
            .unwrap()
            .is_none()
        );

        assert_eq!(
            db.collect_batch_jobs(batch.batch.id)
                .unwrap()
                .into_iter()
                .find(|job| job.id == delivered_job)
                .unwrap()
                .status,
            JobStatus::Delivered
        );
        assert_eq!(job_status(&db, queued_job), JobStatus::Queued);
    }

    #[test]
    fn expires_queued_job_at_deadline() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client, "a");
        let creation = make_batch(&db, vec![client], &settings, 0);
        let job_id = creation.jobs[0].id;

        // The deadline is 180_000 ms. A queued job does not get the grace.
        assert!(expire_jobs(&db, &settings, 179_999).unwrap().is_empty());
        assert_eq!(job_status(&db, job_id), JobStatus::Queued);

        let batch_ids = expire_jobs(&db, &settings, 180_000).unwrap();
        assert_eq!(batch_ids, vec![creation.batch.id]);
        let jobs = db.collect_batch_jobs(creation.batch.id).unwrap();
        assert_eq!(jobs[0].status, JobStatus::Expired);
        assert_eq!(
            jobs[0].error_code.as_deref(),
            Some("subscription_not_reported")
        );
        assert_eq!(jobs[0].finished_at_ms, Some(180_000));

        let batch = db.collect_batch(creation.batch.id).unwrap().unwrap();
        assert_eq!(batch.status, BatchStatus::Failed);
        assert_eq!(batch.finished_at_ms, Some(180_000));
    }

    #[test]
    fn expires_delivered_job_after_deadline_plus_grace() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client, "a");
        let creation = make_batch(&db, vec![client], &settings, 0);
        let job_id = creation.jobs[0].id;
        take_next_job(&db, client, &["cli_a/a".into()], &settings, 1_000)
            .unwrap()
            .expect("the job must be delivered");

        // The deadline is 180_000 ms and the grace is 10_000 ms.
        assert!(expire_jobs(&db, &settings, 189_999).unwrap().is_empty());
        assert_eq!(job_status(&db, job_id), JobStatus::Delivered);

        let batch_ids = expire_jobs(&db, &settings, 190_000).unwrap();
        assert_eq!(batch_ids, vec![creation.batch.id]);
        let jobs = db.collect_batch_jobs(creation.batch.id).unwrap();
        assert_eq!(jobs[0].status, JobStatus::Expired);
        assert_eq!(jobs[0].error_code.as_deref(), Some("result_timeout"));
        assert_eq!(jobs[0].finished_at_ms, Some(190_000));
    }

    #[test]
    fn expire_keeps_a_successful_item_as_partial() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client, "a");
        enable_subscription(&db, client, "b");
        let creation = make_batch(&db, vec![client], &settings, 0);
        let job_id = creation.jobs[0].id;
        take_next_job(&db, client, &["cli_a/a".into()], &settings, 1_000)
            .unwrap()
            .expect("the job must be delivered");
        set_job_item_success(&db, job_id, "cli_a/a", 1_500);

        let batch_ids = expire_jobs(&db, &settings, 190_000).unwrap();

        assert_eq!(batch_ids, vec![creation.batch.id]);
        let jobs = db.collect_batch_jobs(creation.batch.id).unwrap();
        assert_eq!(jobs[0].status, JobStatus::Partial);
        assert_eq!(jobs[0].error_code.as_deref(), Some("result_timeout"));
        assert_eq!(jobs[0].finished_at_ms, Some(190_000));

        let batch = db.collect_batch(creation.batch.id).unwrap().unwrap();
        assert_eq!(batch.status, BatchStatus::Partial);
        assert_eq!(batch.clients_failed, 1);
        assert_eq!(batch.note.as_deref(), Some("result_timeout"));
    }

    #[test]
    fn expire_marks_all_success_items_as_succeeded_without_error() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client, "a");
        let creation = make_batch(&db, vec![client], &settings, 0);
        let job_id = creation.jobs[0].id;
        take_next_job(&db, client, &["cli_a/a".into()], &settings, 1_000)
            .unwrap()
            .expect("the job must be delivered");
        set_job_item_success(&db, job_id, "cli_a/a", 1_500);

        let batch_ids = expire_jobs(&db, &settings, 190_000).unwrap();

        assert_eq!(batch_ids, vec![creation.batch.id]);
        let jobs = db.collect_batch_jobs(creation.batch.id).unwrap();
        assert_eq!(jobs[0].status, JobStatus::Succeeded);
        assert_eq!(jobs[0].error_code, None);
        assert_eq!(jobs[0].finished_at_ms, Some(190_000));

        let batch = db.collect_batch(creation.batch.id).unwrap().unwrap();
        assert_eq!(batch.status, BatchStatus::Success);
        assert_eq!(batch.note, None);
    }

    #[test]
    fn recover_orphans_fails_delivered_recomputes_batch_and_keeps_queued() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let delivered_client = new_client(&db, "cli_a", 1);
        let queued_client = new_client(&db, "cli_b", 1);
        enable_subscription(&db, delivered_client, "a");
        enable_subscription(&db, queued_client, "a");
        let batch = make_batch(&db, vec![delivered_client, queued_client], &settings, 0);
        let delivered_job = batch
            .jobs
            .iter()
            .find(|job| job.client_id == delivered_client)
            .unwrap()
            .id;
        let queued_job = batch
            .jobs
            .iter()
            .find(|job| job.client_id == queued_client)
            .unwrap()
            .id;
        take_next_job(&db, delivered_client, &["cli_a/a".into()], &settings, 1_000)
            .unwrap()
            .unwrap();

        let batch_ids = recover_orphans(&db, &settings, 2_000).unwrap();

        assert_eq!(batch_ids, vec![batch.batch.id]);
        let jobs = db.collect_batch_jobs(batch.batch.id).unwrap();
        let delivered = jobs.iter().find(|job| job.id == delivered_job).unwrap();
        assert_eq!(delivered.status, JobStatus::Failed);
        assert_eq!(delivered.error_code.as_deref(), Some("server_restart"));
        assert_eq!(delivered.finished_at_ms, Some(2_000));
        let queued = jobs.iter().find(|job| job.id == queued_job).unwrap();
        assert_eq!(queued.status, JobStatus::Queued);

        let batch = db.collect_batch(batch.batch.id).unwrap().unwrap();
        assert_eq!(batch.clients_failed, 1);
        assert_eq!(batch.status, BatchStatus::Running);
    }

    #[test]
    fn recover_orphans_keeps_successful_items_as_partial() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client, "a");
        enable_subscription(&db, client, "b");
        let creation = make_batch(&db, vec![client], &settings, 0);
        let job_id = creation.jobs[0].id;
        take_next_job(&db, client, &["cli_a/a".into()], &settings, 1_000)
            .unwrap()
            .expect("the job must be delivered");
        set_job_item_success(&db, job_id, "cli_a/a", 1_500);

        let batch_ids = recover_orphans(&db, &settings, 2_000).unwrap();

        assert_eq!(batch_ids, vec![creation.batch.id]);
        let jobs = db.collect_batch_jobs(creation.batch.id).unwrap();
        assert_eq!(jobs[0].status, JobStatus::Partial);
        assert_eq!(jobs[0].error_code.as_deref(), Some("server_restart"));
        assert_eq!(jobs[0].finished_at_ms, Some(2_000));

        let batch = db.collect_batch(creation.batch.id).unwrap().unwrap();
        assert_eq!(batch.status, BatchStatus::Partial);
    }

    #[test]
    fn recover_marks_all_success_items_as_succeeded_without_error() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client, "a");
        let creation = make_batch(&db, vec![client], &settings, 0);
        let job_id = creation.jobs[0].id;
        take_next_job(&db, client, &["cli_a/a".into()], &settings, 1_000)
            .unwrap()
            .expect("the job must be delivered");
        set_job_item_success(&db, job_id, "cli_a/a", 1_500);

        let batch_ids = recover_orphans(&db, &settings, 2_000).unwrap();

        assert_eq!(batch_ids, vec![creation.batch.id]);
        let jobs = db.collect_batch_jobs(creation.batch.id).unwrap();
        assert_eq!(jobs[0].status, JobStatus::Succeeded);
        assert_eq!(jobs[0].error_code, None);
        assert_eq!(jobs[0].finished_at_ms, Some(2_000));

        let batch = db.collect_batch(creation.batch.id).unwrap().unwrap();
        assert_eq!(batch.status, BatchStatus::Success);
        assert_eq!(batch.note, None);
    }

    #[test]
    fn take_next_job_prefers_a_queued_job_over_a_redeliverable_delivered_job() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client, "a");
        let creation = make_batch(&db, vec![client], &settings, 0);
        let queued_job = creation.jobs[0].id;

        // The schema allows one active job per client. Remove the index to
        // make a queued and a delivered job for one client.
        db.with_conn(|conn| {
            conn.execute_batch("DROP INDEX ux_collect_jobs_active_client")?;
            Ok(())
        })
        .unwrap();
        let delivered = db
            .create_collect_job(
                creation.batch.id,
                client,
                CollectTrigger::Manual,
                &creation.jobs[0].requested_subscriptions,
                settings.budget_ms,
                180_000,
                0,
            )
            .unwrap();
        db.mark_collect_job_delivered(delivered.id, 1_000).unwrap();

        let chosen = take_next_job(&db, client, &["cli_a/a".into()], &settings, 121_000)
            .unwrap()
            .unwrap();

        assert_eq!(chosen.job.id, queued_job);
        assert_eq!(chosen.job.attempt, 1);
    }

    #[test]
    fn filtered_subscription_is_not_inserted_twice_on_second_call() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client, "a");
        enable_subscription(&db, client, "b");
        let creation = make_batch(&db, vec![client], &settings, 0);
        let job_id = creation.jobs[0].id;

        take_next_job(&db, client, &["cli_a/a".into()], &settings, 1_000)
            .unwrap()
            .unwrap();
        let second = take_next_job(&db, client, &["cli_a/a".into()], &settings, 121_000)
            .unwrap()
            .unwrap();
        assert_eq!(second.job.attempt, 2);

        let items = db.collect_job_items(job_id).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "cli_a/b");
        assert_eq!(items[0].created_at_ms, 1_000);
    }

    #[test]
    fn cancel_collect_batch_cancels_active_jobs_and_finishes_the_batch() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let delivered_client = new_client(&db, "cli_a", 1);
        let queued_client = new_client(&db, "cli_b", 1);
        enable_subscription(&db, delivered_client, "a");
        enable_subscription(&db, queued_client, "a");
        let batch = make_batch(&db, vec![delivered_client, queued_client], &settings, 0);
        take_next_job(&db, delivered_client, &["cli_a/a".into()], &settings, 1_000)
            .unwrap()
            .unwrap();

        db.cancel_collect_batch(batch.batch.id, 2_000).unwrap();

        for job in db.collect_batch_jobs(batch.batch.id).unwrap() {
            assert_eq!(job.status, JobStatus::Canceled);
            assert_eq!(job.finished_at_ms, Some(2_000));
        }
        let canceled = db.collect_batch(batch.batch.id).unwrap().unwrap();
        assert_eq!(canceled.status, BatchStatus::Canceled);
        assert_eq!(canceled.finished_at_ms, Some(2_000));

        assert!(db.cancel_collect_batch(batch.batch.id, 3_000).is_err());
        assert!(db.cancel_collect_batch(999, 3_000).is_err());
    }

    #[test]
    fn expire_jobs_recomputes_affected_batch_to_partial() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let expiring_client = new_client(&db, "cli_a", 1);
        let succeeded_client = new_client(&db, "cli_b", 1);
        enable_subscription(&db, expiring_client, "a");
        enable_subscription(&db, succeeded_client, "a");
        let batch = make_batch(&db, vec![expiring_client, succeeded_client], &settings, 0);
        let succeeded_job = batch
            .jobs
            .iter()
            .find(|job| job.client_id == succeeded_client)
            .unwrap()
            .id;
        set_job_succeeded(&db, succeeded_job, 500);

        let batch_ids = expire_jobs(&db, &settings, 180_000).unwrap();

        assert_eq!(batch_ids, vec![batch.batch.id]);
        let recomputed = db.collect_batch(batch.batch.id).unwrap().unwrap();
        assert_eq!(recomputed.status, BatchStatus::Partial);
        assert_eq!(recomputed.clients_ok, 1);
        assert_eq!(recomputed.clients_failed, 1);
    }

    #[test]
    fn server_managed_subscription_is_delivered_before_the_first_report() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client, "x");
        db.mark_all_collect_subscriptions_unavailable(client, 30)
            .unwrap();
        make_batch(&db, vec![client], &settings, 100);

        let deliverable = take_next_job(&db, client, &["cli_a/x".into()], &settings, 1_000)
            .unwrap()
            .expect("the server-managed subscription must be deliverable");
        assert_eq!(deliverable.subscriptions[0].name, "cli_a/x");
    }

    #[test]
    fn take_next_job_uses_job_budget() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client, "a");
        let creation = create_batch(
            &db,
            &NewBatch {
                label: None,
                client_ids: vec![client],
                subscription_names: None,
                trigger: CollectTrigger::Manual,
                parent_batch_id: None,
                schedule_id: None,
                requested_by: None,
                overrides: BatchOverrides {
                    subscription_timeout_ms: None,
                    budget_ms: Some(20_000),
                    job_deadline_secs: None,
                },
            },
            &settings,
            0,
        )
        .unwrap();

        let deliverable = take_next_job(&db, client, &["cli_a/a".into()], &settings, 1_000)
            .unwrap()
            .unwrap();

        assert_eq!(deliverable.job.id, creation.jobs[0].id);
        assert_eq!(deliverable.budget_ms, 20_000);
    }

    #[test]
    fn take_next_job_returns_the_smaller_budget() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client, "a");
        let creation = make_batch(&db, vec![client], &settings, 0);

        // Deadline is 180_000 ms. At 130_000 ms only 50_000 ms remain.
        let deliverable = take_next_job(&db, client, &["cli_a/a".into()], &settings, 130_000)
            .unwrap()
            .unwrap();

        assert_eq!(deliverable.job.id, creation.jobs[0].id);
        assert_eq!(deliverable.budget_ms, 50_000);
    }
}
