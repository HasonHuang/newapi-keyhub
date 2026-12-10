use std::collections::{HashMap, HashSet};
use std::time::Duration;

use anyhow::Result;
use chrono::{DateTime, Local};
use tokio::sync::watch;

use crate::collect::batch::{BatchCreation, BatchOverrides, NewBatch, create_batch};
use crate::collect::hub::CollectHub;
use crate::collect::model::{BatchStatus, CollectBatchSchedule, CollectTrigger, NewCollectEvent};
use crate::collect::settings::CollectSettings;
use crate::schedule::ScheduleSpec;
use crate::state::AppState;
use crate::store::Db;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ScheduleSignature {
    expression: String,
    enabled: bool,
    updated_at_ms: i64,
}

#[derive(Default)]
pub struct SchedulerRuntime {
    next_runs: HashMap<i64, DateTime<Local>>,
    signatures: HashMap<i64, ScheduleSignature>,
}

#[derive(Debug)]
pub enum FireError {
    PreviousBatchRunning,
    Create(anyhow::Error),
}

impl SchedulerRuntime {
    pub fn clear(&mut self) {
        self.next_runs.clear();
        self.signatures.clear();
    }

    /// Seed next runs and fire due templates.
    ///
    /// The first call seeds from `now`; it never replays missed cycles.
    pub fn tick(
        &mut self,
        db: &Db,
        hub: &CollectHub,
        settings: &CollectSettings,
        now: DateTime<Local>,
    ) -> Result<()> {
        let schedules = db.list_collect_batch_schedules()?;
        let known: HashSet<i64> = schedules.iter().map(|schedule| schedule.id).collect();
        self.next_runs.retain(|id, _| known.contains(id));
        self.signatures.retain(|id, _| known.contains(id));

        for schedule in &schedules {
            let signature = ScheduleSignature {
                expression: schedule.expression.clone(),
                enabled: schedule.enabled,
                updated_at_ms: schedule.updated_at_ms,
            };
            let changed = self.signatures.get(&schedule.id) != Some(&signature)
                || (schedule.enabled && !self.next_runs.contains_key(&schedule.id));
            if changed {
                self.signatures.insert(schedule.id, signature);
                if schedule.enabled {
                    if let Some(next) = next_run(&schedule.expression, &now) {
                        self.next_runs.insert(schedule.id, next);
                    } else {
                        self.next_runs.remove(&schedule.id);
                    }
                } else {
                    self.next_runs.remove(&schedule.id);
                }
            }
            if !schedule.enabled {
                continue;
            }
            let Some(next) = self.next_runs.get(&schedule.id).copied() else {
                continue;
            };
            if next > now {
                continue;
            }

            if let Some(next) = next_run(&schedule.expression, &now) {
                self.next_runs.insert(schedule.id, next);
            } else {
                self.next_runs.remove(&schedule.id);
            }

            let now_ms = now.timestamp_millis();
            match fire_schedule(db, hub, schedule, settings, now_ms) {
                Ok(creation) => {
                    let event = NewCollectEvent {
                        at_ms: now_ms,
                        actor: "schedule".to_string(),
                        kind: "schedule_run".to_string(),
                        severity: "info".to_string(),
                        client_id: None,
                        batch_id: Some(creation.batch.id),
                        job_id: None,
                        detail: format!("schedule={}", schedule.id),
                    };
                    if let Err(error) = db.insert_collect_event(&event) {
                        tracing::error!(%error, "cannot record schedule run event");
                    }
                }
                Err(FireError::PreviousBatchRunning) => {
                    db.mark_collect_batch_schedule_skipped(
                        schedule.id,
                        "previous_batch_running",
                        now_ms,
                    )?;
                }
                Err(FireError::Create(error)) => {
                    tracing::error!(
                        schedule_id = schedule.id,
                        %error,
                        "scheduled collect batch failed"
                    );
                    db.mark_collect_batch_schedule_skipped(schedule.id, "create_failed", now_ms)?;
                }
            }
        }
        Ok(())
    }
}

pub fn fire_schedule(
    db: &Db,
    hub: &CollectHub,
    schedule: &CollectBatchSchedule,
    settings: &CollectSettings,
    now_ms: i64,
) -> Result<BatchCreation, FireError> {
    if let Some(batch_id) = schedule.last_batch_id
        && let Some(batch) = db.collect_batch(batch_id).map_err(FireError::Create)?
        && matches!(batch.status, BatchStatus::Queued | BatchStatus::Running)
    {
        return Err(FireError::PreviousBatchRunning);
    }

    let creation = create_batch(
        db,
        &NewBatch {
            label: schedule.label.clone(),
            client_ids: schedule.client_ids.clone(),
            subscription_names: schedule.subscription_names.clone(),
            trigger: CollectTrigger::Schedule,
            parent_batch_id: None,
            schedule_id: Some(schedule.id),
            requested_by: Some("schedule".to_string()),
            overrides: BatchOverrides {
                subscription_timeout_ms: Some(schedule.subscription_timeout_ms),
                budget_ms: Some(schedule.budget_ms),
                job_deadline_secs: Some(schedule.job_deadline_secs),
            },
        },
        settings,
        now_ms,
    )
    .map_err(FireError::Create)?;

    db.mark_collect_batch_schedule_run(schedule.id, creation.batch.id, now_ms)
        .map_err(FireError::Create)?;
    for job in &creation.jobs {
        hub.notify(job.client_id);
    }
    Ok(creation)
}

