use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::matching::build_plan;
use crate::model::{
    ApiKey, ChannelApproval, ChannelRule, IngestOutcome, KeyMode, KeyStatus, KeySummary,
    PushAttempt, PushRun, RunStatus, Trigger,
};
use crate::validation::{NormalizedIngest, RuleBatchInput, RuleInput};

pub const SETTING_SCHEDULES: &str = "push_schedules";
pub const SCHEMA_VERSION: i64 = 8;
pub const SETTING_NEWAPI_HOST: &str = "newapi_host";
pub const SETTING_NEWAPI_APPROVED_HOST: &str = "newapi_approved_host";
pub const SETTING_NEWAPI_TOKEN: &str = "newapi_token";
pub const SETTING_PUSH_HISTORY_RETENTION: &str = "push_history_retention";

pub const PUSH_HISTORY_PRUNE_BATCH: i64 = 500;
pub const PUSH_HISTORY_VACUUM_THRESHOLD_PCT: i64 = 20;
pub const MAX_PUSH_HISTORY_DAYS: u32 = 3650;
pub const MAX_PUSH_HISTORY_RUNS: u32 = 100_000;

const DAY_MS: i64 = 86_400_000;

/// Retention limits for push history.
///
/// A value of `0` means no limit for that dimension. When both values are
/// `0`, automatic pruning is disabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushHistoryRetention {
    pub days: u32,
    pub max_runs: u32,
}

impl Default for PushHistoryRetention {
    fn default() -> Self {
        Self {
            days: 90,
            max_runs: 2000,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PruneReport {
    pub runs_deleted: i64,
    pub attempts_deleted: i64,
    pub vacuumed: bool,
}

const SCHEMA_V1: &str = r#"
CREATE TABLE api_keys (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    subscription            TEXT    NOT NULL,
    model             TEXT    NOT NULL,
    key               TEXT    NOT NULL,
    status            TEXT    NOT NULL DEFAULT 'active'
                              CHECK (status IN ('active', 'invalidated')),
    reported_at_ms    INTEGER NOT NULL,
    invalidated_at_ms INTEGER,
    replaced_by_id    INTEGER REFERENCES api_keys(id)
);
CREATE UNIQUE INDEX ux_api_keys_active_subscription
    ON api_keys(subscription) WHERE status = 'active';
CREATE INDEX ix_api_keys_status_reported
    ON api_keys(status, reported_at_ms DESC);

CREATE TABLE channel_rules (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    subscription        TEXT    NOT NULL,
    model         TEXT    NOT NULL,
    channel_id    INTEGER NOT NULL CHECK (channel_id > 0),
    enabled       INTEGER NOT NULL DEFAULT 1,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE UNIQUE INDEX ux_channel_rules_unique
    ON channel_rules(subscription, model, channel_id);

CREATE TABLE settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE push_runs (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    trigger         TEXT    NOT NULL CHECK (trigger IN ('manual', 'schedule')),
    schedule        TEXT,
    started_at_ms   INTEGER NOT NULL,
    finished_at_ms  INTEGER,
    status          TEXT    NOT NULL
                            CHECK (status IN ('running', 'success', 'partial', 'failed', 'skipped')),
    channels_total  INTEGER NOT NULL DEFAULT 0,
    channels_ok     INTEGER NOT NULL DEFAULT 0,
    channels_failed INTEGER NOT NULL DEFAULT 0,
    keys_pushed     INTEGER NOT NULL DEFAULT 0,
    error           TEXT
);
CREATE INDEX ix_push_runs_started ON push_runs(started_at_ms DESC);

CREATE TABLE push_attempts (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id        INTEGER NOT NULL REFERENCES push_runs(id) ON DELETE CASCADE,
    channel_id    INTEGER NOT NULL,
    key_count     INTEGER NOT NULL,
    attempts      INTEGER NOT NULL DEFAULT 1,
    http_status   INTEGER,
    success       INTEGER NOT NULL,
    response      TEXT,
    error         TEXT,
    duration_ms   INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL
);
CREATE INDEX ix_push_attempts_run ON push_attempts(run_id);

CREATE TABLE channel_approvals (
    channel_id     INTEGER PRIMARY KEY,
    approved_at_ms INTEGER NOT NULL
);
"#;

const SCHEMA_V2: &str = r#"
ALTER TABLE api_keys ADD COLUMN models TEXT;
UPDATE api_keys SET models = json_array(model) WHERE models IS NULL;
"#;

const SCHEMA_V3: &str = r#"
ALTER TABLE channel_rules
ADD COLUMN key_mode TEXT NOT NULL DEFAULT 'replace'
CHECK (key_mode IN ('replace', 'append'));
ALTER TABLE channel_approvals
ADD COLUMN approved_key_mode TEXT NOT NULL DEFAULT 'replace'
CHECK (approved_key_mode IN ('replace', 'append'));
"#;

const SCHEMA_V5: &str = r#"
ALTER TABLE collect_batches
ADD COLUMN schedule_id INTEGER REFERENCES collect_batch_schedules(id) ON DELETE SET NULL;
CREATE INDEX ix_collect_batches_schedule
    ON collect_batches(schedule_id, created_at_ms DESC);
"#;

const SCHEMA_V4: &str = r#"
CREATE TABLE collect_clients (
    id                 INTEGER PRIMARY KEY AUTOINCREMENT,
    slug               TEXT    NOT NULL UNIQUE,
    name               TEXT    NOT NULL UNIQUE,
    token_hash         TEXT    NOT NULL,
    status             TEXT    NOT NULL DEFAULT 'active'
                               CHECK (status IN ('active','disabled','revoked')),
    agent_version      TEXT,
    last_seen_ms       INTEGER,
    last_success_ms    INTEGER,
    last_error_code    TEXT,
    last_error         TEXT,
    created_at_ms      INTEGER NOT NULL,
    updated_at_ms      INTEGER NOT NULL,
    revoked_at_ms      INTEGER
);
CREATE INDEX ix_collect_clients_status_seen
    ON collect_clients(status, last_seen_ms DESC);

CREATE TABLE collect_subscriptions (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    client_id       INTEGER NOT NULL REFERENCES collect_clients(id) ON DELETE CASCADE,
    subscription_key      TEXT    NOT NULL,
    kind            TEXT    NOT NULL DEFAULT 'unknown',
    ingest_subscription   TEXT    NOT NULL,
    models          TEXT,              -- server authoritative model policy, JSON array
    reported_models TEXT,              -- last client report, advisory only
    enabled         INTEGER NOT NULL DEFAULT 0,
    available       INTEGER NOT NULL DEFAULT 1,
    last_seen_ms    INTEGER,
    created_at_ms   INTEGER NOT NULL,
    updated_at_ms   INTEGER NOT NULL,
    UNIQUE (client_id, subscription_key),
    UNIQUE (ingest_subscription)
);
CREATE INDEX ix_collect_subscriptions_client
    ON collect_subscriptions(client_id, enabled);

CREATE TABLE collect_batches (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    label           TEXT,
    trigger         TEXT    NOT NULL DEFAULT 'manual'
                            CHECK (trigger IN ('manual','retry','schedule')),
    status          TEXT    NOT NULL DEFAULT 'queued'
                            CHECK (status IN ('queued','running','success',
                                              'partial','failed','canceled','expired')),
    parent_batch_id INTEGER REFERENCES collect_batches(id) ON DELETE SET NULL,
    requested_by    TEXT,
    clients_total   INTEGER NOT NULL DEFAULT 0,
    clients_ok      INTEGER NOT NULL DEFAULT 0,
    clients_failed  INTEGER NOT NULL DEFAULT 0,
    clients_skipped INTEGER NOT NULL DEFAULT 0,
    subscription_timeout_ms INTEGER NOT NULL,
    budget_ms         INTEGER NOT NULL,
    job_deadline_secs INTEGER NOT NULL,
    created_at_ms   INTEGER NOT NULL,
    started_at_ms   INTEGER,
    finished_at_ms  INTEGER,
    push_run_id     INTEGER REFERENCES push_runs(id) ON DELETE SET NULL,
    note            TEXT
);
CREATE INDEX ix_collect_batches_status_created
    ON collect_batches(status, created_at_ms DESC);

CREATE TABLE collect_jobs (
    id                 INTEGER PRIMARY KEY AUTOINCREMENT,
    job_uid            TEXT    NOT NULL UNIQUE,
    batch_id           INTEGER REFERENCES collect_batches(id) ON DELETE CASCADE,
    client_id          INTEGER NOT NULL REFERENCES collect_clients(id) ON DELETE CASCADE,
    trigger            TEXT    NOT NULL DEFAULT 'manual'
                               CHECK (trigger IN ('manual','retry','schedule')),
    status             TEXT    NOT NULL DEFAULT 'queued'
                               CHECK (status IN ('queued','delivered','succeeded',
                                                 'partial','failed','expired','canceled')),
    requested_subscriptions  TEXT    NOT NULL DEFAULT '[]',
                               -- JSON array; elements hold subscription_key/ingest_subscription/models/timeout_ms
    attempt            INTEGER NOT NULL DEFAULT 1,
    budget_ms          INTEGER NOT NULL,
    created_at_ms      INTEGER NOT NULL,
    delivered_at_ms    INTEGER,
    deadline_at_ms     INTEGER NOT NULL,
    finished_at_ms     INTEGER,
    error_code         TEXT,
    error              TEXT
);
CREATE INDEX ix_collect_jobs_client_status
    ON collect_jobs(client_id, status, created_at_ms DESC);
CREATE INDEX ix_collect_jobs_status_deadline
    ON collect_jobs(status, deadline_at_ms);
CREATE INDEX ix_collect_jobs_batch
    ON collect_jobs(batch_id);
CREATE UNIQUE INDEX ux_collect_jobs_active_client
    ON collect_jobs(client_id)
    WHERE status IN ('queued','delivered');

CREATE TABLE collect_job_items (
    id                   INTEGER PRIMARY KEY AUTOINCREMENT,
    job_id               INTEGER NOT NULL REFERENCES collect_jobs(id) ON DELETE CASCADE,
    subscription_key           TEXT    NOT NULL,
    ingest_subscription        TEXT,
    status               TEXT    NOT NULL
                                 CHECK (status IN ('success','failed','skipped')),
    key_fingerprint      TEXT,
    api_key_id           INTEGER REFERENCES api_keys(id) ON DELETE SET NULL,
    replaced_api_key_id  INTEGER REFERENCES api_keys(id) ON DELETE SET NULL,
    models               TEXT,
    error_code           TEXT,
    error                TEXT,
    duration_ms          INTEGER,
    created_at_ms        INTEGER NOT NULL,
    UNIQUE (job_id, subscription_key)
);
CREATE INDEX ix_collect_job_items_job
    ON collect_job_items(job_id, status);

CREATE TABLE collect_events (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    at_ms      INTEGER NOT NULL,
    actor      TEXT    NOT NULL,
    kind       TEXT    NOT NULL,
    severity   TEXT    NOT NULL DEFAULT 'info'
                       CHECK (severity IN ('info','warning','error')),
    client_id  INTEGER REFERENCES collect_clients(id) ON DELETE SET NULL,
    batch_id   INTEGER REFERENCES collect_batches(id) ON DELETE SET NULL,
    job_id     INTEGER REFERENCES collect_jobs(id) ON DELETE SET NULL,
    detail     TEXT    NOT NULL DEFAULT ''
);
CREATE INDEX ix_collect_events_time
    ON collect_events(at_ms DESC);
CREATE INDEX ix_collect_events_client
    ON collect_events(client_id, at_ms DESC);

CREATE TABLE collect_schedules (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    client_id      INTEGER NOT NULL REFERENCES collect_clients(id) ON DELETE CASCADE,
    expression     TEXT    NOT NULL,
    enabled        INTEGER NOT NULL DEFAULT 1,
    last_run_ms    INTEGER,
    created_at_ms  INTEGER NOT NULL,
    updated_at_ms  INTEGER NOT NULL,
    UNIQUE (client_id, expression)
);

CREATE TABLE collect_batch_schedules (
    id                 INTEGER PRIMARY KEY AUTOINCREMENT,
    label              TEXT,
    client_ids         TEXT    NOT NULL,
    subscription_keys        TEXT,
    subscription_timeout_ms  INTEGER NOT NULL,
    budget_ms          INTEGER NOT NULL,
    job_deadline_secs  INTEGER NOT NULL,
    expression         TEXT    NOT NULL,
    enabled            INTEGER NOT NULL DEFAULT 1,
    last_batch_id      INTEGER REFERENCES collect_batches(id) ON DELETE SET NULL,
    last_run_ms        INTEGER,
    last_skipped_at_ms INTEGER,
    last_skip_reason   TEXT,
    created_at_ms      INTEGER NOT NULL,
    updated_at_ms      INTEGER NOT NULL
);
CREATE INDEX ix_collect_batch_schedules_enabled
    ON collect_batch_schedules(enabled);
"#;

const SCHEMA_V7: &str = r#"
ALTER TABLE channel_approvals
ADD COLUMN enable_all_after_push INTEGER NOT NULL DEFAULT 0;
ALTER TABLE channel_approvals
ADD COLUMN enable_all_key_mode TEXT NOT NULL DEFAULT 'replace'
CHECK (enable_all_key_mode IN ('replace', 'append'));
UPDATE channel_approvals
SET enable_all_after_push = 1
WHERE approved_key_mode = 'replace';

ALTER TABLE push_attempts
ADD COLUMN enable_all_attempted INTEGER NOT NULL DEFAULT 0;
ALTER TABLE push_attempts
ADD COLUMN enable_all_success INTEGER;
ALTER TABLE push_attempts
ADD COLUMN enable_all_http_status INTEGER;
ALTER TABLE push_attempts
ADD COLUMN enable_all_count INTEGER;
ALTER TABLE push_attempts
ADD COLUMN enable_all_attempts INTEGER NOT NULL DEFAULT 0;
ALTER TABLE push_attempts
ADD COLUMN enable_all_error TEXT;
"#;

const SCHEMA_V8: &str = r#"
ALTER TABLE collect_batch_schedules
RENAME COLUMN subscription_keys TO subscription_names;

UPDATE collect_batch_schedules
SET subscription_names = (
    SELECT json_group_array(name)
      FROM (
          SELECT DISTINCT clients.slug || '/' || saved.value AS name
            FROM json_each(collect_batch_schedules.client_ids) AS selected
            JOIN collect_clients AS clients ON clients.id = selected.value
            JOIN json_each(collect_batch_schedules.subscription_names) AS saved
      )
)
WHERE subscription_names IS NOT NULL
  AND json_valid(subscription_names) = 1
  AND json_valid(client_ids) = 1;

CREATE TABLE collect_subscriptions_v8 (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    client_id       INTEGER NOT NULL REFERENCES collect_clients(id) ON DELETE CASCADE,
    name            TEXT    NOT NULL,
    models          TEXT,
    enabled         INTEGER NOT NULL DEFAULT 0,
    available       INTEGER NOT NULL DEFAULT 1,
    last_seen_ms    INTEGER,
    created_at_ms   INTEGER NOT NULL,
    updated_at_ms   INTEGER NOT NULL,
    UNIQUE (client_id, name),
    UNIQUE (name)
);
INSERT INTO collect_subscriptions_v8
    (id, client_id, name, models, enabled, available,
     last_seen_ms, created_at_ms, updated_at_ms)
SELECT id, client_id, ingest_subscription, models, enabled, available,
       last_seen_ms, created_at_ms, updated_at_ms
  FROM collect_subscriptions;
DROP TABLE collect_subscriptions;
ALTER TABLE collect_subscriptions_v8 RENAME TO collect_subscriptions;
CREATE INDEX ix_collect_subscriptions_client
    ON collect_subscriptions(client_id, enabled);

CREATE TABLE collect_job_items_v8 (
    id                   INTEGER PRIMARY KEY AUTOINCREMENT,
    job_id               INTEGER NOT NULL REFERENCES collect_jobs(id) ON DELETE CASCADE,
    name                 TEXT    NOT NULL,
    status               TEXT    NOT NULL
                                 CHECK (status IN ('success','failed','skipped')),
    key_fingerprint      TEXT,
    api_key_id           INTEGER REFERENCES api_keys(id) ON DELETE SET NULL,
    replaced_api_key_id  INTEGER REFERENCES api_keys(id) ON DELETE SET NULL,
    models               TEXT,
    error_code           TEXT,
    error                TEXT,
    duration_ms          INTEGER,
    created_at_ms        INTEGER NOT NULL,
    UNIQUE (job_id, name)
);
INSERT INTO collect_job_items_v8
    (id, job_id, name, status, key_fingerprint, api_key_id, replaced_api_key_id,
     models, error_code, error, duration_ms, created_at_ms)
SELECT id, job_id,
       COALESCE(ingest_subscription, subscription_key),
       status, key_fingerprint, api_key_id, replaced_api_key_id,
       models, error_code, error, duration_ms, created_at_ms
  FROM collect_job_items;
DROP TABLE collect_job_items;
ALTER TABLE collect_job_items_v8 RENAME TO collect_job_items;
CREATE INDEX ix_collect_job_items_job
    ON collect_job_items(job_id, status);

UPDATE collect_jobs
   SET requested_subscriptions = (
       SELECT json_group_array(json_object(
           'name', json_extract(value, '$.ingest_subscription'),
           'models', json_extract(value, '$.models'),
           'timeout_ms', json_extract(value, '$.timeout_ms')
       ))
         FROM json_each(collect_jobs.requested_subscriptions)
   )
 WHERE json_valid(requested_subscriptions) = 1
   AND json_array_length(requested_subscriptions) > 0;
"#;

#[derive(Debug, Clone, Default)]
pub struct KeyFilter {
    pub status: Option<KeyStatus>,
    pub query: Option<String>,
    pub limit: i64,
    pub offset: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportWriteKind {
    New,
    Update,
    Unchanged,
    Replaced,
    SkippedConflict,
}

#[derive(Debug, Clone)]
pub struct NewPushAttempt<'a> {
    pub run_id: i64,
    pub channel_id: i64,
    pub key_count: i64,
    pub attempts: i64,
    pub http_status: Option<i64>,
    pub success: bool,
    pub response: Option<&'a str>,
    pub error: Option<&'a str>,
    pub enable_all_attempted: bool,
    pub enable_all_success: Option<bool>,
    pub enable_all_http_status: Option<i64>,
    pub enable_all_count: Option<i64>,
    pub enable_all_attempts: i64,
    pub enable_all_error: Option<&'a str>,
    pub duration_ms: i64,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone)]
pub struct PlanSnapshot {
    pub keys: Vec<ApiKey>,
    pub rules: Vec<ChannelRule>,
    pub approvals: Vec<ChannelApproval>,
}

/// Result of a batch rule create.
#[derive(Debug, Default)]
pub struct CreateRulesOutcome {
    pub items: Vec<ChannelRule>,
    pub skipped_models: Vec<String>,
}

/// Result of a batch rule update.
///
/// The current rule becomes the first model. The remaining models become new
/// rules. A conflict means the first model is already used by another rule.
#[derive(Debug, Default)]
pub struct UpdateRulesOutcome {
    pub updated: Option<ChannelRule>,
    pub created: Vec<ChannelRule>,
    pub skipped_models: Vec<String>,
    pub conflict_model: Option<String>,
}

/// Reasons that checked approval rejects a write.
///
/// The API layer downcasts this type to its own 409 responses. The store
/// layer does not know about HTTP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalConflict {
    HostChanged,
    ChannelNotInPlan,
    KeyModeChanged(KeyMode),
}

impl std::fmt::Display for ApprovalConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::HostChanged => f.write_str("NewAPI host changed"),
            Self::ChannelNotInPlan => {
                f.write_str("channel has no matching keys for the current rules")
            }
            Self::KeyModeChanged(mode) => write!(f, "channel key mode changed to {mode}"),
        }
    }
}

