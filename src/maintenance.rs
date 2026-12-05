use std::time::Duration;

use anyhow::Result;
use tokio::sync::watch;

use crate::state::AppState;
use crate::store::{PUSH_HISTORY_PRUNE_BATCH, PUSH_HISTORY_VACUUM_THRESHOLD_PCT, PruneReport};

pub const PRUNE_INTERVAL_SECS: u64 = 6 * 60 * 60;

/// Periodic push history cleanup.
///
/// Runs one cleanup at startup, then repeats every six hours. Errors are
/// logged and do not stop the task. When a push is running, the cycle is
/// skipped so the push lock is never taken from a push.
pub async fn run(state: AppState, mut shutdown: watch::Receiver<bool>) {
    tracing::info!("maintenance started");
    loop {
        match prune_now(&state).await {
            Ok(Some(report)) if report.runs_deleted > 0 => {
                tracing::info!(
                    runs_deleted = report.runs_deleted,
                    attempts_deleted = report.attempts_deleted,
                    vacuumed = report.vacuumed,
                    "push history pruned"
                );
            }
            Ok(Some(_)) => {}
            Ok(None) => {
                tracing::debug!("push history prune skipped: a push is running");
            }
            Err(error) => tracing::warn!(%error, "push history prune failed"),
        }

        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(PRUNE_INTERVAL_SECS)) => {}
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
        }
    }
    tracing::info!("maintenance stopped");
}

/// Clean push history now.
///
/// Returns `None` when another push holds the push lock. The database work
/// runs on the blocking pool so it does not stall async workers.
pub async fn prune_now(state: &AppState) -> Result<Option<PruneReport>> {
    let policy = state.db.push_history_retention()?;
    if policy.days == 0 && policy.max_runs == 0 {
        return Ok(Some(PruneReport::default()));
    }

    let Ok(_guard) = state.push_lock.try_lock() else {
        return Ok(None);
    };

    let db = state.db.clone();
    let now = crate::now_ms();
    let mut report = tokio::task::spawn_blocking(move || {
        db.prune_push_history(now, policy, PUSH_HISTORY_PRUNE_BATCH)
    })
    .await
    .map_err(|error| anyhow::anyhow!("prune task failed: {error}"))??;

    if report.runs_deleted > 0 {
        let db = state.db.clone();
        match tokio::task::spawn_blocking(move || {
            db.maybe_vacuum(PUSH_HISTORY_VACUUM_THRESHOLD_PCT)
        })
        .await
        {
            Ok(Ok(vacuumed)) => report.vacuumed = vacuumed,
            Ok(Err(error)) => tracing::warn!(%error, "database compaction failed"),
            Err(error) => tracing::warn!(%error, "database compaction task failed"),
        }
    }

    Ok(Some(report))
}