pub fn next_run(expression: &str, now: &DateTime<Local>) -> Option<DateTime<Local>> {
    ScheduleSpec::parse(expression)
        .ok()
        .and_then(|spec| spec.next_after(now))
}

pub async fn run(state: AppState, mut shutdown: watch::Receiver<bool>) {
    let mut runtime = SchedulerRuntime::default();
    tracing::info!("collect scheduler started");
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
                tracing::error!(%error, "cannot load collect settings for scheduler");
                continue;
            }
        };
        if !settings.enabled {
            runtime.clear();
            continue;
        }
        if let Err(error) = runtime.tick(&state.db, &state.collect_hub, &settings, Local::now()) {
            tracing::error!(%error, "scheduled collect tick failed");
        }
    }
    tracing::info!("collect scheduler stopped");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collect::auth::{NewCollectClient, create_client};
    use crate::collect::store::NewCollectBatchSchedule;
    use crate::collect::subscription::CollectSubscriptionPatch;
    use chrono::Duration;

    fn seed_client(db: &Db) -> i64 {
        let (client, _) = create_client(
            db,
            &NewCollectClient {
                slug: "cli_a".into(),
                name: "A".into(),
            },
            1,
        )
        .unwrap();
        db.upsert_collect_subscriptions(client.id, &["cli_a/x".into()], 2)
            .unwrap();
        let subscription = db.list_collect_subscriptions(client.id).unwrap()[0].clone();
        db.update_collect_subscription(
            client.id,
            subscription.id,
            &CollectSubscriptionPatch {
                enabled: Some(true),
                models: Some(vec!["m".into()]),
            },
            3,
        )
        .unwrap();
        client.id
    }

    fn seed_schedule(db: &Db, client_id: i64, enabled: bool) -> CollectBatchSchedule {
        db.create_collect_batch_schedule(
            &NewCollectBatchSchedule {
                label: Some("every second".into()),
                client_ids: vec![client_id],
                subscription_names: None,
                subscription_timeout_ms: 7_000,
                budget_ms: 50_000,
                job_deadline_secs: 300,
                expression: "* * * * * *".into(),
                enabled,
            },
            10,
        )
        .unwrap()
    }

    #[test]
    fn first_tick_seeds_without_firing() {
        let db = Db::in_memory().unwrap();
        let hub = CollectHub::new();
        let client = seed_client(&db);
        seed_schedule(&db, client, true);
        let settings = CollectSettings::default();
        let mut runtime = SchedulerRuntime::default();

        runtime.tick(&db, &hub, &settings, Local::now()).unwrap();

        assert!(db.list_collect_batches(10).unwrap().is_empty());
    }

    #[test]
    fn due_tick_creates_scheduled_batch() {
        let db = Db::in_memory().unwrap();
        let hub = CollectHub::new();
        let client = seed_client(&db);
        let schedule = seed_schedule(&db, client, true);
        let settings = CollectSettings::default();
        let mut runtime = SchedulerRuntime::default();
        let now = Local::now();

        runtime.tick(&db, &hub, &settings, now).unwrap();
        runtime
            .tick(&db, &hub, &settings, now + Duration::seconds(2))
            .unwrap();

        let batches = db.list_collect_batches(10).unwrap();
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].trigger, CollectTrigger::Schedule);
        assert_eq!(batches[0].schedule_id, Some(schedule.id));
        assert_eq!(batches[0].subscription_timeout_ms, 7_000);
        assert_eq!(batches[0].budget_ms, 50_000);
        assert_eq!(batches[0].job_deadline_secs, 300);
    }

    #[test]
    fn due_tick_skips_when_previous_batch_is_running() {
        let db = Db::in_memory().unwrap();
        let hub = CollectHub::new();
        let client = seed_client(&db);
        let schedule = seed_schedule(&db, client, true);
        let settings = CollectSettings::default();
        let previous = create_batch(
            &db,
            &NewBatch {
                label: None,
                client_ids: vec![client],
                subscription_names: None,
                trigger: CollectTrigger::Manual,
                parent_batch_id: None,
                schedule_id: None,
                requested_by: None,
                overrides: BatchOverrides::default(),
            },
            &settings,
            20,
        )
        .unwrap();
        db.mark_collect_batch_schedule_run(schedule.id, previous.batch.id, 20)
            .unwrap();
        let mut runtime = SchedulerRuntime::default();
        let now = Local::now();

        runtime.tick(&db, &hub, &settings, now).unwrap();
        runtime
            .tick(&db, &hub, &settings, now + Duration::seconds(2))
            .unwrap();

        assert_eq!(db.list_collect_batches(10).unwrap().len(), 1);
        let skipped = db.collect_batch_schedule(schedule.id).unwrap().unwrap();
        assert_eq!(
            skipped.last_skip_reason.as_deref(),
            Some("previous_batch_running")
        );
        assert!(skipped.last_skipped_at_ms.is_some());
    }

    #[test]
    fn disabled_schedule_does_not_fire() {
        let db = Db::in_memory().unwrap();
        let hub = CollectHub::new();
        let client = seed_client(&db);
        seed_schedule(&db, client, false);
        let settings = CollectSettings::default();
        let mut runtime = SchedulerRuntime::default();
        let now = Local::now();

        runtime.tick(&db, &hub, &settings, now).unwrap();
        runtime
            .tick(&db, &hub, &settings, now + Duration::seconds(2))
            .unwrap();

        assert!(db.list_collect_batches(10).unwrap().is_empty());
    }
}