impl std::error::Error for ApprovalConflict {}

#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
}

impl std::fmt::Debug for Db {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Db").finish_non_exhaustive()
    }
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).with_context(|| {
                format!("cannot create database directory {}", parent.display())
            })?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("cannot open database {}", path.display()))?;
        let db = Self::from_connection(conn)?;
        harden_database_permissions(path);
        Ok(db)
    }

    pub fn in_memory() -> Result<Self> {
        Self::from_connection(Connection::open_in_memory()?)
    }

    fn from_connection(mut conn: Connection) -> Result<Self> {
        let _: String = conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
        conn.execute_batch(
            "PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000; PRAGMA synchronous=NORMAL; \
             PRAGMA secure_delete=ON;",
        )?;
        migrate(&mut conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn lock(&self) -> parking_lot::MutexGuard<'_, Connection> {
        self.conn.lock()
    }

    pub(crate) fn with_conn<T>(
        &self,
        f: impl FnOnce(&mut rusqlite::Connection) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let mut conn = self.lock();
        f(&mut conn)
    }

    pub fn ingest_key(&self, input: NormalizedIngest, now_ms: i64) -> Result<IngestOutcome> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let outcome = ingest_key_tx(&tx, input, now_ms)?;
        tx.commit()?;
        Ok(outcome)
    }
}

/// Write one ingest inside an open transaction.
///
/// The caller commits the transaction.
pub(crate) fn ingest_key_tx(
    tx: &rusqlite::Transaction<'_>,
    input: NormalizedIngest,
    now_ms: i64,
) -> anyhow::Result<IngestOutcome> {
    let primary_model = input.models.first().cloned().unwrap_or_default();
    let stored_models = serde_json::to_string(&input.models)?;

    let existing = tx
        .query_row(
            "SELECT * FROM api_keys WHERE subscription = ?1 AND status = 'active'",
            params![input.subscription],
            map_key,
        )
        .optional()?;

    let (record, replaced, refreshed, model_changed, models_changed) = match existing {
        Some(old) if old.key == input.key => {
            let models_changed =
                (!same_model_set(&old.models, &input.models)).then(|| old.models.clone());
            let model_changed =
                (models_changed.is_some() && old.model != primary_model).then(|| old.model.clone());
            if models_changed.is_some() {
                tx.execute(
                    "UPDATE api_keys
                            SET model = ?1, models = ?2, reported_at_ms = ?3
                          WHERE id = ?4",
                    params![primary_model, stored_models, now_ms, old.id],
                )?;
            } else {
                tx.execute(
                    "UPDATE api_keys SET reported_at_ms = ?1 WHERE id = ?2",
                    params![now_ms, old.id],
                )?;
            }
            let record = tx.query_row(
                "SELECT * FROM api_keys WHERE id = ?1",
                params![old.id],
                map_key,
            )?;
            (record, None, true, model_changed, models_changed)
        }
        Some(old) => {
            tx.execute(
                "UPDATE api_keys
                        SET status = 'invalidated', invalidated_at_ms = ?1, replaced_by_id = NULL
                      WHERE id = ?2",
                params![now_ms, old.id],
            )?;
            tx.execute(
                "INSERT INTO api_keys (subscription, model, models, key, status, reported_at_ms)
                     VALUES (?1, ?2, ?3, ?4, 'active', ?5)",
                params![
                    input.subscription,
                    primary_model,
                    stored_models,
                    input.key,
                    now_ms
                ],
            )?;
            let new_id = tx.last_insert_rowid();
            tx.execute(
                "UPDATE api_keys SET replaced_by_id = ?1 WHERE id = ?2",
                params![new_id, old.id],
            )?;
            let record = tx.query_row(
                "SELECT * FROM api_keys WHERE id = ?1",
                params![new_id],
                map_key,
            )?;
            let old = tx.query_row(
                "SELECT * FROM api_keys WHERE id = ?1",
                params![old.id],
                map_key,
            )?;
            (record, Some(old), false, None, None)
        }
        None => {
            tx.execute(
                "INSERT INTO api_keys (subscription, model, models, key, status, reported_at_ms)
                     VALUES (?1, ?2, ?3, ?4, 'active', ?5)",
                params![
                    input.subscription,
                    primary_model,
                    stored_models,
                    input.key,
                    now_ms
                ],
            )?;
            let id = tx.last_insert_rowid();
            let record =
                tx.query_row("SELECT * FROM api_keys WHERE id = ?1", params![id], map_key)?;
            (record, None, false, None, None)
        }
    };

    Ok(IngestOutcome {
        record: KeySummary::from(&record),
        replaced: replaced.as_ref().map(KeySummary::from),
        refreshed,
        model_changed,
        models_changed,
    })
}

impl Db {
    pub fn get_key(&self, id: i64) -> Result<Option<ApiKey>> {
        let conn = self.lock();
        Ok(conn
            .query_row("SELECT * FROM api_keys WHERE id = ?1", params![id], map_key)
            .optional()?)
    }

    pub fn list_keys(&self, filter: &KeyFilter) -> Result<(Vec<ApiKey>, i64)> {
        let conn = self.lock();
        let (where_sql, values) = key_filter_clause(filter);
        let total: i64 = conn.query_row(
            &format!("SELECT COUNT(*) FROM api_keys WHERE {where_sql}"),
            rusqlite::params_from_iter(values.iter()),
            |row| row.get(0),
        )?;

        let mut item_values = values;
        let limit = filter.limit.clamp(1, 500);
        let offset = filter.offset.max(0);
        item_values.push(rusqlite::types::Value::Integer(limit));
        item_values.push(rusqlite::types::Value::Integer(offset));
        let mut stmt = conn.prepare(&format!(
            "SELECT * FROM api_keys WHERE {where_sql}
             ORDER BY reported_at_ms DESC, id DESC LIMIT ? OFFSET ?"
        ))?;
        let items = stmt
            .query_map(rusqlite::params_from_iter(item_values.iter()), map_key)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((items, total))
    }

    /// Return every key matching the filter, in the same order as the list.
    pub fn export_keys(&self, filter: &KeyFilter) -> Result<Vec<ApiKey>> {
        let conn = self.lock();
        let (where_sql, values) = key_filter_clause(filter);
        let mut stmt = conn.prepare(&format!(
            "SELECT * FROM api_keys WHERE {where_sql}
             ORDER BY reported_at_ms DESC, id DESC"
        ))?;
        let items = stmt
            .query_map(rusqlite::params_from_iter(values.iter()), map_key)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(items)
    }

