use std::collections::HashSet;

use anyhow::{Result, anyhow, bail};
use rusqlite::{TransactionBehavior, params};

use crate::collect::model::{
    BatchStatus, ClientStatus, CollectBatch, CollectJob, CollectTrigger, JobStatus,
    RequestedSubscription,
};
use crate::collect::settings::CollectSettings;
use crate::collect::store::new_job_uid;
use crate::store::Db;

/// Optional per-batch overrides for collect timing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BatchOverrides {
    pub subscription_timeout_ms: Option<u64>,
    pub budget_ms: Option<u64>,
    pub job_deadline_secs: Option<u64>,
}

/// Input values for one manual or scheduled batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewBatch {
    pub label: Option<String>,
    pub client_ids: Vec<i64>,
    pub subscription_names: Option<Vec<String>>,
    pub trigger: CollectTrigger,
    pub parent_batch_id: Option<i64>,
    pub schedule_id: Option<i64>,
    pub requested_by: Option<String>,
    pub overrides: BatchOverrides,
}

/// One client that the batch did not turn into a job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedClient {
    pub client_id: i64,
    pub reason: &'static str,
}

/// Result of one batch creation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchCreation {
    pub batch: CollectBatch,
    pub jobs: Vec<CollectJob>,
    pub skipped: Vec<SkippedClient>,
}