#[cfg(test)]
mod review_regression_tests {
    use super::*;
    use crate::collect::auth::{NewCollectClient, create_client};
    use crate::collect::store::NewCollectBatchSchedule;
    use crate::collect::subscription::CollectSubscriptionPatch;
    use chrono::Duration;

    fn seed(tmp: &str) -> (Db, CollectHub, i64) {
        let db = Db::in_memory().unwrap();
        let (client, _) = create_client(
            &db,
            &NewCollectClient {
                slug: tmp.into(),
                name: "A".into(),
            },
            1,
        )
        .unwrap();
        db.upsert_collect_subscriptions(client.id, &[format!("{tmp}/x")], 2)
            .unwrap();
        let subscription = db.list_collect_subscriptions(client.id).unwrap()[0].clone();
        db.update_collect_subscription(
            client.id,
            subscription.id,
            &CollectSubscriptionPatch {
                enabled: Some(true),
                models: Some(vec!["m".into()]),
            },
            3,
        )
        .unwrap();
        let hub = CollectHub::new();
        (db, hub, client.id)
    }

    fn schedule(db: &Db, client_id: i64) -> CollectBatchSchedule {
        db.create_collect_batch_schedule(
            &NewCollectBatchSchedule {
                label: Some("every second".into()),
                client_ids: vec![client_id],
                subscription_names: None,
                subscription_timeout_ms: 5_000,
                budget_ms: 60_000,
                job_deadline_secs: 180,
                expression: "* * * * * *".into(),
                enabled: true,
            },
            10,
        )
        .unwrap()
    }

    #[test]
    fn reenabled_schedule_resumes_after_clear() {
        let (db, hub, client) = seed("cli_resume");
        schedule(&db, client);
        let settings = CollectSettings::default();
        let mut runtime = SchedulerRuntime::default();
        let now = Local::now();

        runtime.tick(&db, &hub, &settings, now).unwrap();
        runtime.clear();
        runtime
            .tick(&db, &hub, &settings, now + Duration::seconds(2))
            .unwrap();
        runtime
            .tick(&db, &hub, &settings, now + Duration::seconds(3))
            .unwrap();

        assert_eq!(db.list_collect_batches(10).unwrap().len(), 1);
    }

    #[test]
    fn edited_schedule_reseeds_next_run() {
        let (db, hub, client) = seed("cli_edit");
        let schedule = schedule(&db, client);
        let settings = CollectSettings::default();
        let mut runtime = SchedulerRuntime::default();
        let now = Local::now();
        runtime.tick(&db, &hub, &settings, now).unwrap();

        db.update_collect_batch_schedule(
            schedule.id,
            &NewCollectBatchSchedule {
                label: schedule.label.clone(),
                client_ids: schedule.client_ids.clone(),
                subscription_names: None,
                subscription_timeout_ms: 5_000,
                budget_ms: 60_000,
                job_deadline_secs: 180,
                expression: "* * * * * *".into(),
                enabled: true,
            },
            20,
        )
        .unwrap();
        runtime
            .tick(&db, &hub, &settings, now + Duration::seconds(2))
            .unwrap();
        runtime
            .tick(&db, &hub, &settings, now + Duration::seconds(3))
            .unwrap();

        assert_eq!(db.list_collect_batches(10).unwrap().len(), 1);
    }
}