    /// Apply validated import rows atomically and report each row's outcome.
    ///
    /// The caller guarantees one row per subscription. Classification and
    /// writes happen under one immediate transaction, so the result reflects
    /// the data at import time rather than at preview time.
    pub fn import_keys(
        &self,
        inputs: &[&NormalizedIngest],
        replace_conflicts: bool,
        now_ms: i64,
    ) -> Result<Vec<ImportWriteKind>> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut outcomes = Vec::with_capacity(inputs.len());
        for input in inputs {
            let existing = tx
                .query_row(
                    "SELECT * FROM api_keys WHERE subscription = ?1 AND status = 'active'",
                    params![input.subscription],
                    map_key,
                )
                .optional()?;
            let kind = match existing {
                None => {
                    ingest_key_tx(&tx, (*input).clone(), now_ms)?;
                    ImportWriteKind::New
                }
                Some(current) if current.key == input.key => {
                    if same_model_set(&current.models, &input.models) {
                        ImportWriteKind::Unchanged
                    } else {
                        ingest_key_tx(&tx, (*input).clone(), now_ms)?;
                        ImportWriteKind::Update
                    }
                }
                Some(_) if !replace_conflicts => ImportWriteKind::SkippedConflict,
                Some(_) => {
                    ingest_key_tx(&tx, (*input).clone(), now_ms)?;
                    ImportWriteKind::Replaced
                }
            };
            outcomes.push(kind);
        }
        tx.commit()?;
        Ok(outcomes)
    }

    pub fn invalidate_key(&self, id: i64, now_ms: i64) -> Result<bool> {
        let conn = self.lock();
        let changed = conn.execute(
            "UPDATE api_keys SET status = 'invalidated', invalidated_at_ms = ?1
              WHERE id = ?2 AND status = 'active'",
            params![now_ms, id],
        )?;
        Ok(changed > 0)
    }

    /// Update the key value of one active record in place.
    ///
    /// The update keeps the id, subscription, models, status, and timestamps.
    /// Invalidated and missing records return `None`.
    pub fn update_key(&self, id: i64, key: &str) -> Result<Option<ApiKey>> {
        let conn = self.lock();
        let changed = conn.execute(
            "UPDATE api_keys SET key = ?1 WHERE id = ?2 AND status = 'active'",
            params![key, id],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        Ok(conn
            .query_row("SELECT * FROM api_keys WHERE id = ?1", params![id], map_key)
            .optional()?)
    }

    pub fn active_keys(&self) -> Result<Vec<ApiKey>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT * FROM api_keys WHERE status = 'active'
             ORDER BY reported_at_ms DESC, id DESC",
        )?;
        Ok(stmt
            .query_map([], map_key)?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Read active keys, all rules, and all approvals in one locked snapshot.
    pub fn plan_snapshot(&self) -> Result<PlanSnapshot> {
        let conn = self.lock();
        plan_snapshot_conn(&conn)
    }

    pub fn count_active_keys(&self) -> Result<i64> {
        count_where(&self.lock(), "api_keys", "status = 'active'")
    }

    pub fn count_invalidated_keys(&self) -> Result<i64> {
        count_where(&self.lock(), "api_keys", "status = 'invalidated'")
    }

    pub fn count_active_subscriptions(&self) -> Result<i64> {
        let conn = self.lock();
        Ok(conn.query_row(
            "SELECT COUNT(DISTINCT subscription) FROM api_keys WHERE status = 'active'",
            [],
            |row| row.get(0),
        )?)
    }

    pub fn list_rules(&self, enabled_only: bool) -> Result<Vec<ChannelRule>> {
        let conn = self.lock();
        let sql = if enabled_only {
            "SELECT * FROM channel_rules WHERE enabled = 1 ORDER BY id DESC"
        } else {
            "SELECT * FROM channel_rules ORDER BY id DESC"
        };
        let mut stmt = conn.prepare(sql)?;
        Ok(stmt
            .query_map([], map_rule)?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn get_rule(&self, id: i64) -> Result<Option<ChannelRule>> {
        let conn = self.lock();
        Ok(conn
            .query_row(
                "SELECT * FROM channel_rules WHERE id = ?1",
                params![id],
                map_rule,
            )
            .optional()?)
    }

    pub fn create_rule(&self, input: RuleInput, now_ms: i64) -> Result<ChannelRule> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO channel_rules
                (subscription, model, channel_id, enabled, key_mode, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
            params![
                input.subscription,
                input.model,
                input.channel_id,
                i64::from(input.enabled),
                input.key_mode.as_str(),
                now_ms
            ],
        )?;
        let id = conn.last_insert_rowid();
        conn.query_row(
            "SELECT * FROM channel_rules WHERE id = ?1",
            params![id],
            map_rule,
        )
        .map_err(Into::into)
    }

    /// Create one rule for each model in one transaction.
    ///
    /// A model with an existing rule for the same subscription and channel is
    /// skipped. The result reports the created rules and the skipped models.
    pub fn create_rules(&self, input: RuleBatchInput, now_ms: i64) -> Result<CreateRulesOutcome> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut outcome = CreateRulesOutcome::default();

        for model in input.models {
            let exists = tx
                .query_row(
                    "SELECT 1 FROM channel_rules
                      WHERE subscription = ?1 AND model = ?2 AND channel_id = ?3",
                    params![input.subscription, model, input.channel_id],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if exists {
                outcome.skipped_models.push(model);
                continue;
            }

            tx.execute(
                "INSERT INTO channel_rules
                    (subscription, model, channel_id, enabled, key_mode, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                params![
                    input.subscription,
                    model,
                    input.channel_id,
                    i64::from(input.enabled),
                    input.key_mode.as_str(),
                    now_ms
                ],
            )?;
            let id = tx.last_insert_rowid();
            let rule = tx.query_row(
                "SELECT * FROM channel_rules WHERE id = ?1",
                params![id],
                map_rule,
            )?;
            outcome.items.push(rule);
        }

        tx.commit()?;
        Ok(outcome)
    }

    /// Update one rule to a set of models.
    ///
    /// The current rule becomes the first model. The remaining models become
    /// new rules in the same transaction. A model that already has a rule for
    /// the same subscription and channel is skipped. If the first model is used by
    /// another rule, no write happens and `conflict_model` reports the model.
    pub fn update_rules(
        &self,
        id: i64,
        input: RuleBatchInput,
        now_ms: i64,
    ) -> Result<Option<UpdateRulesOutcome>> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let exists = tx
            .query_row(
                "SELECT 1 FROM channel_rules WHERE id = ?1",
                params![id],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if !exists {
            return Ok(None);
        }

        let Some((first, rest)) = input.models.split_first() else {
            return Ok(Some(UpdateRulesOutcome::default()));
        };

        let conflict = tx
            .query_row(
                "SELECT 1 FROM channel_rules
                  WHERE subscription = ?1 AND model = ?2 AND channel_id = ?3 AND id <> ?4",
                params![input.subscription, first, input.channel_id, id],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if conflict {
            return Ok(Some(UpdateRulesOutcome {
                conflict_model: Some(first.clone()),
                ..UpdateRulesOutcome::default()
            }));
        }

        tx.execute(
            "UPDATE channel_rules
                SET subscription = ?1, model = ?2, channel_id = ?3, enabled = ?4,
                    key_mode = ?5, updated_at_ms = ?6
              WHERE id = ?7",
            params![
                input.subscription,
                first,
                input.channel_id,
                i64::from(input.enabled),
                input.key_mode.as_str(),
                now_ms,
                id
            ],
        )?;
        let updated = tx.query_row(
            "SELECT * FROM channel_rules WHERE id = ?1",
            params![id],
            map_rule,
        )?;

        let mut outcome = UpdateRulesOutcome {
            updated: Some(updated),
            ..UpdateRulesOutcome::default()
        };
        for model in rest {
            let exists = tx
                .query_row(
                    "SELECT 1 FROM channel_rules
                      WHERE subscription = ?1 AND model = ?2 AND channel_id = ?3",
                    params![input.subscription, model, input.channel_id],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if exists {
                outcome.skipped_models.push(model.clone());
                continue;
            }

            tx.execute(
                "INSERT INTO channel_rules
                    (subscription, model, channel_id, enabled, key_mode, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                params![
                    input.subscription,
                    model,
                    input.channel_id,
                    i64::from(input.enabled),
                    input.key_mode.as_str(),
                    now_ms
                ],
            )?;
            let new_id = tx.last_insert_rowid();
            let rule = tx.query_row(
                "SELECT * FROM channel_rules WHERE id = ?1",
                params![new_id],
                map_rule,
            )?;
            outcome.created.push(rule);
        }

        tx.commit()?;
        Ok(Some(outcome))
    }

    pub fn update_rule(
        &self,
        id: i64,
        input: RuleInput,
        now_ms: i64,
    ) -> Result<Option<ChannelRule>> {
        let conn = self.lock();
        let changed = conn.execute(
            "UPDATE channel_rules
                SET subscription = ?1, model = ?2, channel_id = ?3, enabled = ?4,
                    key_mode = ?5, updated_at_ms = ?6
              WHERE id = ?7",
            params![
                input.subscription,
                input.model,
                input.channel_id,
                i64::from(input.enabled),
                input.key_mode.as_str(),
                now_ms,
                id
            ],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        Ok(conn
            .query_row(
                "SELECT * FROM channel_rules WHERE id = ?1",
                params![id],
                map_rule,
            )
            .optional()?)
    }

    pub fn delete_rule(&self, id: i64) -> Result<bool> {
        let conn = self.lock();
        Ok(conn.execute("DELETE FROM channel_rules WHERE id = ?1", params![id])? > 0)
    }

    pub fn count_rules(&self) -> Result<i64> {
        count_where(&self.lock(), "channel_rules", "1 = 1")
    }

    pub fn count_enabled_rules(&self) -> Result<i64> {
        count_where(&self.lock(), "channel_rules", "enabled = 1")
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let conn = self.lock();
        Ok(conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn set_admin_credentials(&self, hash: &str, path: &str) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (key, value) in [
            (crate::credentials::SETTING_ADMIN_TOKEN_HASH, hash),
            (crate::credentials::SETTING_CREDENTIALS_PATH, path),
        ] {
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn delete_setting(&self, key: &str) -> Result<()> {
        let conn = self.lock();
        conn.execute("DELETE FROM settings WHERE key = ?1", params![key])?;
        Ok(())
    }

    pub fn create_push_run(
        &self,
        trigger: Trigger,
        schedule: Option<&str>,
        now_ms: i64,
    ) -> Result<i64> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO push_runs (trigger, schedule, started_at_ms, status)
             VALUES (?1, ?2, ?3, 'running')",
            params![trigger.as_str(), schedule, now_ms],
        )?;
        Ok(conn.last_insert_rowid())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn finish_push_run(
        &self,
        id: i64,
        status: RunStatus,
        channels_total: i64,
        channels_ok: i64,
        channels_failed: i64,
        keys_pushed: i64,
        error: Option<&str>,
        now_ms: i64,
    ) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE push_runs
                SET status = ?1, channels_total = ?2, channels_ok = ?3,
                    channels_failed = ?4, keys_pushed = ?5, error = ?6, finished_at_ms = ?7
              WHERE id = ?8",
            params![
                status.as_str(),
                channels_total,
                channels_ok,
                channels_failed,
                keys_pushed,
                error,
                now_ms,
                id
            ],
        )?;
        Ok(())
    }

    pub fn insert_push_attempt(&self, attempt: NewPushAttempt<'_>) -> Result<i64> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO push_attempts
                (run_id, channel_id, key_count, attempts, http_status, success,
                 response, error, enable_all_attempted, enable_all_success,
                 enable_all_http_status, enable_all_count, enable_all_attempts,
                 enable_all_error, duration_ms, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            params![
                attempt.run_id,
                attempt.channel_id,
                attempt.key_count,
                attempt.attempts,
                attempt.http_status,
                i64::from(attempt.success),
                attempt.response,
                attempt.error,
                i64::from(attempt.enable_all_attempted),
                attempt.enable_all_success.map(i64::from),
                attempt.enable_all_http_status,
                attempt.enable_all_count,
                attempt.enable_all_attempts,
                attempt.enable_all_error,
                attempt.duration_ms,
                attempt.created_at_ms
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn list_push_runs(&self, limit: i64, offset: i64) -> Result<(Vec<PushRun>, i64)> {
        let conn = self.lock();
        let total: i64 = conn.query_row("SELECT COUNT(*) FROM push_runs", [], |row| row.get(0))?;
        let mut stmt = conn.prepare(
            "SELECT * FROM push_runs ORDER BY started_at_ms DESC, id DESC LIMIT ?1 OFFSET ?2",
        )?;
        let items = stmt
            .query_map(params![limit.clamp(1, 500), offset.max(0)], map_run)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((items, total))
    }

    pub fn get_push_run(&self, id: i64) -> Result<Option<PushRun>> {
        let conn = self.lock();
        Ok(conn
            .query_row(
                "SELECT * FROM push_runs WHERE id = ?1",
                params![id],
                map_run,
            )
            .optional()?)
    }

    pub fn list_push_attempts(&self, run_id: i64) -> Result<Vec<PushAttempt>> {
        let conn = self.lock();
        let mut stmt =
            conn.prepare("SELECT * FROM push_attempts WHERE run_id = ?1 ORDER BY id ASC")?;
        Ok(stmt
            .query_map(params![run_id], map_attempt)?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn last_push_run(&self) -> Result<Option<PushRun>> {
        let conn = self.lock();
        Ok(conn
            .query_row(
                "SELECT * FROM push_runs ORDER BY started_at_ms DESC, id DESC LIMIT 1",
                [],
                map_run,
            )
            .optional()?)
    }

    pub fn last_schedule_run(&self) -> Result<Option<PushRun>> {
        let conn = self.lock();
        Ok(conn
            .query_row(
                "SELECT * FROM push_runs WHERE trigger = 'schedule'
                 ORDER BY started_at_ms DESC, id DESC LIMIT 1",
                [],
                map_run,
            )
            .optional()?)
    }

    pub fn recover_orphan_runs(&self, now_ms: i64) -> Result<usize> {
        let conn = self.lock();
        let changed = conn.execute(
            "UPDATE push_runs
                SET status = 'failed', finished_at_ms = ?1,
                    error = COALESCE(error, 'service restarted before the push completed')
              WHERE status = 'running'",
            params![now_ms],
        )?;
        Ok(changed)
    }

    pub fn push_history_retention(&self) -> Result<PushHistoryRetention> {
        let Some(raw) = self.get_setting(SETTING_PUSH_HISTORY_RETENTION)? else {
            return Ok(PushHistoryRetention::default());
        };
        match serde_json::from_str(&raw) {
            Ok(value) => Ok(value),
            Err(error) => {
                tracing::warn!(%error, "invalid push history retention setting; using defaults");
                Ok(PushHistoryRetention::default())
            }
        }
    }

    pub fn set_push_history_retention(&self, value: PushHistoryRetention) -> Result<()> {
        let raw = serde_json::to_string(&value)?;
        self.set_setting(SETTING_PUSH_HISTORY_RETENTION, &raw)
    }

    pub fn count_push_runs(&self) -> Result<i64> {
        let conn = self.lock();
        Ok(conn.query_row("SELECT COUNT(*) FROM push_runs", [], |row| row.get(0))?)
    }

    pub fn count_push_attempts(&self) -> Result<i64> {
        let conn = self.lock();
        Ok(conn.query_row("SELECT COUNT(*) FROM push_attempts", [], |row| row.get(0))?)
    }

    /// Delete push history outside the retention limits.
    ///
    /// The age limit and the run-count limit both apply. A `0` value disables
    /// that limit. Rows with status `running` are always kept.
    pub fn prune_push_history(
        &self,
        now_ms: i64,
        policy: PushHistoryRetention,
        batch_size: i64,
    ) -> Result<PruneReport> {
        let batch_size = batch_size.max(1);
        let attempts_before = self.count_push_attempts()?;
        let mut runs_deleted = 0i64;

        if policy.days > 0 {
            let cutoff = now_ms.saturating_sub(i64::from(policy.days).saturating_mul(DAY_MS));
            loop {
                let deleted = {
                    let conn = self.lock();
                    conn.execute(
                        "DELETE FROM push_runs
                          WHERE id IN (
                              SELECT id FROM push_runs
                               WHERE started_at_ms < ?1 AND status != 'running'
                               ORDER BY started_at_ms ASC
                               LIMIT ?2
                          )",
                        params![cutoff, batch_size],
                    )?
                };
                runs_deleted += deleted as i64;
                if deleted == 0 {
                    break;
                }
                std::thread::yield_now();
            }
        }

        if policy.max_runs > 0 {
            let boundary = {
                let conn = self.lock();
                conn.query_row(
                    "SELECT started_at_ms, id FROM push_runs
                     ORDER BY started_at_ms DESC, id DESC
                     LIMIT 1 OFFSET ?1",
                    params![i64::from(policy.max_runs) - 1],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
                )
                .optional()?
            };
            if let Some((boundary_ms, boundary_id)) = boundary {
                loop {
                    let deleted = {
                        let conn = self.lock();
                        conn.execute(
                            "DELETE FROM push_runs
                              WHERE id IN (
                                  SELECT id FROM push_runs
                                   WHERE (started_at_ms, id) < (?1, ?2)
                                     AND status != 'running'
                                   ORDER BY started_at_ms ASC
                                   LIMIT ?3
                              )",
                            params![boundary_ms, boundary_id, batch_size],
                        )?
                    };
                    runs_deleted += deleted as i64;
                    if deleted == 0 {
                        break;
                    }
                    std::thread::yield_now();
                }
            }
        }

        let attempts_after = self.count_push_attempts()?;
        Ok(PruneReport {
            runs_deleted,
            attempts_deleted: (attempts_before - attempts_after).max(0),
            vacuumed: false,
        })
    }

    /// Reclaim free pages when they exceed the threshold.
    ///
    /// `VACUUM` cannot run in a transaction. It can briefly block other
    /// database calls.
    pub fn maybe_vacuum(&self, free_page_threshold_pct: i64) -> Result<bool> {
        let conn = self.lock();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        let freelist: i64 = conn.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
        let pages: i64 = conn.query_row("PRAGMA page_count", [], |row| row.get(0))?;
        let threshold = free_page_threshold_pct.max(1);
        let should_vacuum = pages > 0
            && freelist > 0
            && freelist.saturating_mul(100) >= pages.saturating_mul(threshold);
        if !should_vacuum {
            conn.execute_batch("PRAGMA optimize;")?;
            return Ok(false);
        }
        conn.execute_batch("VACUUM;")?;
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        conn.execute_batch("PRAGMA optimize;")?;
        Ok(true)
    }

    pub fn approved_channels(&self) -> Result<Vec<ChannelApproval>> {
        let conn = self.lock();
        if !approvals_match_current_host(&conn)? {
            return Ok(Vec::new());
        }
        let mut stmt = conn.prepare("SELECT * FROM channel_approvals ORDER BY channel_id")?;
        Ok(stmt
            .query_map([], map_approval)?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn approved_channel_ids(&self) -> Result<HashSet<i64>> {
        Ok(self
            .approved_channels()?
            .into_iter()
            .map(|approval| approval.channel_id)
            .collect())
    }

    pub fn approve_channels(&self, channel_ids: &[i64], mode: KeyMode, now_ms: i64) -> Result<()> {
        if channel_ids.is_empty() {
            return Ok(());
        }
        let enable_all = mode == KeyMode::Replace;
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut seen = HashSet::new();
        for channel_id in channel_ids {
            if *channel_id <= 0 || !seen.insert(*channel_id) {
                continue;
            }
            tx.execute(
                "INSERT INTO channel_approvals
                    (channel_id, approved_at_ms, approved_key_mode,
                     enable_all_after_push, enable_all_key_mode)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(channel_id) DO UPDATE SET
                     approved_at_ms = excluded.approved_at_ms,
                     approved_key_mode = excluded.approved_key_mode,
                     enable_all_after_push = excluded.enable_all_after_push,
                     enable_all_key_mode = excluded.enable_all_key_mode",
                params![
                    channel_id,
                    now_ms,
                    mode.as_str(),
                    i64::from(enable_all),
                    mode.as_str()
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Approve one channel after checking the current host and plan mode.
    ///
    /// The host check, plan recomputation, mode check, and upsert run in one
    /// `BEGIN IMMEDIATE` transaction. The plan reader uses this transaction's
    /// connection directly; calling `Db::plan_snapshot` here would lock the
    /// same mutex twice.
    pub fn approve_channel_checked(
        &self,
        channel_id: i64,
        expected_host: &str,
        expected_mode: KeyMode,
        enable_all_after_push: bool,
        now_ms: i64,
    ) -> Result<ChannelApproval> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let stored_host: Option<String> = tx
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![SETTING_NEWAPI_HOST],
                |row| row.get(0),
            )
            .optional()?;
        let current_host = stored_host
            .as_deref()
            .unwrap_or_default()
            .trim()
            .trim_end_matches('/');
        let expected_host = expected_host.trim().trim_end_matches('/');
        if current_host != expected_host {
            return Err(anyhow::Error::new(ApprovalConflict::HostChanged));
        }

        let snapshot = plan_snapshot_conn(&tx)?;
        let plan = build_plan(&snapshot.keys, &snapshot.rules);
        let mode = match plan
            .channels
            .iter()
            .find(|channel| channel.channel_id == channel_id)
        {
            Some(channel) => channel.key_mode,
            None => {
                let mut has_append = false;
                let mut has_replace = false;
                for rule in snapshot
                    .rules
                    .iter()
                    .filter(|rule| rule.channel_id == channel_id && rule.enabled)
                {
                    match rule.key_mode {
                        KeyMode::Replace => {
                            has_replace = true;
                            break;
                        }
                        KeyMode::Append => has_append = true,
                    }
                }
                if has_replace {
                    KeyMode::Replace
                } else if has_append {
                    KeyMode::Append
                } else {
                    return Err(anyhow::Error::new(ApprovalConflict::ChannelNotInPlan));
                }
            }
        };
        if mode != expected_mode {
            return Err(anyhow::Error::new(ApprovalConflict::KeyModeChanged(mode)));
        }

        // Approvals from another host must not carry over. The first approval
        // on a new host discards the old rows.
        if !approvals_match_current_host(&tx)? {
            tx.execute("DELETE FROM channel_approvals", [])?;
        }

        let existing_mode: Option<String> = tx
            .query_row(
                "SELECT approved_key_mode FROM channel_approvals WHERE channel_id = ?1",
                params![channel_id],
                |row| row.get(0),
            )
            .optional()?;
        let existing_mode =
            existing_mode.map(|mode| KeyMode::parse(&mode).unwrap_or(KeyMode::Replace));
        // Replace is stronger than append. An approval never downgrades.
        let effective_mode = match (existing_mode, mode) {
            (Some(KeyMode::Replace), _) => KeyMode::Replace,
            (Some(KeyMode::Append), KeyMode::Replace) => KeyMode::Replace,
            (_, current) => current,
        };

        tx.execute(
            "INSERT INTO channel_approvals
                (channel_id, approved_at_ms, approved_key_mode,
                 enable_all_after_push, enable_all_key_mode)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(channel_id) DO UPDATE SET
                 approved_at_ms = excluded.approved_at_ms,
                 approved_key_mode = excluded.approved_key_mode,
                 enable_all_after_push = excluded.enable_all_after_push,
                 enable_all_key_mode = excluded.enable_all_key_mode",
            params![
                channel_id,
                now_ms,
                effective_mode.as_str(),
                i64::from(enable_all_after_push),
                mode.as_str()
            ],
        )?;
        // Bind the approvals to this host. A later host change makes them
        // inactive without deleting the rows, so changing back restores them.
        tx.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![SETTING_NEWAPI_APPROVED_HOST, current_host],
        )?;
        let approval = tx.query_row(
            "SELECT * FROM channel_approvals WHERE channel_id = ?1",
            params![channel_id],
            map_approval,
        )?;
        tx.commit()?;
        Ok(approval)
    }

    pub fn revoke_channel_approval(&self, channel_id: i64) -> Result<bool> {
        let conn = self.lock();
        Ok(conn.execute(
            "DELETE FROM channel_approvals WHERE channel_id = ?1",
            params![channel_id],
        )? > 0)
    }

    pub fn clear_channel_approvals(&self) -> Result<usize> {
        let conn = self.lock();
        Ok(conn.execute("DELETE FROM channel_approvals", [])?)
    }

    /// Apply NewAPI host and token changes in one transaction.
    ///
    /// `host`: `Some` writes the value. `token`: `Some` writes a non-empty
    /// value when `clear_token` is false. `host_changed` makes existing
    /// approvals inactive for the new host. The rows stay in the table, so
    /// changing back to the approved host restores them. Returns the number
    /// of approvals that became inactive.
    pub fn update_newapi_settings(
        &self,
        host: Option<&str>,
        token: Option<&str>,
        clear_token: bool,
        host_changed: bool,
    ) -> Result<usize> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let old_host: String = tx
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![SETTING_NEWAPI_HOST],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or_default();
        if let Some(host) = host {
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![SETTING_NEWAPI_HOST, host],
            )?;
        }
        if clear_token {
            tx.execute(
                "DELETE FROM settings WHERE key = ?1",
                params![SETTING_NEWAPI_TOKEN],
            )?;
        } else if let Some(token) = token.filter(|token| !token.is_empty()) {
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![SETTING_NEWAPI_TOKEN, token],
            )?;
        }
        let scoped = if host_changed {
            let count: i64 = tx.query_row("SELECT COUNT(*) FROM channel_approvals", [], |row| {
                row.get(0)
            })?;
            if count > 0 {
                let approved_host: Option<String> = tx
                    .query_row(
                        "SELECT value FROM settings WHERE key = ?1",
                        params![SETTING_NEWAPI_APPROVED_HOST],
                        |row| row.get(0),
                    )
                    .optional()?;
                if approved_host.is_none() {
                    tx.execute(
                        "INSERT INTO settings (key, value) VALUES (?1, ?2)
                         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                        params![SETTING_NEWAPI_APPROVED_HOST, normalized_host(&old_host)],
                    )?;
                }
            }
            count as usize
        } else {
            0
        };
        tx.commit()?;
        Ok(scoped)
    }

    pub fn schedules(&self) -> Result<Option<Vec<String>>> {
        let Some(raw) = self.get_setting(SETTING_SCHEDULES)? else {
            return Ok(None);
        };
        let schedules: Vec<String> =
            serde_json::from_str(&raw).context("stored push schedules are not valid JSON")?;
        Ok(Some(schedules))
    }

    pub fn set_schedules(&self, schedules: &[String]) -> Result<()> {
        let raw = serde_json::to_string(schedules)?;
        self.set_setting(SETTING_SCHEDULES, &raw)
    }
}

fn migrate(conn: &mut Connection) -> Result<()> {
    let version = read_user_version(conn)?;
    if version > SCHEMA_VERSION {
        anyhow::bail!(
            "database schema version {version} is newer than supported version {SCHEMA_VERSION}"
        );
    }
    if version < 1 {
        let tx = conn.transaction()?;
        tx.execute_batch(SCHEMA_V1)?;
        tx.pragma_update(None, "user_version", 1)?;
        tx.commit()?;
    }

    let version = read_user_version(conn)?;
    if version < 2 {
        let tx = conn.transaction()?;
        tx.execute_batch(SCHEMA_V2)?;
        tx.pragma_update(None, "user_version", 2)?;
        tx.commit()?;
    }

    let version = read_user_version(conn)?;
    if version < 3 {
        let tx = conn.transaction()?;
        tx.execute_batch(SCHEMA_V3)?;
        tx.pragma_update(None, "user_version", 3)?;
        tx.commit()?;
    }

    let version = read_user_version(conn)?;
    if version < 4 {
        let tx = conn.transaction()?;
        tx.execute_batch(SCHEMA_V4)?;
        tx.pragma_update(None, "user_version", 4)?;
        tx.commit()?;
    }

    let version = read_user_version(conn)?;
    if version < 5 {
        let tx = conn.transaction()?;
        tx.execute_batch(SCHEMA_V5)?;
        tx.pragma_update(None, "user_version", 5)?;
        tx.commit()?;
    }

    let version = read_user_version(conn)?;
    if version < 6 {
        let tx = conn.transaction()?;
        migrate_v6(&tx)?;
        tx.pragma_update(None, "user_version", 6)?;
        tx.commit()?;
    }

    let version = read_user_version(conn)?;
    if version < 7 {
        let tx = conn.transaction()?;
        tx.execute_batch(SCHEMA_V7)?;
        tx.pragma_update(None, "user_version", 7)?;
        tx.commit()?;
    }

    let version = read_user_version(conn)?;
    if version < 8 {
        let tx = conn.transaction()?;
        tx.execute_batch(SCHEMA_V8)?;
        tx.pragma_update(None, "user_version", 8)?;
        tx.commit()?;
    }

    // Repair rows written by an older binary after the v2 migration, or rows
    // with damaged models data. The model column remains the fallback.
    let repaired = conn.execute(
        "UPDATE api_keys SET models = json_array(model)
          WHERE CASE
              WHEN models IS NULL THEN 1
              WHEN json_valid(models) = 0 THEN 1
              WHEN json_type(models) != 'array' THEN 1
              WHEN json_array_length(models) = 0 AND model != '' THEN 1
              WHEN json_array_length(models) = 0 AND model = '' THEN 0
              WHEN NOT EXISTS (
                  SELECT 1 FROM json_each(api_keys.models)
                   WHERE json_each.value = api_keys.model
              ) THEN 1
              ELSE 0
          END",
        [],
    )?;
    if repaired > 0 {
        tracing::warn!(repaired, "repaired api_keys.models values");
    }
    Ok(())
}

fn migrate_v6(conn: &Connection) -> Result<()> {
    if table_exists(conn, "collect_sources")? {
        conn.execute(
            "ALTER TABLE collect_sources RENAME TO collect_subscriptions",
            [],
        )?;
    }

    for (table, old, new) in [
        ("api_keys", "source", "subscription"),
        ("channel_rules", "source", "subscription"),
        ("collect_subscriptions", "source_key", "subscription_key"),
        (
            "collect_subscriptions",
            "ingest_source",
            "ingest_subscription",
        ),
        (
            "collect_batches",
            "source_timeout_ms",
            "subscription_timeout_ms",
        ),
        (
            "collect_jobs",
            "requested_sources",
            "requested_subscriptions",
        ),
        ("collect_job_items", "source_key", "subscription_key"),
        ("collect_job_items", "ingest_source", "ingest_subscription"),
        (
            "collect_batch_schedules",
            "source_keys",
            "subscription_keys",
        ),
        (
            "collect_batch_schedules",
            "source_timeout_ms",
            "subscription_timeout_ms",
        ),
    ] {
        if column_exists(conn, table, old)? {
            conn.execute(
                &format!("ALTER TABLE {table} RENAME COLUMN {old} TO {new}"),
                [],
            )?;
        }
    }

    if index_exists(conn, "ux_api_keys_active_source")? {
        conn.execute("DROP INDEX ux_api_keys_active_source", [])?;
    }
    conn.execute(
        "CREATE UNIQUE INDEX IF NOT EXISTS ux_api_keys_active_subscription
             ON api_keys(subscription) WHERE status = 'active'",
        [],
    )?;

    if index_exists(conn, "ix_collect_sources_client")? {
        conn.execute("DROP INDEX ix_collect_sources_client", [])?;
    }
    conn.execute(
        "CREATE INDEX IF NOT EXISTS ix_collect_subscriptions_client
             ON collect_subscriptions(client_id, enabled)",
        [],
    )?;

    conn.execute(
        "UPDATE OR REPLACE settings SET key = 'collect_subscription_timeout_ms'
          WHERE key = 'collect_source_timeout_ms'",
        [],
    )?;
    conn.execute(
        "UPDATE OR REPLACE settings SET key = 'collect_max_subscriptions_per_job'
          WHERE key = 'collect_max_sources_per_job'",
        [],
    )?;

    if column_exists(conn, "collect_jobs", "requested_subscriptions")? {
        conn.execute(
            "UPDATE collect_jobs
                SET requested_subscriptions =
                    replace(replace(requested_subscriptions,
                                    '\"source_key\"', '\"subscription_key\"'),
                            '\"ingest_source\"', '\"ingest_subscription\"')
              WHERE requested_subscriptions LIKE '%\"source_key\"%'
                 OR requested_subscriptions LIKE '%\"ingest_source\"%'",
            [],
        )?;
    }

    conn.execute(
        "UPDATE collect_events SET kind = 'subscription_updated'
          WHERE kind = 'source_updated'",
        [],
    )?;
    conn.execute(
        "UPDATE collect_events
            SET detail = replace(detail, 'source=', 'subscription=')
          WHERE detail LIKE '%source=%'",
        [],
    )?;
    conn.execute(
        "UPDATE collect_events
            SET detail = replace(detail, 'code=unexpected_source',
                                 'code=unexpected_subscription')
          WHERE detail LIKE '%unexpected_source%'",
        [],
    )?;
    Ok(())
}

fn table_exists(conn: &Connection, table: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master
                        WHERE type = 'table' AND name = ?1)",
        [table],
        |row| row.get(0),
    )?)
}

fn column_exists(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
        params![table, column],
        |row| row.get(0),
    )?)
}

fn index_exists(conn: &Connection, index: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master
                        WHERE type = 'index' AND name = ?1)",
        [index],
        |row| row.get(0),
    )?)
}

fn read_user_version(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("PRAGMA user_version", [], |row| row.get(0))?)
}

fn setting_value(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            params![key],
            |row| row.get(0),
        )
        .optional()?)
}