/// Create one batch, its jobs, and its audit event in one transaction.
pub fn create_batch(
    db: &Db,
    input: &NewBatch,
    settings: &CollectSettings,
    now_ms: i64,
) -> Result<BatchCreation> {
    // Remove duplicate client ids. Keep the first position of each id.
    let mut seen = HashSet::new();
    let client_ids: Vec<i64> = input
        .client_ids
        .iter()
        .copied()
        .filter(|id| seen.insert(*id))
        .collect();
    let clients_total = client_ids.len() as i64;
    let subscription_timeout_ms = input
        .overrides
        .subscription_timeout_ms
        .unwrap_or(settings.subscription_timeout_ms);
    let budget_ms = input.overrides.budget_ms.unwrap_or(settings.budget_ms);
    let deadline_secs = input
        .overrides
        .job_deadline_secs
        .unwrap_or(settings.job_deadline_secs);

    // Read phase. Decide the job set and the skip reasons.
    let mut planned: Vec<(i64, Vec<RequestedSubscription>)> = Vec::new();
    let mut skipped: Vec<SkippedClient> = Vec::new();
    for &client_id in &client_ids {
        let Some(client) = db.collect_client(client_id)? else {
            skipped.push(SkippedClient {
                client_id,
                reason: "not_found",
            });
            continue;
        };
        match client.status {
            ClientStatus::Disabled => {
                skipped.push(SkippedClient {
                    client_id,
                    reason: "disabled",
                });
                continue;
            }
            ClientStatus::Revoked => {
                skipped.push(SkippedClient {
                    client_id,
                    reason: "revoked",
                });
                continue;
            }
            ClientStatus::Active => {}
        }
        if db.active_collect_job(client_id)?.is_some() {
            skipped.push(SkippedClient {
                client_id,
                reason: "busy",
            });
            continue;
        }

        let mut subscriptions: Vec<_> = db
            .list_collect_subscriptions(client_id)?
            .into_iter()
            .filter(|subscription| subscription.enabled && !subscription.models.is_empty())
            .collect();
        let had_configured = !subscriptions.is_empty();
        if let Some(keys) = &input.subscription_names {
            subscriptions.retain(|subscription| keys.contains(&subscription.name));
        }
        subscriptions.sort_by(|left, right| {
            right
                .available
                .cmp(&left.available)
                .then_with(|| left.name.cmp(&right.name))
        });
        subscriptions.truncate(settings.max_subscriptions_per_job as usize);
        if subscriptions.is_empty() {
            skipped.push(SkippedClient {
                client_id,
                reason: if had_configured {
                    "no_selected_subscriptions"
                } else {
                    "no_subscriptions"
                },
            });
            continue;
        }
        let requested_subscriptions = subscriptions
            .into_iter()
            .map(|subscription| RequestedSubscription {
                name: subscription.name,
                models: subscription.models,
                timeout_ms: subscription_timeout_ms,
            })
            .collect();
        planned.push((client_id, requested_subscriptions));
    }

    let clients_skipped = skipped.len() as i64;
    let failure_note = skipped
        .first()
        .map(|skipped| skipped.reason)
        .filter(|reason| skipped.iter().all(|skipped| skipped.reason == *reason))
        .unwrap_or("no_eligible_clients");
    let batch_id = db.with_conn(|conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO collect_batches
                (label, trigger, status, parent_batch_id, schedule_id, requested_by,
                 clients_total, clients_ok, clients_failed, clients_skipped,
                 subscription_timeout_ms, budget_ms, job_deadline_secs, created_at_ms)
             VALUES (?1, ?2, 'queued', ?3, ?4, ?5, ?6, 0, 0, ?7, ?8, ?9, ?10, ?11)",
            params![
                input.label,
                input.trigger.as_str(),
                input.parent_batch_id,
                input.schedule_id,
                input.requested_by,
                clients_total,
                clients_skipped,
                subscription_timeout_ms as i64,
                budget_ms as i64,
                deadline_secs as i64,
                now_ms,
            ],
        )?;
        let batch_id = tx.last_insert_rowid();

        let deadline_at_ms = now_ms + (deadline_secs as i64) * 1_000;
        for (client_id, requested_subscriptions) in &planned {
            let requested_subscriptions = serde_json::to_string(requested_subscriptions)?;
            tx.execute(
                "INSERT INTO collect_jobs
                    (job_uid, batch_id, client_id, trigger, status,
                     requested_subscriptions, attempt, budget_ms, created_at_ms,
                     delivered_at_ms, deadline_at_ms, finished_at_ms)
                 VALUES (?1, ?2, ?3, ?4, 'queued', ?5, 0, ?6, ?7, NULL, ?8, NULL)",
                params![
                    new_job_uid(),
                    batch_id,
                    client_id,
                    input.trigger.as_str(),
                    requested_subscriptions,
                    budget_ms as i64,
                    now_ms,
                    deadline_at_ms,
                ],
            )?;
        }

        if planned.is_empty() {
            tx.execute(
                "UPDATE collect_batches
                    SET status = 'failed', note = ?2, finished_at_ms = ?3
                  WHERE id = ?1",
                params![batch_id, failure_note, now_ms],
            )?;
        }

        tx.execute(
            "INSERT INTO collect_events
                (at_ms, actor, kind, severity, client_id, batch_id, job_id, detail)
             VALUES (?1, ?2, 'batch_created', 'info', NULL, ?3, NULL, ?4)",
            params![
                now_ms,
                input
                    .requested_by
                    .clone()
                    .unwrap_or_else(|| "system".to_string()),
                batch_id,
                input.label.clone().unwrap_or_default(),
            ],
        )?;
        tx.commit()?;
        Ok(batch_id)
    })?;

    let batch = db
        .collect_batch(batch_id)?
        .ok_or_else(|| anyhow!("批次 {batch_id} 不存在"))?;
    let jobs = db.collect_batch_jobs(batch_id)?;
    Ok(BatchCreation {
        batch,
        jobs,
        skipped,
    })
}

