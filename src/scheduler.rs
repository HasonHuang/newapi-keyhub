use std::collections::HashMap;
use std::time::Duration;

use chrono::{DateTime, Local};
use tokio::sync::watch;

use crate::newapi::NewApiError;
use crate::push::{self, PushOptions};
use crate::schedule::ScheduleSpec;
use crate::state::AppState;

pub async fn run(state: AppState, mut shutdown: watch::Receiver<bool>) {
    let mut known: Vec<String> = Vec::new();
    let mut next_runs: HashMap<String, DateTime<Local>> = HashMap::new();
    tracing::info!("scheduler started");

    loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
        }

        let schedules = match state.db.schedules() {
            Ok(Some(schedules)) => schedules,
            Ok(None) => Vec::new(),
            Err(error) => {
                tracing::error!(%error, "cannot read schedules");
                continue;
            }
        };

        if schedules != known {
            known = schedules;
            sync_schedules(&known, &mut next_runs, Local::now());
            tracing::info!(schedules = ?known, "scheduler configuration loaded");
        }

        let now = Local::now();
        let due: Vec<String> = next_runs
            .iter()
            .filter(|(_, next)| **next <= now)
            .map(|(expression, _)| expression.clone())
            .collect();
        if due.is_empty() {
            continue;
        }
        recompute(&due, &mut next_runs, now);
        let label = due.join(", ");

        let client = match state.newapi_client() {
            Ok(client) => client,
            Err(NewApiError::NotConfigured) => {
                tracing::warn!(schedule = %label, "scheduled push skipped: NewAPI is not configured");
                continue;
            }
            Err(error) => {
                tracing::warn!(schedule = %label, %error, "scheduled push skipped: invalid NewAPI settings");
                continue;
            }
        };
        let Ok(_guard) = state.push_lock.try_lock() else {
            tracing::warn!(schedule = %label, "scheduled push skipped: another push is running");
            continue;
        };

        let options = PushOptions {
            trigger: crate::model::Trigger::Schedule,
            schedule: Some(&label),
            confirm_channels: &[],
            max_attempts: state.config.push_max_attempts,
            retry_delay_ms: state.config.push_retry_delay_ms,
        };
        match push::run(&state.db, &client, &options).await {
            Ok(summary) => {
                tracing::info!(
                    run_id = summary.run.id,
                    status = summary.run.status.as_str(),
                    channels_ok = summary.run.channels_ok,
                    channels_failed = summary.run.channels_failed,
                    keys_pushed = summary.run.keys_pushed,
                    "scheduled push finished"
                );
            }
            Err(error) => tracing::error!(%error, "scheduled push failed"),
        }
        drop(_guard);
        recompute(&known, &mut next_runs, Local::now());
    }

    tracing::info!("scheduler stopped");
}

fn sync_schedules(
    expressions: &[String],
    next_runs: &mut HashMap<String, DateTime<Local>>,
    now: DateTime<Local>,
) {
    next_runs.retain(|expression, _| expressions.contains(expression));
    recompute(expressions, next_runs, now);
}

fn recompute(
    expressions: &[String],
    next_runs: &mut HashMap<String, DateTime<Local>>,
    now: DateTime<Local>,
) {
    for expression in expressions {
        match ScheduleSpec::parse(expression) {
            Ok(spec) => match spec.next_after(&now) {
                Some(next) => {
                    next_runs.insert(expression.clone(), next);
                }
                None => {
                    next_runs.remove(expression);
                    tracing::warn!(%expression, "schedule has no future occurrence");
                }
            },
            Err(error) => {
                next_runs.remove(expression);
                tracing::warn!(%expression, %error, "invalid schedule ignored");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removing_a_schedule_drops_its_pending_run() {
        let now = Local::now();
        let mut next_runs = HashMap::new();
        sync_schedules(&["*/10 * * * * *".to_string()], &mut next_runs, now);
        assert_eq!(next_runs.len(), 1);

        sync_schedules(&[], &mut next_runs, now);
        assert!(next_runs.is_empty());
    }

    #[test]
    fn replacing_schedules_keeps_only_current_expressions() {
        let now = Local::now();
        let mut next_runs = HashMap::new();
        sync_schedules(
            &["00:00:00".to_string(), "*/10 * * * * *".to_string()],
            &mut next_runs,
            now,
        );
        assert_eq!(next_runs.len(), 2);

        sync_schedules(&["00:00:00".to_string()], &mut next_runs, now);
        assert_eq!(
            next_runs.keys().cloned().collect::<Vec<_>>(),
            vec!["00:00:00".to_string()]
        );
    }
}