fn normalized_host(value: &str) -> &str {
    value.trim().trim_end_matches('/')
}

/// Return true when the stored approvals belong to the current NewAPI host.
///
/// Approvals without a host binding are legacy rows. They stay valid until the
/// next host change, which binds them to the old host.
fn approvals_match_current_host(conn: &Connection) -> Result<bool> {
    let current = setting_value(conn, SETTING_NEWAPI_HOST)?.unwrap_or_default();
    let Some(approved) = setting_value(conn, SETTING_NEWAPI_APPROVED_HOST)? else {
        return Ok(true);
    };
    Ok(normalized_host(&approved) == normalized_host(&current))
}

/// Read the plan inputs on an existing connection.
///
/// `Db::plan_snapshot` calls this helper under one lock. A transaction can
/// also call it through its `Connection` deref without taking the lock again.
fn plan_snapshot_conn(conn: &Connection) -> Result<PlanSnapshot> {
    let mut key_stmt = conn.prepare(
        "SELECT * FROM api_keys WHERE status = 'active'
         ORDER BY reported_at_ms DESC, id DESC",
    )?;
    let keys = key_stmt
        .query_map([], map_key)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut rule_stmt =
        conn.prepare("SELECT * FROM channel_rules ORDER BY subscription, model, channel_id")?;
    let rules = rule_stmt
        .query_map([], map_rule)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let approvals = if approvals_match_current_host(conn)? {
        let mut approval_stmt =
            conn.prepare("SELECT * FROM channel_approvals ORDER BY channel_id")?;
        approval_stmt
            .query_map([], map_approval)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        Vec::new()
    };

    Ok(PlanSnapshot {
        keys,
        rules,
        approvals,
    })
}