/// Recompute the status and counts of one batch from its jobs.
pub fn recompute_batch(db: &Db, batch_id: i64, now_ms: i64) -> Result<CollectBatch> {
    let Some(batch) = db.collect_batch(batch_id)? else {
        bail!("批次 {batch_id} 不存在");
    };
    let jobs = db.collect_batch_jobs(batch_id)?;

    let clients_ok = jobs
        .iter()
        .filter(|job| job.status == JobStatus::Succeeded)
        .count() as i64;
    let clients_failed = jobs
        .iter()
        .filter(|job| {
            matches!(
                job.status,
                JobStatus::Partial | JobStatus::Failed | JobStatus::Expired | JobStatus::Canceled
            )
        })
        .count() as i64;
    let has_active = jobs
        .iter()
        .any(|job| matches!(job.status, JobStatus::Queued | JobStatus::Delivered));
    let has_partial = jobs.iter().any(|job| job.status == JobStatus::Partial);

    let status = if jobs.is_empty() {
        BatchStatus::Failed
    } else if has_active {
        BatchStatus::Running
    } else if clients_ok == jobs.len() as i64 && batch.clients_skipped == 0 {
        BatchStatus::Success
    } else if clients_ok == 0 && !has_partial {
        BatchStatus::Failed
    } else {
        BatchStatus::Partial
    };

    let note = if jobs.is_empty() {
        batch
            .note
            .clone()
            .or_else(|| Some("no_eligible_clients".to_string()))
    } else if batch.note.is_some() {
        batch.note.clone()
    } else {
        jobs.first()
            .and_then(|job| job.error_code.as_deref())
            .filter(|code| {
                jobs.iter()
                    .all(|job| job.error_code.as_deref() == Some(*code))
            })
            .map(str::to_string)
    };

    // The start time records the first job delivery. A batch that only has
    // queued jobs has not started collection, so the value stays empty.
    let started_at_ms = batch
        .started_at_ms
        .or_else(|| jobs.iter().filter_map(|job| job.delivered_at_ms).min());

    let terminal = matches!(
        status,
        BatchStatus::Success
            | BatchStatus::Partial
            | BatchStatus::Failed
            | BatchStatus::Canceled
            | BatchStatus::Expired
    );
    let finished_at_ms = if terminal {
        batch.finished_at_ms.or(Some(now_ms))
    } else {
        batch.finished_at_ms
    };

    db.with_conn(|conn| {
        conn.execute(
            "UPDATE collect_batches
                SET status = ?2,
                    clients_total = ?8,
                    clients_ok = ?3,
                    clients_failed = ?4,
                    started_at_ms = ?5,
                    finished_at_ms = ?6,
                    note = ?7
              WHERE id = ?1",
            params![
                batch_id,
                status.as_str(),
                clients_ok,
                clients_failed,
                started_at_ms,
                finished_at_ms,
                note,
                jobs.len() as i64 + batch.clients_skipped,
            ],
        )?;
        Ok(())
    })?;

    db.collect_batch(batch_id)?
        .ok_or_else(|| anyhow!("批次 {batch_id} 不存在"))
}

#[cfg(test)]
mod tests {
    use rusqlite::params;

    use super::*;
    use crate::collect::auth::{NewCollectClient, create_client};
    use crate::collect::model::{
        ClientStatus, CollectClient, JobStatus, NewCollectEvent, RequestedSubscription,
    };
    use crate::collect::subscription::CollectSubscriptionPatch;
    use crate::model::Trigger;

    fn new_client(db: &Db, slug: &str, now_ms: i64) -> CollectClient {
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

    fn manual_batch(client_ids: Vec<i64>) -> NewBatch {
        NewBatch {
            label: None,
            client_ids,
            subscription_names: None,
            trigger: CollectTrigger::Manual,
            parent_batch_id: None,
            schedule_id: None,
            requested_by: None,
            overrides: BatchOverrides::default(),
        }
    }

    fn finish_job(db: &Db, job_id: i64, status: JobStatus, finished_at_ms: i64) {
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE collect_jobs SET status = ?2, finished_at_ms = ?3 WHERE id = ?1",
                params![job_id, status.as_str(), finished_at_ms],
            )?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn batch_skips_disabled_busy_and_empty_subscriptions() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let (a, _) = create_client(
            &db,
            &NewCollectClient {
                slug: "cli_a".into(),
                name: "A".into(),
            },
            1,
        )
        .unwrap();
        let (b, _) = create_client(
            &db,
            &NewCollectClient {
                slug: "cli_b".into(),
                name: "B".into(),
            },
            1,
        )
        .unwrap();
        enable_subscription(&db, a.id, "x");
        let creation = create_batch(
            &db,
            &NewBatch {
                label: Some("incident".into()),
                client_ids: vec![a.id, b.id],
                subscription_names: None,
                trigger: CollectTrigger::Manual,
                parent_batch_id: None,
                schedule_id: None,
                requested_by: Some("admin".into()),
                overrides: BatchOverrides::default(),
            },
            &settings,
            100,
        )
        .unwrap();
        assert_eq!(creation.jobs.len(), 1);
        assert_eq!(creation.skipped.len(), 1);
        assert_eq!(creation.batch.clients_skipped, 1);
    }