fn count_where(conn: &Connection, table: &str, clause: &str) -> Result<i64> {
    Ok(conn.query_row(
        &format!("SELECT COUNT(*) FROM {table} WHERE {clause}"),
        [],
        |row| row.get(0),
    )?)
}

fn harden_database_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for candidate in [
            path.to_path_buf(),
            PathBuf::from(format!("{}-wal", path.display())),
            PathBuf::from(format!("{}-shm", path.display())),
        ] {
            match std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o600)) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    tracing::warn!(path = %candidate.display(), %error, "cannot restrict database file permissions");
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn escape_like(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' | '%' | '_' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn map_key(row: &rusqlite::Row<'_>) -> rusqlite::Result<ApiKey> {
    let status: String = row.get("status")?;
    let model: String = row.get("model")?;
    let stored_models: Option<String> = row.get("models")?;
    let models = decode_models(stored_models.as_deref(), &model);
    Ok(ApiKey {
        id: row.get("id")?,
        subscription: row.get("subscription")?,
        model,
        models,
        key: row.get("key")?,
        status: KeyStatus::parse(&status).unwrap_or(KeyStatus::Invalidated),
        reported_at_ms: row.get("reported_at_ms")?,
        invalidated_at_ms: row.get("invalidated_at_ms")?,
        replaced_by_id: row.get("replaced_by_id")?,
    })
}

fn decode_models(stored: Option<&str>, model: &str) -> Vec<String> {
    let Some(stored) = stored else {
        return vec![model.to_string()];
    };
    let Ok(models) = serde_json::from_str::<Vec<String>>(stored) else {
        return vec![model.to_string()];
    };
    if models.is_empty() {
        // A record-only key has no models. The empty primary model tells the
        // two cases apart: a legacy row keeps its primary model.
        return if model.is_empty() {
            Vec::new()
        } else {
            vec![model.to_string()]
        };
    }
    if models.iter().any(|value| value == model) {
        models
    } else {
        vec![model.to_string()]
    }
}

fn key_filter_clause(filter: &KeyFilter) -> (String, Vec<rusqlite::types::Value>) {
    let mut clauses = vec!["1 = 1".to_string()];
    let mut values: Vec<rusqlite::types::Value> = Vec::new();

    if let Some(status) = filter.status {
        clauses.push("status = ?".to_string());
        values.push(rusqlite::types::Value::Text(status.as_str().to_string()));
    }
    if let Some(query) = filter
        .query
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
    {
        let pattern = format!("%{}%", escape_like(query));
        clauses.push(
            "(subscription LIKE ? ESCAPE '\\' OR key LIKE ? ESCAPE '\\' OR model LIKE ? ESCAPE '\\'
              OR (models IS NOT NULL AND CASE WHEN json_valid(models)
                  THEN json_type(models) = 'array' AND EXISTS (
                      SELECT 1 FROM json_each(api_keys.models)
                       WHERE json_each.value LIKE ? ESCAPE '\\'
                  )
                  ELSE 0 END))"
                .to_string(),
        );
        for _ in 0..4 {
            values.push(rusqlite::types::Value::Text(pattern.clone()));
        }
    }
    (clauses.join(" AND "), values)
}

fn same_model_set(left: &[String], right: &[String]) -> bool {
    left.len() == right.len() && left.iter().all(|value| right.contains(value))
}

fn map_rule(row: &rusqlite::Row<'_>) -> rusqlite::Result<ChannelRule> {
    let enabled: i64 = row.get("enabled")?;
    let key_mode: String = row.get("key_mode")?;
    Ok(ChannelRule {
        id: row.get("id")?,
        subscription: row.get("subscription")?,
        model: row.get("model")?,
        channel_id: row.get("channel_id")?,
        enabled: enabled != 0,
        key_mode: KeyMode::parse(&key_mode).unwrap_or(KeyMode::Replace),
        created_at_ms: row.get("created_at_ms")?,
        updated_at_ms: row.get("updated_at_ms")?,
    })
}

fn map_run(row: &rusqlite::Row<'_>) -> rusqlite::Result<PushRun> {
    let trigger: String = row.get("trigger")?;
    let status: String = row.get("status")?;
    Ok(PushRun {
        id: row.get("id")?,
        trigger: Trigger::parse(&trigger).unwrap_or(Trigger::Manual),
        schedule: row.get("schedule")?,
        started_at_ms: row.get("started_at_ms")?,
        finished_at_ms: row.get("finished_at_ms")?,
        status: RunStatus::parse(&status).unwrap_or(RunStatus::Failed),
        channels_total: row.get("channels_total")?,
        channels_ok: row.get("channels_ok")?,
        channels_failed: row.get("channels_failed")?,
        keys_pushed: row.get("keys_pushed")?,
        error: row.get("error")?,
    })
}

fn map_attempt(row: &rusqlite::Row<'_>) -> rusqlite::Result<PushAttempt> {
    let success: i64 = row.get("success")?;
    let enable_all_attempted: i64 = row.get("enable_all_attempted")?;
    let enable_all_success: Option<i64> = row.get("enable_all_success")?;
    Ok(PushAttempt {
        id: row.get("id")?,
        run_id: row.get("run_id")?,
        channel_id: row.get("channel_id")?,
        key_count: row.get("key_count")?,
        attempts: row.get("attempts")?,
        http_status: row.get("http_status")?,
        success: success != 0,
        response: row.get("response")?,
        error: row.get("error")?,
        enable_all_attempted: enable_all_attempted != 0,
        enable_all_success: enable_all_success.map(|value| value != 0),
        enable_all_http_status: row.get("enable_all_http_status")?,
        enable_all_count: row.get("enable_all_count")?,
        enable_all_attempts: row.get("enable_all_attempts")?,
        enable_all_error: row.get("enable_all_error")?,
        duration_ms: row.get("duration_ms")?,
        created_at_ms: row.get("created_at_ms")?,
    })
}