    #[test]
    fn batch_with_no_eligible_clients_fails_with_note() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let client = new_client(&db, "cli_a", 1);
        db.set_collect_client_status(client.id, ClientStatus::Disabled, 5)
            .unwrap();
        let creation = create_batch(&db, &manual_batch(vec![client.id]), &settings, 100).unwrap();
        assert!(creation.jobs.is_empty());
        assert_eq!(creation.skipped.len(), 1);
        assert_eq!(creation.skipped[0].reason, "disabled");
        assert_eq!(creation.batch.status, BatchStatus::Failed);
        assert_eq!(creation.batch.note, Some("disabled".to_string()));
        assert_eq!(creation.batch.finished_at_ms, Some(100));
    }

    #[test]
    fn batch_includes_server_managed_subscriptions_without_a_report() {
        let db = Db::in_memory().unwrap();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client.id, "x");
        db.mark_all_collect_subscriptions_unavailable(client.id, 30)
            .unwrap();
        let creation = create_batch(
            &db,
            &manual_batch(vec![client.id]),
            &CollectSettings::default(),
            100,
        )
        .unwrap();
        assert_eq!(creation.jobs.len(), 1);
        assert_eq!(creation.jobs[0].requested_subscriptions.len(), 1);
        assert_eq!(creation.jobs[0].requested_subscriptions[0].name, "cli_a/x");
    }

    #[test]
    fn batch_prefers_reported_subscriptions_when_truncating() {
        let db = Db::in_memory().unwrap();
        let client = new_client(&db, "cli_a", 1);
        for key in ["a1", "a2", "a3", "a4", "a5", "a6", "a7", "a8", "z"] {
            enable_subscription(&db, client.id, key);
        }
        db.mark_all_collect_subscriptions_unavailable(client.id, 30)
            .unwrap();
        db.upsert_collect_subscriptions(client.id, &["cli_a/z".into()], 40)
            .unwrap();
        let creation = create_batch(
            &db,
            &manual_batch(vec![client.id]),
            &CollectSettings::default(),
            100,
        )
        .unwrap();
        let names: Vec<&str> = creation.jobs[0]
            .requested_subscriptions
            .iter()
            .map(|subscription| subscription.name.as_str())
            .collect();
        assert!(names.contains(&"cli_a/z"));
        assert!(!names.contains(&"cli_a/a8"));
    }

    #[test]
    fn batch_truncates_subscriptions_to_limit() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings {
            max_subscriptions_per_job: 2,
            ..Default::default()
        };
        let client = new_client(&db, "cli_a", 1);
        for key in ["d", "b", "a", "c"] {
            enable_subscription(&db, client.id, key);
        }
        let creation = create_batch(&db, &manual_batch(vec![client.id]), &settings, 100).unwrap();
        assert_eq!(creation.jobs.len(), 1);
        let keys: Vec<&str> = creation.jobs[0]
            .requested_subscriptions
            .iter()
            .map(|subscription| subscription.name.as_str())
            .collect();
        assert_eq!(keys, ["cli_a/a", "cli_a/b"]);
        assert_eq!(
            creation.jobs[0].requested_subscriptions[0].timeout_ms,
            settings.subscription_timeout_ms
        );
    }

    #[test]
    fn job_snapshot_never_exceeds_the_protocol_item_limit() {
        let db = Db::in_memory().unwrap();
        db.set_setting("collect_max_subscriptions_per_job", "9")
            .unwrap();
        let settings = CollectSettings::load(&db).unwrap();
        assert_eq!(settings.max_subscriptions_per_job, 8);

        let client = new_client(&db, "cli_a", 1);
        for key in ["a", "b", "c", "d", "e", "f", "g", "h", "i"] {
            enable_subscription(&db, client.id, key);
        }
        let creation = create_batch(&db, &manual_batch(vec![client.id]), &settings, 100).unwrap();

        assert_eq!(creation.jobs.len(), 1);
        assert_eq!(creation.jobs[0].requested_subscriptions.len(), 8);
    }

    #[test]
    fn incident_event_is_persisted_and_listed() {
        let db = Db::in_memory().unwrap();
        db.insert_collect_event(&NewCollectEvent {
            at_ms: 10,
            actor: "admin".into(),
            kind: "batch_created".into(),
            severity: "info".into(),
            client_id: None,
            batch_id: None,
            job_id: None,
            detail: "first".into(),
        })
        .unwrap();
        db.insert_collect_event(&NewCollectEvent {
            at_ms: 20,
            actor: "admin".into(),
            kind: "batch_created".into(),
            severity: "info".into(),
            client_id: None,
            batch_id: None,
            job_id: None,
            detail: "second".into(),
        })
        .unwrap();
        let events = db.list_collect_events(10).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].detail, "second");
        assert_eq!(events[1].detail, "first");
    }

    #[test]
    fn create_batch_dedupes_client_ids() {
        let db = Db::in_memory().unwrap();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client.id, "x");
        let creation = create_batch(
            &db,
            &manual_batch(vec![client.id, client.id, client.id]),
            &CollectSettings::default(),
            100,
        )
        .unwrap();
        assert_eq!(creation.batch.clients_total, 1);
        assert_eq!(creation.jobs.len(), 1);
        assert!(creation.skipped.is_empty());
    }

    #[test]
    fn batch_inserts_one_created_event() {
        let db = Db::in_memory().unwrap();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client.id, "x");
        let mut input = manual_batch(vec![client.id]);
        input.label = Some("nightly".into());
        input.requested_by = Some("admin".into());
        create_batch(&db, &input, &CollectSettings::default(), 100).unwrap();
        let events = db.list_collect_events(10).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, "batch_created");
        assert_eq!(events[0].severity, "info");
        assert_eq!(events[0].actor, "admin");
        assert_eq!(events[0].detail, "nightly");
    }

    #[test]
    fn create_batch_reports_exact_skip_reasons() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let no_subscriptions = new_client(&db, "cli_none", 1);
        let disabled = new_client(&db, "cli_disabled", 1);
        db.set_collect_client_status(disabled.id, ClientStatus::Disabled, 5)
            .unwrap();
        let revoked = new_client(&db, "cli_revoked", 1);
        db.set_collect_client_status(revoked.id, ClientStatus::Revoked, 5)
            .unwrap();
        let busy = new_client(&db, "cli_busy", 1);
        enable_subscription(&db, busy.id, "x");
        let first = create_batch(&db, &manual_batch(vec![busy.id]), &settings, 50).unwrap();
        assert_eq!(first.jobs.len(), 1);

        let creation = create_batch(
            &db,
            &manual_batch(vec![
                no_subscriptions.id,
                disabled.id,
                revoked.id,
                busy.id,
                999,
            ]),
            &settings,
            100,
        )
        .unwrap();
        let reasons: Vec<(i64, &str)> = creation
            .skipped
            .iter()
            .map(|skipped| (skipped.client_id, skipped.reason))
            .collect();
        assert!(reasons.contains(&(no_subscriptions.id, "no_subscriptions")));
        assert!(reasons.contains(&(disabled.id, "disabled")));
        assert!(reasons.contains(&(revoked.id, "revoked")));
        assert!(reasons.contains(&(busy.id, "busy")));
        assert!(reasons.contains(&(999, "not_found")));
        assert!(creation.jobs.is_empty());
        assert_eq!(creation.batch.clients_total, 5);
        assert_eq!(creation.batch.clients_skipped, 5);
        assert_eq!(creation.batch.status, BatchStatus::Failed);
    }

    #[test]
    fn create_batch_snapshots_subscriptions_and_deadline() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings {
            subscription_timeout_ms: 7_000,
            ..Default::default()
        };
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client.id, "x");
        let creation = create_batch(&db, &manual_batch(vec![client.id]), &settings, 1_000).unwrap();
        let job = &creation.jobs[0];
        assert_eq!(job.status, JobStatus::Queued);
        assert_eq!(job.attempt, 0);
        assert_eq!(job.deadline_at_ms, 1_000 + 180_000);
        assert_eq!(
            job.requested_subscriptions,
            vec![RequestedSubscription {
                name: "cli_a/x".into(),
                models: vec!["m".into()],
                timeout_ms: 7_000,
            }]
        );
        assert_eq!(creation.batch.status, BatchStatus::Queued);
        assert_eq!(creation.batch.started_at_ms, None);
    }

    #[test]
    fn create_batch_uses_overrides() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings::default();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client.id, "x");
        let mut input = manual_batch(vec![client.id]);
        input.overrides = BatchOverrides {
            subscription_timeout_ms: Some(7_000),
            budget_ms: Some(50_000),
            job_deadline_secs: Some(300),
        };
        let creation = create_batch(&db, &input, &settings, 1_000).unwrap();
        let job = &creation.jobs[0];
        assert_eq!(job.deadline_at_ms, 301_000);
        assert_eq!(job.budget_ms, 50_000);
        assert_eq!(job.requested_subscriptions[0].timeout_ms, 7_000);
        assert_eq!(creation.batch.subscription_timeout_ms, 7_000);
        assert_eq!(creation.batch.budget_ms, 50_000);
        assert_eq!(creation.batch.job_deadline_secs, 300);
    }

    #[test]
    fn create_batch_defaults_to_settings() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings {
            subscription_timeout_ms: 4_000,
            budget_ms: 45_000,
            job_deadline_secs: 240,
            ..Default::default()
        };
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client.id, "x");
        let creation = create_batch(&db, &manual_batch(vec![client.id]), &settings, 1_000).unwrap();
        assert_eq!(
            creation.jobs[0].requested_subscriptions[0].timeout_ms,
            4_000
        );
        assert_eq!(creation.jobs[0].budget_ms, 45_000);
        assert_eq!(creation.jobs[0].deadline_at_ms, 241_000);
        assert_eq!(creation.batch.subscription_timeout_ms, 4_000);
        assert_eq!(creation.batch.budget_ms, 45_000);
        assert_eq!(creation.batch.job_deadline_secs, 240);
    }

    #[test]
    fn create_batch_subscription_filter_intersects_requested_keys() {
        let db = Db::in_memory().unwrap();
        let client = new_client(&db, "cli_a", 1);
        for key in ["a", "b", "c"] {
            enable_subscription(&db, client.id, key);
        }
        let mut input = manual_batch(vec![client.id]);
        input.subscription_names = Some(vec!["cli_a/c".into(), "cli_a/a".into()]);
        let creation = create_batch(&db, &input, &CollectSettings::default(), 100).unwrap();
        let keys: Vec<&str> = creation.jobs[0]
            .requested_subscriptions
            .iter()
            .map(|subscription| subscription.name.as_str())
            .collect();
        assert_eq!(keys, ["cli_a/a", "cli_a/c"]);
    }

    #[test]
    fn create_batch_marks_filtered_out_client_with_a_distinct_reason() {
        let db = Db::in_memory().unwrap();
        let first = new_client(&db, "cli_a", 1);
        let second = new_client(&db, "cli_b", 1);
        enable_subscription(&db, first.id, "x");
        enable_subscription(&db, second.id, "x");
        let mut input = manual_batch(vec![first.id, second.id]);
        input.subscription_names = Some(vec!["cli_a/x".into()]);
        let creation = create_batch(&db, &input, &CollectSettings::default(), 100).unwrap();
        assert_eq!(creation.jobs.len(), 1);
        assert_eq!(creation.jobs[0].client_id, first.id);
        assert_eq!(creation.skipped.len(), 1);
        assert_eq!(creation.skipped[0].client_id, second.id);
        assert_eq!(creation.skipped[0].reason, "no_selected_subscriptions");
    }

    #[test]
    fn recompute_all_success_marks_batch_success() {
        let db = Db::in_memory().unwrap();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client.id, "x");
        let creation = create_batch(
            &db,
            &manual_batch(vec![client.id]),
            &CollectSettings::default(),
            100,
        )
        .unwrap();
        finish_job(&db, creation.jobs[0].id, JobStatus::Succeeded, 200);
        let batch = recompute_batch(&db, creation.batch.id, 300).unwrap();
        assert_eq!(batch.status, BatchStatus::Success);
        assert_eq!(batch.clients_ok, 1);
        assert_eq!(batch.clients_failed, 0);
        assert_eq!(batch.finished_at_ms, Some(300));

        let again = recompute_batch(&db, creation.batch.id, 400).unwrap();
        assert_eq!(again.finished_at_ms, Some(300));
    }

    #[test]
    fn recompute_mixed_results_marks_partial() {
        let db = Db::in_memory().unwrap();
        let first = new_client(&db, "cli_a", 1);
        let second = new_client(&db, "cli_b", 1);
        enable_subscription(&db, first.id, "x");
        enable_subscription(&db, second.id, "x");
        let creation = create_batch(
            &db,
            &manual_batch(vec![first.id, second.id]),
            &CollectSettings::default(),
            100,
        )
        .unwrap();
        assert_eq!(creation.jobs.len(), 2);
        finish_job(&db, creation.jobs[0].id, JobStatus::Succeeded, 200);
        finish_job(&db, creation.jobs[1].id, JobStatus::Failed, 200);
        let batch = recompute_batch(&db, creation.batch.id, 300).unwrap();
        assert_eq!(batch.status, BatchStatus::Partial);
        assert_eq!(batch.clients_ok, 1);
        assert_eq!(batch.clients_failed, 1);
    }

    #[test]
    fn recompute_skipped_client_with_all_success_marks_partial() {
        let db = Db::in_memory().unwrap();
        let eligible = new_client(&db, "cli_ok", 1);
        enable_subscription(&db, eligible.id, "x");
        let skipped = new_client(&db, "cli_none", 1);
        let creation = create_batch(
            &db,
            &manual_batch(vec![eligible.id, skipped.id]),
            &CollectSettings::default(),
            100,
        )
        .unwrap();
        assert_eq!(creation.jobs.len(), 1);
        assert_eq!(creation.batch.clients_skipped, 1);
        finish_job(&db, creation.jobs[0].id, JobStatus::Succeeded, 200);
        let batch = recompute_batch(&db, creation.batch.id, 300).unwrap();
        assert_eq!(batch.status, BatchStatus::Partial);
        assert_eq!(batch.clients_ok, 1);
        assert_eq!(batch.clients_skipped, 1);
    }

    #[test]
    fn recompute_partial_job_marks_batch_partial() {
        let db = Db::in_memory().unwrap();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client.id, "x");
        let creation = create_batch(
            &db,
            &manual_batch(vec![client.id]),
            &CollectSettings::default(),
            100,
        )
        .unwrap();
        finish_job(&db, creation.jobs[0].id, JobStatus::Partial, 200);
        let batch = recompute_batch(&db, creation.batch.id, 300).unwrap();
        assert_eq!(batch.status, BatchStatus::Partial);
        assert_eq!(batch.clients_failed, 1);
    }

    #[test]
    fn recompute_all_failed_marks_batch_failed() {
        let db = Db::in_memory().unwrap();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client.id, "x");
        let creation = create_batch(
            &db,
            &manual_batch(vec![client.id]),
            &CollectSettings::default(),
            100,
        )
        .unwrap();
        finish_job(&db, creation.jobs[0].id, JobStatus::Failed, 200);
        let batch = recompute_batch(&db, creation.batch.id, 300).unwrap();
        assert_eq!(batch.status, BatchStatus::Failed);
        assert_eq!(batch.clients_ok, 0);
        assert_eq!(batch.clients_failed, 1);
    }

    #[test]
    fn recompute_queued_job_marks_batch_running() {
        let db = Db::in_memory().unwrap();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client.id, "x");
        let creation = create_batch(
            &db,
            &manual_batch(vec![client.id]),
            &CollectSettings::default(),
            100,
        )
        .unwrap();
        let batch = recompute_batch(&db, creation.batch.id, 200).unwrap();
        assert_eq!(batch.status, BatchStatus::Running);
        // No job was delivered, so collection did not start.
        assert_eq!(batch.started_at_ms, None);
        assert_eq!(batch.finished_at_ms, None);
    }

    #[test]
    fn recompute_no_jobs_marks_batch_failed() {
        let db = Db::in_memory().unwrap();
        let creation =
            create_batch(&db, &manual_batch(vec![]), &CollectSettings::default(), 100).unwrap();
        assert_eq!(creation.jobs.len(), 0);
        let batch = recompute_batch(&db, creation.batch.id, 200).unwrap();
        assert_eq!(batch.status, BatchStatus::Failed);
        assert_eq!(batch.note, Some("no_eligible_clients".to_string()));
        assert_eq!(batch.finished_at_ms, Some(100));
    }

    #[test]
    fn recompute_uses_uniform_job_error_as_batch_note() {
        let db = Db::in_memory().unwrap();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client.id, "x");
        let creation = create_batch(
            &db,
            &manual_batch(vec![client.id]),
            &CollectSettings::default(),
            100,
        )
        .unwrap();
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE collect_jobs
                    SET status = 'failed',
                        error_code = 'no_available_subscriptions',
                        finished_at_ms = 200
                  WHERE id = ?1",
                params![creation.jobs[0].id],
            )?;
            Ok(())
        })
        .unwrap();
        let batch = recompute_batch(&db, creation.batch.id, 300).unwrap();
        assert_eq!(batch.status, BatchStatus::Failed);
        assert_eq!(batch.note, Some("no_available_subscriptions".to_string()));
    }

    #[test]
    fn recompute_does_not_note_mixed_job_errors() {
        let db = Db::in_memory().unwrap();
        let first = new_client(&db, "cli_a", 1);
        let second = new_client(&db, "cli_b", 1);
        enable_subscription(&db, first.id, "x");
        enable_subscription(&db, second.id, "x");
        let creation = create_batch(
            &db,
            &manual_batch(vec![first.id, second.id]),
            &CollectSettings::default(),
            100,
        )
        .unwrap();
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE collect_jobs
                    SET status = 'failed',
                        error_code = 'no_available_subscriptions',
                        finished_at_ms = 200
                  WHERE id = ?1",
                params![creation.jobs[0].id],
            )?;
            Ok(())
        })
        .unwrap();
        finish_job(&db, creation.jobs[1].id, JobStatus::Failed, 200);
        let batch = recompute_batch(&db, creation.batch.id, 300).unwrap();
        assert_eq!(batch.status, BatchStatus::Failed);
        assert_eq!(batch.note, None);
    }

    #[test]
    fn list_batches_is_newest_first_and_push_run_is_set() {
        let db = Db::in_memory().unwrap();
        let first =
            create_batch(&db, &manual_batch(vec![]), &CollectSettings::default(), 100).unwrap();
        let second =
            create_batch(&db, &manual_batch(vec![]), &CollectSettings::default(), 200).unwrap();
        let batches = db.list_collect_batches(10).unwrap();
        assert_eq!(batches[0].id, second.batch.id);
        assert_eq!(batches[1].id, first.batch.id);

        let push_run_id = db.create_push_run(Trigger::Manual, None, 300).unwrap();
        db.set_collect_batch_push_run(first.batch.id, push_run_id)
            .unwrap();
        assert_eq!(
            db.collect_batch(first.batch.id)
                .unwrap()
                .unwrap()
                .push_run_id,
            Some(push_run_id)
        );
    }

    #[test]
    fn collect_job_items_is_empty_for_a_new_job() {
        let db = Db::in_memory().unwrap();
        let client = new_client(&db, "cli_a", 1);
        enable_subscription(&db, client.id, "x");
        let creation = create_batch(
            &db,
            &manual_batch(vec![client.id]),
            &CollectSettings::default(),
            100,
        )
        .unwrap();
        assert!(
            db.collect_job_items(creation.jobs[0].id)
                .unwrap()
                .is_empty()
        );
    }
}