fn map_approval(row: &rusqlite::Row<'_>) -> rusqlite::Result<ChannelApproval> {
    let approved_key_mode: String = row.get("approved_key_mode")?;
    let enable_all_after_push: i64 = row.get("enable_all_after_push")?;
    let enable_all_key_mode: String = row.get("enable_all_key_mode")?;
    Ok(ChannelApproval {
        channel_id: row.get("channel_id")?,
        approved_at_ms: row.get("approved_at_ms")?,
        approved_key_mode: KeyMode::parse(&approved_key_mode).unwrap_or(KeyMode::Replace),
        enable_all_after_push: enable_all_after_push != 0,
        enable_all_key_mode: KeyMode::parse(&enable_all_key_mode).unwrap_or(KeyMode::Replace),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validation::NormalizedIngest;
    use std::path::PathBuf;

    fn db() -> Db {
        Db::in_memory().unwrap()
    }

    fn input(key: &str, subscription: &str, model: &str) -> NormalizedIngest {
        NormalizedIngest {
            key: key.to_string(),
            subscription: subscription.to_string(),
            models: vec![model.to_string()],
        }
    }

    fn input_models(key: &str, subscription: &str, models: &[&str]) -> NormalizedIngest {
        NormalizedIngest {
            key: key.to_string(),
            subscription: subscription.to_string(),
            models: models.iter().map(|model| model.to_string()).collect(),
        }
    }

    fn rule(subscription: &str, model: &str, channel_id: i64) -> RuleInput {
        RuleInput {
            subscription: subscription.to_string(),
            model: model.to_string(),
            channel_id,
            enabled: true,
            key_mode: KeyMode::Replace,
        }
    }

    #[test]
    fn first_report_is_active() {
        let db = db();
        let out = db.ingest_key(input("sk-a", "src", "m1"), 1_000).unwrap();
        assert!(!out.refreshed);
        assert!(out.replaced.is_none());
        assert_eq!(out.record.status, KeyStatus::Active);
        assert_eq!(out.record.reported_at_ms, 1_000);
        assert_eq!(db.count_active_keys().unwrap(), 1);
        assert_eq!(db.count_invalidated_keys().unwrap(), 0);
    }

    #[test]
    fn newer_key_for_same_subscription_invalidates_old_key() {
        let db = db();
        let first = db.ingest_key(input("sk-a", "src", "m1"), 1_000).unwrap();
        let second = db.ingest_key(input("sk-b", "src", "m1"), 2_000).unwrap();

        let replaced = second.replaced.expect("old key must be replaced");
        assert_eq!(replaced.id, first.record.id);
        assert_eq!(second.record.status, KeyStatus::Active);

        let old = db.get_key(first.record.id).unwrap().unwrap();
        assert_eq!(old.status, KeyStatus::Invalidated);
        assert_eq!(old.invalidated_at_ms, Some(2_000));
        assert_eq!(old.replaced_by_id, Some(second.record.id));

        assert_eq!(db.count_active_keys().unwrap(), 1);
        assert_eq!(db.count_invalidated_keys().unwrap(), 1);
        assert_eq!(db.count_active_subscriptions().unwrap(), 1);
    }

    #[test]
    fn same_key_same_subscription_refreshes_without_invalidating() {
        let db = db();
        let first = db.ingest_key(input("sk-a", "src", "m1"), 1_000).unwrap();
        let second = db.ingest_key(input("sk-a", "src", "m2"), 2_000).unwrap();

        assert!(second.refreshed);
        assert!(second.replaced.is_none());
        assert_eq!(second.record.id, first.record.id);
        assert_eq!(second.record.reported_at_ms, 2_000);
        assert_eq!(second.record.model, "m2");
        assert_eq!(second.record.models, vec!["m2"]);
        assert_eq!(second.model_changed.as_deref(), Some("m1"));
        assert_eq!(
            second.models_changed.as_deref(),
            Some(&["m1".to_string()][..])
        );
        assert_eq!(db.count_active_keys().unwrap(), 1);
        assert_eq!(db.count_invalidated_keys().unwrap(), 0);

        let json = serde_json::to_value(&second).unwrap();
        assert!(json.pointer("/record/key").is_none());
        assert!(json["replaced"].is_null());
    }

    #[test]
    fn multi_model_reports_store_both_columns_and_search_all_models() {
        let db = db();
        let out = db
            .ingest_key(
                input_models("sk-a", "src", &["gpt-4o", "gpt-4o-mini"]),
                1_000,
            )
            .unwrap();
        assert_eq!(out.record.model, "gpt-4o");
        assert_eq!(out.record.models, vec!["gpt-4o", "gpt-4o-mini"]);

        let (items, total) = db
            .list_keys(&KeyFilter {
                status: None,
                query: Some("gpt-4o-mini".into()),
                limit: 10,
                offset: 0,
            })
            .unwrap();
        assert_eq!(total, 1);
        assert_eq!(items[0].id, out.record.id);
        assert_eq!(items[0].models, vec!["gpt-4o", "gpt-4o-mini"]);
    }

    #[test]
    fn same_key_model_set_change_reports_the_old_list() {
        let db = db();
        db.ingest_key(input_models("sk-a", "src", &["m1", "m2"]), 1_000)
            .unwrap();
        let same = db
            .ingest_key(input_models("sk-a", "src", &["m2", "m1"]), 2_000)
            .unwrap();
        assert!(same.models_changed.is_none());
        assert!(same.model_changed.is_none());

        let changed = db
            .ingest_key(input_models("sk-a", "src", &["m2", "m3"]), 3_000)
            .unwrap();
        assert_eq!(changed.record.model, "m2");
        assert_eq!(changed.record.models, vec!["m2", "m3"]);
        assert_eq!(changed.model_changed.as_deref(), Some("m1"));
        assert_eq!(
            changed.models_changed.as_deref(),
            Some(&["m1".to_string(), "m2".to_string()][..])
        );
    }

    #[test]
    fn v1_database_is_migrated_and_models_are_backfilled() {
        let dir = tempfile::tempdir().unwrap();
        let path: PathBuf = dir.path().join("legacy.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(SCHEMA_V1).unwrap();
            conn.pragma_update(None, "user_version", 1).unwrap();
            conn.execute(
                "INSERT INTO api_keys (subscription, model, key, status, reported_at_ms)
                 VALUES ('legacy', 'old-model', 'sk-old', 'active', 1000)",
                [],
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        let keys = db.active_keys().unwrap();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].model, "old-model");
        assert_eq!(keys[0].models, vec!["old-model"]);
        let version: i64 = db
            .lock()
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
    }

    #[test]
    fn migrates_v1_to_v3_and_adds_key_mode_columns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v1.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(SCHEMA_V1).unwrap();
            conn.pragma_update(None, "user_version", 1).unwrap();
            conn.execute(
                "INSERT INTO channel_rules
                    (subscription, model, channel_id, enabled, created_at_ms, updated_at_ms)
                 VALUES ('legacy', 'm1', 2, 1, 1000, 1000)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO channel_approvals (channel_id, approved_at_ms) VALUES (2, 1000)",
                [],
            )
            .unwrap();
        }

        let db = Db::open(&path).unwrap();
        let version: i64 = db
            .lock()
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);

        let rule_mode: String = db
            .lock()
            .query_row("SELECT key_mode FROM channel_rules", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rule_mode, "replace");
        let approval_mode: String = db
            .lock()
            .query_row(
                "SELECT approved_key_mode FROM channel_approvals",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(approval_mode, "replace");

        let rule = db.list_rules(false).unwrap().remove(0);
        assert_eq!(rule.key_mode, KeyMode::Replace);
        let approval = db.approved_channels().unwrap().remove(0);
        assert_eq!(approval.approved_key_mode, KeyMode::Replace);
    }

    #[test]
    fn migrates_v2_to_v3_and_preserves_approvals() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v2.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(SCHEMA_V1).unwrap();
            conn.execute_batch(SCHEMA_V2).unwrap();
            conn.pragma_update(None, "user_version", 2).unwrap();
            conn.execute(
                "INSERT INTO channel_rules
                    (subscription, model, channel_id, enabled, created_at_ms, updated_at_ms)
                 VALUES ('legacy', 'm1', 7, 1, 1000, 1000)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO channel_approvals (channel_id, approved_at_ms) VALUES (7, 1500)",
                [],
            )
            .unwrap();
        }

        let db = Db::open(&path).unwrap();
        let version: i64 = db
            .lock()
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);

        let approvals = db.approved_channels().unwrap();
        assert_eq!(approvals.len(), 1);
        assert_eq!(approvals[0].channel_id, 7);
        assert_eq!(approvals[0].approved_at_ms, 1_500);
        assert_eq!(approvals[0].approved_key_mode, KeyMode::Replace);

        let rules = db.list_rules(false).unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].key_mode, KeyMode::Replace);
    }

    #[test]
    fn v3_failure_leaves_version_at_2() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broken.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(SCHEMA_V1).unwrap();
            conn.execute_batch(SCHEMA_V2).unwrap();
            conn.pragma_update(None, "user_version", 2).unwrap();
            // The first V3 ALTER succeeds and the second conflicts, so the
            // whole V3 transaction must roll back.
            conn.execute(
                "ALTER TABLE channel_approvals ADD COLUMN approved_key_mode TEXT",
                [],
            )
            .unwrap();
        }

        let error = Db::open(&path).unwrap_err();
        assert!(
            error.to_string().contains("duplicate column name"),
            "{error}"
        );

        let conn = rusqlite::Connection::open(&path).unwrap();
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, 2);
        let key_mode_columns: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('channel_rules') WHERE name = 'key_mode'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(key_mode_columns, 0);
    }

    #[test]
    fn migrates_v5_source_names_to_subscription_names() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE api_keys (
                id INTEGER PRIMARY KEY, source TEXT NOT NULL,
                model TEXT NOT NULL, models TEXT, key TEXT NOT NULL,
                status TEXT NOT NULL, reported_at_ms INTEGER NOT NULL
            );
            CREATE UNIQUE INDEX ux_api_keys_active_source
                ON api_keys(source) WHERE status = 'active';
            CREATE TABLE channel_rules (
                id INTEGER PRIMARY KEY, source TEXT NOT NULL,
                model TEXT NOT NULL, channel_id INTEGER NOT NULL,
                enabled INTEGER NOT NULL, created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL
            );
            CREATE TABLE collect_clients (id INTEGER PRIMARY KEY, slug TEXT);
            INSERT INTO collect_clients VALUES (1, 'cli');
            INSERT INTO collect_clients VALUES (2, 'cli2');
            CREATE TABLE collect_sources (
                id INTEGER PRIMARY KEY, client_id INTEGER NOT NULL,
                source_key TEXT NOT NULL, kind TEXT NOT NULL,
                ingest_source TEXT NOT NULL, models TEXT, reported_models TEXT,
                enabled INTEGER NOT NULL, available INTEGER NOT NULL,
                last_seen_ms INTEGER, created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL,
                UNIQUE (client_id, source_key), UNIQUE (ingest_source)
            );
            CREATE INDEX ix_collect_sources_client
                ON collect_sources(client_id, enabled);
            CREATE TABLE collect_batches (
                id INTEGER PRIMARY KEY, source_timeout_ms INTEGER NOT NULL
            );
            CREATE TABLE collect_jobs (
                id INTEGER PRIMARY KEY, requested_sources TEXT NOT NULL
            );
            CREATE TABLE collect_job_items (
                id INTEGER PRIMARY KEY, job_id INTEGER NOT NULL,
                source_key TEXT NOT NULL, ingest_source TEXT,
                status TEXT NOT NULL, key_fingerprint TEXT, api_key_id INTEGER,
                replaced_api_key_id INTEGER, models TEXT, error_code TEXT,
                error TEXT, duration_ms INTEGER, created_at_ms INTEGER NOT NULL
            );
            CREATE TABLE collect_batch_schedules (
                id INTEGER PRIMARY KEY, client_ids TEXT, source_keys TEXT,
                source_timeout_ms INTEGER NOT NULL
            );
            CREATE TABLE collect_events (
                id INTEGER PRIMARY KEY, kind TEXT NOT NULL, detail TEXT NOT NULL
            );
            CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE channel_approvals (
                channel_id INTEGER PRIMARY KEY,
                approved_at_ms INTEGER NOT NULL,
                approved_key_mode TEXT NOT NULL DEFAULT 'replace'
            );
            CREATE TABLE push_attempts (
                id INTEGER PRIMARY KEY,
                run_id INTEGER NOT NULL,
                channel_id INTEGER NOT NULL,
                key_count INTEGER NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 1,
                http_status INTEGER,
                success INTEGER NOT NULL,
                response TEXT,
                error TEXT,
                duration_ms INTEGER NOT NULL,
                created_at_ms INTEGER NOT NULL
            );

            INSERT INTO api_keys VALUES
                (1, 'legacy', 'm', '["m"]', 'sk', 'active', 1);
            INSERT INTO channel_rules VALUES (1, 'legacy', 'm', 2, 1, 1, 1);
            INSERT INTO collect_sources VALUES
                (1, 1, 'a', 'unknown', 'cli/a', '["m"]', NULL, 1, 1, NULL, 1, 1);
            INSERT INTO collect_batches VALUES (1, 5000);
            INSERT INTO collect_jobs VALUES
                (1, '[{"source_key":"a","ingest_source":"cli/a","models":["m"],"timeout_ms":5000}]');
            INSERT INTO collect_job_items VALUES
                (1, 1, 'a', 'cli/a', 'success', NULL, NULL, NULL, '["m"]', NULL, NULL, NULL, 1);
            INSERT INTO collect_batch_schedules VALUES (1, '[1]', '["a"]', 5000);
            INSERT INTO collect_batch_schedules VALUES (2, '[1,2]', '["a","b"]', 5000);
            INSERT INTO collect_events VALUES
                (1, 'source_updated', 'client=1 source=a');
            INSERT INTO settings VALUES ('collect_source_timeout_ms', '5000');
            INSERT INTO settings VALUES ('collect_max_sources_per_job', '8');
            PRAGMA user_version = 5;
            "#,
        )
        .unwrap();

        migrate(&mut conn).unwrap();

        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        assert!(column_exists(&conn, "api_keys", "subscription").unwrap());
        assert!(column_exists(&conn, "channel_rules", "subscription").unwrap());
        assert!(table_exists(&conn, "collect_subscriptions").unwrap());
        assert!(column_exists(&conn, "collect_subscriptions", "name").unwrap());
        assert!(!column_exists(&conn, "collect_subscriptions", "subscription_key").unwrap());
        assert!(!column_exists(&conn, "collect_subscriptions", "ingest_subscription").unwrap());
        assert!(column_exists(&conn, "collect_batches", "subscription_timeout_ms").unwrap());
        assert!(column_exists(&conn, "collect_jobs", "requested_subscriptions").unwrap());
        assert!(column_exists(&conn, "collect_job_items", "name").unwrap());
        assert!(!column_exists(&conn, "collect_job_items", "subscription_key").unwrap());
        assert!(column_exists(&conn, "collect_batch_schedules", "subscription_names").unwrap());
        assert!(!column_exists(&conn, "collect_batch_schedules", "subscription_keys").unwrap());
        let scheduled_names: String = conn
            .query_row(
                "SELECT subscription_names FROM collect_batch_schedules WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(scheduled_names, "[\"cli/a\"]");
        let shared_names: String = conn
            .query_row(
                "SELECT subscription_names FROM collect_batch_schedules WHERE id = 2",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(shared_names, "[\"cli/a\",\"cli/b\",\"cli2/a\",\"cli2/b\"]");

        let key_source: String = conn
            .query_row("SELECT subscription FROM api_keys", [], |row| row.get(0))
            .unwrap();
        assert_eq!(key_source, "legacy");
        let rule_source: String = conn
            .query_row("SELECT subscription FROM channel_rules", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(rule_source, "legacy");
        let name: String = conn
            .query_row("SELECT name FROM collect_subscriptions", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(name, "cli/a");
        let requested: String = conn
            .query_row(
                "SELECT requested_subscriptions FROM collect_jobs",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(requested.contains("\"name\""));
        assert!(requested.contains("cli/a"));
        assert!(!requested.contains("\"subscription_key\""));
        assert!(!requested.contains("\"ingest_subscription\""));
        let event: (String, String) = conn
            .query_row("SELECT kind, detail FROM collect_events", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(event.0, "subscription_updated");
        assert_eq!(event.1, "client=1 subscription=a");
        let timeout_setting: String = conn
            .query_row(
                "SELECT value FROM settings
                  WHERE key = 'collect_subscription_timeout_ms'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(timeout_setting, "5000");
        let max_setting: String = conn
            .query_row(
                "SELECT value FROM settings
                  WHERE key = 'collect_max_subscriptions_per_job'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(max_setting, "8");
        assert!(index_exists(&conn, "ux_api_keys_active_subscription").unwrap());
        assert!(index_exists(&conn, "ix_collect_subscriptions_client").unwrap());
        assert!(!index_exists(&conn, "ux_api_keys_active_source").unwrap());
        assert!(!index_exists(&conn, "ix_collect_sources_client").unwrap());
    }

    #[test]
    fn migrates_v3_to_current_and_preserves_keys() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA_V1).unwrap();
        conn.execute_batch(SCHEMA_V2).unwrap();
        conn.execute_batch(SCHEMA_V3).unwrap();
        conn.pragma_update(None, "user_version", 3).unwrap();
        conn.execute(
            "INSERT INTO api_keys (subscription, model, models, key, status, reported_at_ms)
             VALUES ('s','m','[\"m\"]','k','active',1)",
            [],
        )
        .unwrap();
        migrate(&mut conn).unwrap();
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let schedule_column: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('collect_batches')
                  WHERE name = 'schedule_id'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(schedule_column, 1);
        let count: i64 = conn
            .query_row("SELECT count(*) FROM api_keys", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
        for table in [
            "collect_clients",
            "collect_subscriptions",
            "collect_batches",
            "collect_jobs",
            "collect_job_items",
            "collect_events",
            "collect_schedules",
            "collect_batch_schedules",
        ] {
            let n: i64 = conn
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "missing table {table}");
        }
        for (table, column) in [
            ("collect_batches", "subscription_timeout_ms"),
            ("collect_batches", "budget_ms"),
            ("collect_batches", "job_deadline_secs"),
            ("collect_jobs", "budget_ms"),
        ] {
            let n: i64 = conn
                .query_row(
                    "SELECT count(*) FROM pragma_table_info(?1) WHERE name = ?2",
                    [table, column],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "missing column {table}.{column}");
        }
    }

    #[test]
    fn v4_failure_leaves_version_at_3() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA_V1).unwrap();
        conn.execute_batch(SCHEMA_V2).unwrap();
        conn.execute_batch(SCHEMA_V3).unwrap();
        conn.pragma_update(None, "user_version", 3).unwrap();
        // The first V4 statement conflicts, so the V4 transaction must roll back.
        conn.execute_batch("CREATE TABLE collect_clients (id INTEGER);")
            .unwrap();

        let error = migrate(&mut conn).unwrap_err();
        assert!(error.to_string().contains("already exists"), "{error}");

        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, 3);
        let created: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master
                  WHERE type='table' AND name='collect_events'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(created, 0);
    }

    #[test]
    fn repaired_models_do_not_drop_legacy_primary_model() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(SCHEMA_V1).unwrap();
            conn.pragma_update(None, "user_version", 1).unwrap();
            conn.execute(
                "INSERT INTO api_keys (subscription, model, key, status, reported_at_ms)
                 VALUES ('legacy', 'primary', 'sk-old', 'active', 1000)",
                [],
            )
            .unwrap();
        }
        {
            let db = Db::open(&path).unwrap();
            db.lock()
                .execute(
                    "UPDATE api_keys SET models = '[\"other\"]' WHERE subscription = 'legacy'",
                    [],
                )
                .unwrap();
        }
        let db = Db::open(&path).unwrap();
        let key = db.active_keys().unwrap().remove(0);
        assert_eq!(key.model, "primary");
        assert_eq!(key.models, vec!["primary"]);
    }

    #[test]
    fn invalid_models_json_is_repaired_without_failing_startup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy.db");
        {
            let db = Db::open(&path).unwrap();
            db.ingest_key(input("sk-a", "src", "primary"), 1_000)
                .unwrap();
            db.lock()
                .execute("UPDATE api_keys SET models = 'not-json'", [])
                .unwrap();
        }
        let db = Db::open(&path).unwrap();
        let key = db.active_keys().unwrap().remove(0);
        assert_eq!(key.models, vec!["primary"]);
    }

    #[test]
    fn record_only_keys_keep_an_empty_model_list() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("record-only.db");
        {
            let db = Db::open(&path).unwrap();
            db.ingest_key(input_models("sk-new", "cli_a/new", &[]), 1_000)
                .unwrap();
        }

        // The startup repair must not turn the empty list into [""].
        let db = Db::open(&path).unwrap();
        let key = db.active_keys().unwrap().remove(0);
        assert_eq!(key.key, "sk-new");
        assert!(key.models.is_empty());
        assert_eq!(key.model, "");
    }

    #[test]
    fn update_newapi_settings_is_atomic_and_scopes_approvals() {
        let db = db();
        db.approve_channels(&[2, 3], KeyMode::Replace, 1_000)
            .unwrap();
        assert_eq!(
            db.update_newapi_settings(Some("https://new.example"), Some("token-new"), false, true,)
                .unwrap(),
            2
        );
        assert_eq!(
            db.get_setting(SETTING_NEWAPI_HOST).unwrap().as_deref(),
            Some("https://new.example")
        );
        assert_eq!(
            db.get_setting(SETTING_NEWAPI_TOKEN).unwrap().as_deref(),
            Some("token-new")
        );
        assert!(db.approved_channel_ids().unwrap().is_empty());

        db.update_newapi_settings(None, None, true, false).unwrap();
        assert!(db.get_setting(SETTING_NEWAPI_TOKEN).unwrap().is_none());
    }

    #[test]
    fn host_round_trip_restores_approvals() {
        let db = db();
        db.set_setting(SETTING_NEWAPI_HOST, "https://a.example")
            .unwrap();
        db.approve_channels(&[2], KeyMode::Replace, 1_000).unwrap();
        db.set_setting(SETTING_NEWAPI_APPROVED_HOST, "https://a.example")
            .unwrap();

        db.update_newapi_settings(Some("https://b.example"), None, false, true)
            .unwrap();
        assert!(db.approved_channel_ids().unwrap().is_empty());

        db.update_newapi_settings(Some("https://a.example"), None, false, true)
            .unwrap();
        assert_eq!(db.approved_channel_ids().unwrap().len(), 1);
    }

    #[test]
    fn replacement_response_contains_no_key_material() {
        let db = db();
        db.ingest_key(input("sk-old", "src", "m1"), 1_000).unwrap();
        let outcome = db.ingest_key(input("sk-new", "src", "m1"), 2_000).unwrap();
        let replaced = outcome.replaced.as_ref().expect("old key metadata");
        assert_eq!(replaced.id, 1);
        assert!(replaced.status == KeyStatus::Invalidated);
        let json = serde_json::to_string(&outcome).unwrap();
        assert!(!json.contains("sk-old"));
        assert!(!json.contains("sk-new"));
    }

    #[test]
    fn same_key_from_different_subscriptions_stays_active_twice() {
        let db = db();
        db.ingest_key(input("sk-a", "src-1", "m1"), 1_000).unwrap();
        db.ingest_key(input("sk-a", "src-2", "m1"), 2_000).unwrap();
        assert_eq!(db.count_active_keys().unwrap(), 2);
        assert_eq!(db.count_active_subscriptions().unwrap(), 2);
    }

    #[test]
    fn manual_invalidation_allows_a_new_report() {
        let db = db();
        let first = db.ingest_key(input("sk-a", "src", "m1"), 1_000).unwrap();
        assert!(db.invalidate_key(first.record.id, 1_500).unwrap());
        assert!(!db.invalidate_key(first.record.id, 1_600).unwrap());
        assert_eq!(db.count_active_keys().unwrap(), 0);

        let second = db.ingest_key(input("sk-b", "src", "m1"), 2_000).unwrap();
        assert!(second.replaced.is_none());
        assert_eq!(db.count_active_keys().unwrap(), 1);
        assert_eq!(db.count_invalidated_keys().unwrap(), 1);
    }

    #[test]
    fn update_key_changes_only_the_value() {
        let db = db();
        let created = db.ingest_key(input("sk-old", "src", "m1"), 1_000).unwrap();
        let updated = db.update_key(created.record.id, "sk-new").unwrap().unwrap();
        assert_eq!(updated.id, created.record.id);
        assert_eq!(updated.subscription, "src");
        assert_eq!(updated.model, "m1");
        assert_eq!(updated.models, vec!["m1".to_string()]);
        assert_eq!(updated.status, KeyStatus::Active);
        assert_eq!(updated.reported_at_ms, 1_000);
        assert_eq!(updated.invalidated_at_ms, None);
        assert_eq!(updated.replaced_by_id, None);
        assert_eq!(updated.key, "sk-new");
        assert_eq!(
            db.get_key(created.record.id).unwrap().unwrap().key,
            "sk-new"
        );
    }

    #[test]
    fn update_key_rejects_invalidated_records() {
        let db = db();
        let created = db.ingest_key(input("sk-old", "src", "m1"), 1_000).unwrap();
        db.invalidate_key(created.record.id, 1_500).unwrap();
        assert!(
            db.update_key(created.record.id, "sk-new")
                .unwrap()
                .is_none()
        );
        let old = db.get_key(created.record.id).unwrap().unwrap();
        assert_eq!(old.key, "sk-old");
        assert_eq!(old.status, KeyStatus::Invalidated);
    }

    #[test]
    fn update_key_returns_none_for_missing_id() {
        let db = db();
        assert!(db.update_key(9_999, "sk-x").unwrap().is_none());
    }

    #[test]
    fn key_list_supports_status_search_and_pagination() {
        let db = db();
        db.ingest_key(input("sk-alpha", "repo-alpha", "gpt-4o"), 1_000)
            .unwrap();
        let beta = db
            .ingest_key(input("sk-beta", "repo-beta", "claude-sonnet"), 2_000)
            .unwrap();
        db.ingest_key(input("sk-gamma", "repo-gamma", "claude-opus"), 3_000)
            .unwrap();
        db.invalidate_key(beta.record.id, 2_500).unwrap();

        let active = db
            .list_keys(&KeyFilter {
                status: Some(KeyStatus::Active),
                limit: 10,
                offset: 0,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(active.1, 2);
        assert_eq!(active.0.len(), 2);

        let found = db
            .list_keys(&KeyFilter {
                query: Some("beta".into()),
                limit: 10,
                offset: 0,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(found.1, 1);
        assert_eq!(found.0[0].subscription, "repo-beta");

        let page = db
            .list_keys(&KeyFilter {
                limit: 1,
                offset: 1,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(page.1, 3);
        assert_eq!(page.0.len(), 1);
        assert_eq!(page.0[0].reported_at_ms, 2_000);
    }

    #[test]
    fn rules_crud_and_counts() {
        let db = db();
        let created = db.create_rule(rule("repo", "*", 3), 1_000).unwrap();
        assert_eq!(created.subscription, "repo");
        assert_eq!(created.model, "*");
        assert!(created.enabled);
        assert_eq!(created.key_mode, KeyMode::Replace);

        assert_eq!(db.count_rules().unwrap(), 1);
        assert_eq!(db.count_enabled_rules().unwrap(), 1);

        let mut update = rule("repo", "m1", 4);
        update.enabled = false;
        update.key_mode = KeyMode::Append;
        let updated = db.update_rule(created.id, update, 2_000).unwrap().unwrap();
        assert_eq!(updated.channel_id, 4);
        assert!(!updated.enabled);
        assert_eq!(updated.key_mode, KeyMode::Append);
        assert_eq!(db.count_enabled_rules().unwrap(), 0);

        let listed = db.list_rules(false).unwrap();
        assert_eq!(listed.len(), 1);
        assert!(db.list_rules(true).unwrap().is_empty());

        assert!(db.delete_rule(created.id).unwrap());
        assert!(!db.delete_rule(created.id).unwrap());
        assert_eq!(db.count_rules().unwrap(), 0);
    }

    #[test]
    fn duplicate_rule_is_rejected() {
        let db = db();
        db.create_rule(rule("repo", "m1", 2), 1_000).unwrap();
        assert!(db.create_rule(rule("repo", "m1", 2), 2_000).is_err());
    }

    #[test]
    fn batch_rules_create_and_skip_existing() {
        let db = db();
        let batch = |models: Vec<String>| RuleBatchInput {
            subscription: "repo".into(),
            models,
            channel_id: 2,
            enabled: true,
            key_mode: KeyMode::Append,
        };

        let outcome = db
            .create_rules(batch(vec!["m1".into(), "m2".into()]), 1_000)
            .unwrap();
        assert_eq!(outcome.items.len(), 2);
        assert_eq!(outcome.items[0].model, "m1");
        assert!(outcome.items[0].enabled);
        assert_eq!(outcome.items[0].key_mode, KeyMode::Append);
        assert_eq!(outcome.items[1].model, "m2");
        assert!(outcome.items[1].enabled);
        assert_eq!(outcome.items[1].key_mode, KeyMode::Append);
        assert!(outcome.skipped_models.is_empty());
        assert_eq!(db.count_rules().unwrap(), 2);

        let skipped_id = outcome.items[0].id;
        let outcome = db
            .create_rules(batch(vec!["m1".into(), "m3".into()]), 2_000)
            .unwrap();
        assert_eq!(outcome.items.len(), 1);
        assert_eq!(outcome.items[0].model, "m3");
        assert_eq!(outcome.skipped_models, vec!["m1"]);
        assert_eq!(db.count_rules().unwrap(), 3);

        let unchanged = db.get_rule(skipped_id).unwrap().unwrap();
        assert_eq!(unchanged.model, "m1");
        assert!(unchanged.enabled);
        assert_eq!(unchanged.key_mode, KeyMode::Append);
        assert_eq!(unchanged.updated_at_ms, 1_000);
    }

    #[test]
    fn batch_rules_update_moves_first_model_and_creates_rest() {
        let db = db();
        let created = db
            .create_rules(
                RuleBatchInput {
                    subscription: "repo".into(),
                    models: vec!["m1".into()],
                    channel_id: 2,
                    enabled: true,
                    key_mode: KeyMode::Replace,
                },
                1_000,
            )
            .unwrap();
        let id = created.items[0].id;
        db.create_rule(rule("repo", "m2", 2), 1_100).unwrap();

        let outcome = db
            .update_rules(
                id,
                RuleBatchInput {
                    subscription: "repo".into(),
                    models: vec!["m3".into(), "m1".into(), "m2".into()],
                    channel_id: 2,
                    enabled: false,
                    key_mode: KeyMode::Append,
                },
                2_000,
            )
            .unwrap()
            .unwrap();

        let updated = outcome.updated.unwrap();
        assert_eq!(updated.id, id);
        assert_eq!(updated.model, "m3");
        assert!(!updated.enabled);
        assert_eq!(updated.key_mode, KeyMode::Append);
        assert_eq!(outcome.created.len(), 1);
        assert_eq!(outcome.created[0].model, "m1");
        assert_eq!(outcome.skipped_models, vec!["m2"]);
        assert_eq!(db.count_rules().unwrap(), 3);

        let m1 = db
            .list_rules(false)
            .unwrap()
            .into_iter()
            .find(|rule| rule.model == "m1")
            .unwrap();
        assert!(!m1.enabled);
        assert_eq!(m1.key_mode, KeyMode::Append);
    }

    #[test]
    fn batch_rules_update_reports_first_model_conflict() {
        let db = db();
        let first = db
            .create_rules(
                RuleBatchInput {
                    subscription: "repo".into(),
                    models: vec!["m1".into()],
                    channel_id: 2,
                    enabled: true,
                    key_mode: KeyMode::Replace,
                },
                1_000,
            )
            .unwrap();
        let second = db.create_rule(rule("repo", "m2", 2), 1_100).unwrap();

        let outcome = db
            .update_rules(
                second.id,
                RuleBatchInput {
                    subscription: "repo".into(),
                    models: vec!["m1".into(), "m3".into()],
                    channel_id: 2,
                    enabled: true,
                    key_mode: KeyMode::Replace,
                },
                2_000,
            )
            .unwrap()
            .unwrap();
        assert_eq!(outcome.conflict_model.as_deref(), Some("m1"));
        assert!(outcome.updated.is_none());
        assert!(outcome.created.is_empty());
        assert_eq!(db.count_rules().unwrap(), 2);
        assert_eq!(db.get_rule(first.items[0].id).unwrap().unwrap().model, "m1");
        assert_eq!(db.get_rule(second.id).unwrap().unwrap().model, "m2");
    }

    #[test]
    fn settings_and_schedules_roundtrip() {
        let db = db();
        assert!(db.get_setting("missing").unwrap().is_none());
        db.set_setting("missing", "value").unwrap();
        assert_eq!(db.get_setting("missing").unwrap().as_deref(), Some("value"));
        db.delete_setting("missing").unwrap();
        assert!(db.get_setting("missing").unwrap().is_none());

        assert!(db.schedules().unwrap().is_none());
        db.set_schedules(&["00:00:00".into(), "*/10 * * * * *".into()])
            .unwrap();
        assert_eq!(
            db.schedules().unwrap().unwrap(),
            vec!["00:00:00".to_string(), "*/10 * * * * *".to_string()]
        );
    }

    #[test]
    fn push_runs_and_attempts_roundtrip() {
        let db = db();
        let run_id = db
            .create_push_run(Trigger::Schedule, Some("00:00:00"), 1_000)
            .unwrap();

        let running = db.get_push_run(run_id).unwrap().unwrap();
        assert_eq!(running.status, RunStatus::Running);
        assert_eq!(running.trigger, Trigger::Schedule);
        assert_eq!(running.schedule.as_deref(), Some("00:00:00"));

        db.insert_push_attempt(NewPushAttempt {
            run_id,
            channel_id: 2,
            key_count: 3,
            attempts: 1,
            http_status: Some(200),
            success: true,
            response: Some(r#"{"success":true}"#),
            error: None,
            enable_all_attempted: false,
            enable_all_success: None,
            enable_all_http_status: None,
            enable_all_count: None,
            enable_all_attempts: 0,
            enable_all_error: None,
            duration_ms: 12,
            created_at_ms: 1_100,
        })
        .unwrap();
        db.insert_push_attempt(NewPushAttempt {
            run_id,
            channel_id: 3,
            key_count: 1,
            attempts: 2,
            http_status: Some(500),
            success: false,
            response: Some("server error"),
            error: Some("HTTP 500"),
            enable_all_attempted: false,
            enable_all_success: None,
            enable_all_http_status: None,
            enable_all_count: None,
            enable_all_attempts: 0,
            enable_all_error: None,
            duration_ms: 20,
            created_at_ms: 1_200,
        })
        .unwrap();

        db.finish_push_run(run_id, RunStatus::Partial, 2, 1, 1, 4, None, 1_300)
            .unwrap();

        let run = db.get_push_run(run_id).unwrap().unwrap();
        assert_eq!(run.status, RunStatus::Partial);
        assert_eq!(run.channels_total, 2);
        assert_eq!(run.channels_ok, 1);
        assert_eq!(run.channels_failed, 1);
        assert_eq!(run.keys_pushed, 4);
        assert_eq!(run.finished_at_ms, Some(1_300));

        let attempts = db.list_push_attempts(run_id).unwrap();
        assert_eq!(attempts.len(), 2);
        assert!(attempts[0].success);
        assert_eq!(attempts[1].attempts, 2);
        assert!(!attempts[1].success);

        let (runs, total) = db.list_push_runs(10, 0).unwrap();
        assert_eq!(total, 1);
        assert_eq!(runs[0].id, run_id);
        assert_eq!(db.last_push_run().unwrap().unwrap().id, run_id);
    }

    fn add_run(db: &Db, started_at_ms: i64, channel_id: i64) -> i64 {
        let run_id = db
            .create_push_run(Trigger::Schedule, Some("00:00:00"), started_at_ms)
            .unwrap();
        db.finish_push_run(run_id, RunStatus::Success, 1, 1, 0, 1, None, started_at_ms)
            .unwrap();
        db.insert_push_attempt(NewPushAttempt {
            run_id,
            channel_id,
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
            created_at_ms: started_at_ms,
        })
        .unwrap();
        run_id
    }

    #[test]
    fn push_history_retention_defaults_and_roundtrips() {
        let db = db();
        assert_eq!(
            db.push_history_retention().unwrap(),
            PushHistoryRetention {
                days: 90,
                max_runs: 2000
            }
        );

        let policy = PushHistoryRetention {
            days: 7,
            max_runs: 50,
        };
        db.set_push_history_retention(policy).unwrap();
        assert_eq!(db.push_history_retention().unwrap(), policy);

        db.set_setting(SETTING_PUSH_HISTORY_RETENTION, "not-json")
            .unwrap();
        assert_eq!(
            db.push_history_retention().unwrap(),
            PushHistoryRetention::default()
        );
    }

    #[test]
    fn prune_push_history_by_age_removes_old_runs_and_attempts() {
        let db = db();
        let now = 1_000 * DAY_MS;
        let old = add_run(&db, now - 100 * DAY_MS, 1);
        let middle = add_run(&db, now - 50 * DAY_MS, 2);
        let recent = add_run(&db, now - 10 * DAY_MS, 3);

        let report = db
            .prune_push_history(
                now,
                PushHistoryRetention {
                    days: 30,
                    max_runs: 0,
                },
                1,
            )
            .unwrap();

        assert_eq!(report.runs_deleted, 2);
        assert_eq!(report.attempts_deleted, 2);
        assert!(db.get_push_run(old).unwrap().is_none());
        assert!(db.get_push_run(middle).unwrap().is_none());
        assert!(db.get_push_run(recent).unwrap().is_some());
        assert_eq!(db.count_push_attempts().unwrap(), 1);
    }

    #[test]
    fn prune_push_history_by_count_keeps_newest_runs() {
        let db = db();
        let now = 1_000 * DAY_MS;
        let ids: Vec<i64> = (0..5)
            .map(|index| add_run(&db, now + index * 1_000, 1))
            .collect();

        let report = db
            .prune_push_history(
                now,
                PushHistoryRetention {
                    days: 0,
                    max_runs: 2,
                },
                2,
            )
            .unwrap();

        assert_eq!(report.runs_deleted, 3);
        assert_eq!(report.attempts_deleted, 3);
        assert!(db.get_push_run(ids[0]).unwrap().is_none());
        assert!(db.get_push_run(ids[1]).unwrap().is_none());
        assert!(db.get_push_run(ids[2]).unwrap().is_none());
        assert!(db.get_push_run(ids[3]).unwrap().is_some());
        assert!(db.get_push_run(ids[4]).unwrap().is_some());
    }

    #[test]
    fn prune_push_history_keeps_running_rows() {
        let db = db();
        let now = 1_000 * DAY_MS;
        let running = db
            .create_push_run(Trigger::Manual, None, now - 100 * DAY_MS)
            .unwrap();

        let report = db
            .prune_push_history(
                now,
                PushHistoryRetention {
                    days: 30,
                    max_runs: 1,
                },
                10,
            )
            .unwrap();

        assert_eq!(report.runs_deleted, 0);
        assert!(db.get_push_run(running).unwrap().is_some());
    }

    #[test]
    fn prune_push_history_with_zero_limits_is_a_noop() {
        let db = db();
        let now = 1_000 * DAY_MS;
        add_run(&db, 0, 1);

        let report = db
            .prune_push_history(
                now,
                PushHistoryRetention {
                    days: 0,
                    max_runs: 0,
                },
                10,
            )
            .unwrap();

        assert_eq!(report.runs_deleted, 0);
        assert_eq!(report.attempts_deleted, 0);
        assert_eq!(db.count_push_runs().unwrap(), 1);
    }

    #[test]
    fn prune_push_history_is_idempotent() {
        let db = db();
        let now = 1_000 * DAY_MS;
        add_run(&db, now - 100 * DAY_MS, 1);
        let policy = PushHistoryRetention {
            days: 30,
            max_runs: 0,
        };

        let first = db.prune_push_history(now, policy, 10).unwrap();
        let second = db.prune_push_history(now, policy, 10).unwrap();

        assert_eq!(first.runs_deleted, 1);
        assert_eq!(second.runs_deleted, 0);
        assert_eq!(db.count_push_runs().unwrap(), 0);
    }

    #[test]
    fn maybe_vacuum_is_false_when_no_space_is_free() {
        let db = db();
        add_run(&db, 1_000, 1);
        assert!(!db.maybe_vacuum(PUSH_HISTORY_VACUUM_THRESHOLD_PCT).unwrap());
    }

    #[test]
    fn maybe_vacuum_reclaims_space_after_large_prune() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.db");
        let db = Db::open(&path).unwrap();
        for index in 0..500 {
            add_run(&db, index, 1);
        }

        let report = db
            .prune_push_history(
                1_000,
                PushHistoryRetention {
                    days: 0,
                    max_runs: 1,
                },
                100,
            )
            .unwrap();

        assert_eq!(report.runs_deleted, 499);
        assert!(db.maybe_vacuum(PUSH_HISTORY_VACUUM_THRESHOLD_PCT).unwrap());
    }

    #[test]
    fn newer_schema_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("future.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
                .unwrap();
        }
        let error = Db::open(&path).unwrap_err();
        assert!(error.to_string().contains("newer than supported"));
    }

    #[test]
    fn file_database_migrates_once_and_keeps_data() {
        let dir = tempfile::tempdir().unwrap();
        let path: PathBuf = dir.path().join("data/newapi-keyhub.db");
        {
            let db = Db::open(&path).unwrap();
            db.ingest_key(input("sk-a", "src", "m1"), 1_000).unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(db.count_active_keys().unwrap(), 1);
        let version: i64 = db
            .lock()
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn channel_approvals_roundtrip() {
        let db = db();
        assert!(db.approved_channels().unwrap().is_empty());
        db.approve_channels(&[3, 2, 3], KeyMode::Append, 1_000)
            .unwrap();
        let approved = db.approved_channels().unwrap();
        assert_eq!(
            approved.iter().map(|a| a.channel_id).collect::<Vec<_>>(),
            vec![2, 3]
        );
        assert!(
            approved
                .iter()
                .all(|a| a.approved_key_mode == KeyMode::Append)
        );
        assert!(db.approved_channel_ids().unwrap().contains(&2));
        assert!(db.revoke_channel_approval(2).unwrap());
        assert!(!db.revoke_channel_approval(2).unwrap());
        assert_eq!(db.approved_channel_ids().unwrap(), HashSet::from([3]));
        assert_eq!(db.clear_channel_approvals().unwrap(), 1);
        assert!(db.approved_channel_ids().unwrap().is_empty());
    }

    #[test]
    fn approvals_default_enable_all_by_key_mode() {
        let db = db();
        db.approve_channels(&[2], KeyMode::Replace, 1_000).unwrap();
        db.approve_channels(&[3], KeyMode::Append, 1_000).unwrap();

        let approvals = db.approved_channels().unwrap();
        let replace = approvals
            .iter()
            .find(|approval| approval.channel_id == 2)
            .unwrap();
        assert!(replace.enable_all_after_push);
        assert_eq!(replace.enable_all_key_mode, KeyMode::Replace);

        let append = approvals
            .iter()
            .find(|approval| approval.channel_id == 3)
            .unwrap();
        assert!(!append.enable_all_after_push);
        assert_eq!(append.enable_all_key_mode, KeyMode::Append);
    }

    #[test]
    fn checked_approval_stores_an_explicit_enable_all_value() {
        let db = db();
        db.set_setting(SETTING_NEWAPI_HOST, "https://newapi.example")
            .unwrap();
        db.create_rule(rule("src", "m1", 2), 1_000).unwrap();

        let approval = db
            .approve_channel_checked(2, "https://newapi.example", KeyMode::Replace, false, 2_000)
            .unwrap();
        assert_eq!(approval.approved_key_mode, KeyMode::Replace);
        assert!(!approval.enable_all_after_push);
        assert_eq!(approval.enable_all_key_mode, KeyMode::Replace);
        assert!(!approval.enable_all_for(KeyMode::Replace));
    }

    #[test]
    fn approval_enable_all_falls_back_to_the_current_mode() {
        let approval = ChannelApproval {
            channel_id: 2,
            approved_at_ms: 1_000,
            approved_key_mode: KeyMode::Replace,
            enable_all_after_push: true,
            enable_all_key_mode: KeyMode::Replace,
        };

        assert!(approval.enable_all_for(KeyMode::Replace));
        assert!(!approval.enable_all_for(KeyMode::Append));
    }

    #[test]
    fn plan_snapshot_reads_keys_rules_and_approvals_once() {
        let db = db();
        db.ingest_key(input("sk-a", "src", "m1"), 1_000).unwrap();
        db.create_rule(rule("src", "m1", 2), 1_000).unwrap();
        db.approve_channels(&[2], KeyMode::Append, 1_500).unwrap();

        let snapshot = db.plan_snapshot().unwrap();
        assert_eq!(snapshot.keys.len(), 1);
        assert_eq!(snapshot.keys[0].key, "sk-a");
        assert_eq!(snapshot.rules.len(), 1);
        assert_eq!(snapshot.rules[0].channel_id, 2);
        assert_eq!(snapshot.approvals.len(), 1);
        assert_eq!(snapshot.approvals[0].channel_id, 2);
        assert_eq!(snapshot.approvals[0].approved_key_mode, KeyMode::Append);
    }

    #[test]
    fn approve_channel_checked_allows_preauthorization_without_keys() {
        let db = db();
        db.set_setting(SETTING_NEWAPI_HOST, "https://newapi.example")
            .unwrap();
        db.create_rule(rule("src", "m1", 2), 1_000).unwrap();

        let approval = db
            .approve_channel_checked(2, "https://newapi.example", KeyMode::Replace, true, 2_000)
            .unwrap();
        assert_eq!(approval.approved_key_mode, KeyMode::Replace);

        let mut append_rule = rule("src", "m1", 3);
        append_rule.key_mode = KeyMode::Append;
        db.create_rule(append_rule, 1_000).unwrap();

        let error = db
            .approve_channel_checked(3, "https://newapi.example", KeyMode::Replace, true, 3_000)
            .unwrap_err();
        assert_eq!(
            error.downcast_ref::<ApprovalConflict>(),
            Some(&ApprovalConflict::KeyModeChanged(KeyMode::Append))
        );

        let approval = db
            .approve_channel_checked(3, "https://newapi.example", KeyMode::Append, false, 4_000)
            .unwrap();
        assert_eq!(approval.approved_key_mode, KeyMode::Append);
    }

    #[test]
    fn approve_channel_checked_is_atomic_and_monotonic() {
        let db = db();
        db.set_setting(SETTING_NEWAPI_HOST, "https://newapi.example/")
            .unwrap();
        db.ingest_key(input("sk-a", "src", "m1"), 1_000).unwrap();
        let stored_rule = db.create_rule(rule("src", "m1", 2), 1_000).unwrap();

        let approval = db
            .approve_channel_checked(2, "https://newapi.example", KeyMode::Replace, true, 2_000)
            .unwrap();
        assert_eq!(approval.channel_id, 2);
        assert_eq!(approval.approved_at_ms, 2_000);
        assert_eq!(approval.approved_key_mode, KeyMode::Replace);

        // A host mismatch returns a typed conflict and keeps the old approval.
        let error = db
            .approve_channel_checked(2, "https://other.example", KeyMode::Replace, true, 3_000)
            .unwrap_err();
        assert_eq!(
            error.downcast_ref::<ApprovalConflict>(),
            Some(&ApprovalConflict::HostChanged)
        );
        assert_eq!(db.approved_channels().unwrap()[0].approved_at_ms, 2_000);

        // A channel without enabled rules is rejected and not stored.
        let error = db
            .approve_channel_checked(9, "https://newapi.example", KeyMode::Replace, true, 3_000)
            .unwrap_err();
        assert_eq!(
            error.downcast_ref::<ApprovalConflict>(),
            Some(&ApprovalConflict::ChannelNotInPlan)
        );
        assert_eq!(db.approved_channels().unwrap().len(), 1);

        let mut append_input = rule("src", "m1", 2);
        append_input.key_mode = KeyMode::Append;
        db.update_rule(stored_rule.id, append_input, 4_000)
            .unwrap()
            .unwrap();

        // A mode mismatch returns the current mode and keeps the old approval.
        let error = db
            .approve_channel_checked(2, "https://newapi.example", KeyMode::Replace, true, 5_000)
            .unwrap_err();
        assert_eq!(
            error.downcast_ref::<ApprovalConflict>(),
            Some(&ApprovalConflict::KeyModeChanged(KeyMode::Append))
        );
        assert_eq!(db.approved_channels().unwrap()[0].approved_at_ms, 2_000);

        // An existing replace approval does not downgrade to append.
        let approval = db
            .approve_channel_checked(2, "https://newapi.example/", KeyMode::Append, false, 6_000)
            .unwrap();
        assert_eq!(approval.approved_key_mode, KeyMode::Replace);
        assert_eq!(approval.approved_at_ms, 6_000);

        // An existing append approval upgrades when the plan becomes replace.
        let other = db
            .create_rule(
                RuleInput {
                    subscription: "src".into(),
                    model: "m1".into(),
                    channel_id: 3,
                    enabled: true,
                    key_mode: KeyMode::Append,
                },
                1_000,
            )
            .unwrap();
        let approval = db
            .approve_channel_checked(3, "https://newapi.example", KeyMode::Append, false, 7_000)
            .unwrap();
        assert_eq!(approval.approved_key_mode, KeyMode::Append);

        let mut upgrade = rule("src", "m1", 3);
        upgrade.key_mode = KeyMode::Replace;
        db.update_rule(other.id, upgrade, 8_000).unwrap().unwrap();
        let approval = db
            .approve_channel_checked(3, "https://newapi.example", KeyMode::Replace, true, 9_000)
            .unwrap();
        assert_eq!(approval.approved_key_mode, KeyMode::Replace);
    }

    #[test]
    fn approving_on_a_new_host_discards_old_approvals() {
        let db = db();
        db.set_setting(SETTING_NEWAPI_HOST, "https://a.example")
            .unwrap();
        db.ingest_key(input("sk-a", "src", "m1"), 1_000).unwrap();
        db.create_rule(rule("src", "m1", 2), 1_000).unwrap();
        db.create_rule(rule("src", "m1", 3), 1_000).unwrap();
        db.approve_channel_checked(2, "https://a.example", KeyMode::Replace, true, 2_000)
            .unwrap();
        db.approve_channel_checked(3, "https://a.example", KeyMode::Replace, true, 2_100)
            .unwrap();

        db.update_newapi_settings(Some("https://b.example"), None, false, true)
            .unwrap();
        assert!(db.approved_channel_ids().unwrap().is_empty());

        db.approve_channel_checked(2, "https://b.example", KeyMode::Replace, true, 3_000)
            .unwrap();
        let ids: Vec<i64> = db.approved_channel_ids().unwrap().into_iter().collect();
        assert_eq!(ids, vec![2]);

        // The old host approvals were discarded, so returning to A is empty.
        db.update_newapi_settings(Some("https://a.example"), None, false, true)
            .unwrap();
        assert!(db.approved_channel_ids().unwrap().is_empty());
    }

    #[test]
    fn orphan_running_runs_are_marked_failed_on_recovery() {
        let db = db();
        let run_id = db.create_push_run(Trigger::Manual, None, 1_000).unwrap();
        assert_eq!(db.recover_orphan_runs(2_000).unwrap(), 1);
        let run = db.get_push_run(run_id).unwrap().unwrap();
        assert_eq!(run.status, RunStatus::Failed);
        assert_eq!(run.finished_at_ms, Some(2_000));
        assert!(run.error.unwrap().contains("restarted"));
        assert_eq!(db.recover_orphan_runs(3_000).unwrap(), 0);
    }

    #[test]
    fn concurrent_reports_keep_exactly_one_active_key() {
        let db = db();
        std::thread::scope(|scope| {
            for index in 0..8 {
                let db = db.clone();
                scope.spawn(move || {
                    let outcome = db
                        .ingest_key(input(&format!("sk-{index}"), "shared", "m1"), 1_000 + index)
                        .unwrap();
                    assert!(outcome.record.id > 0);
                });
            }
        });
        assert_eq!(db.count_active_keys().unwrap(), 1);
        assert_eq!(db.count_invalidated_keys().unwrap(), 7);
        assert_eq!(db.count_active_subscriptions().unwrap(), 1);
    }
}
