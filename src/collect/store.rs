use std::collections::{BTreeSet, HashMap};

use anyhow::{Result, anyhow, bail};
use rusqlite::{OptionalExtension, TransactionBehavior, params};

use crate::collect::model::{
    BatchStatus, ClientStatus, CollectBatch, CollectBatchSchedule, CollectClient,
    CollectClientAuth, CollectEvent, CollectJob, CollectJobItem, CollectSubscription,
    CollectTrigger, ItemStatus, JobStatus, NewCollectEvent, RequestedSubscription,
};
use crate::collect::subscription::{
    CollectSubscriptionPatch, validate_owned_subscription_name, validate_subscription_models,
};
use crate::store::Db;
use crate::validation::NormalizedIngest;

/// Input values for one collect batch insert.
pub(crate) struct NewCollectBatchRow {
    pub label: Option<String>,
    pub trigger: CollectTrigger,
    pub status: BatchStatus,
    pub parent_batch_id: Option<i64>,
    pub schedule_id: Option<i64>,
    pub requested_by: Option<String>,
    pub clients_total: i64,
    pub clients_ok: i64,
    pub clients_failed: i64,
    pub clients_skipped: i64,
    pub subscription_timeout_ms: u64,
    pub budget_ms: u64,
    pub job_deadline_secs: u64,
    pub created_at_ms: i64,
    pub note: Option<String>,
}

/// Input values for one scheduled batch template insert or update.
pub struct NewCollectBatchSchedule {
    pub label: Option<String>,
    pub client_ids: Vec<i64>,
    pub subscription_names: Option<Vec<String>>,
    pub subscription_timeout_ms: u64,
    pub budget_ms: u64,
    pub job_deadline_secs: u64,
    pub expression: String,
    pub enabled: bool,
}

impl Db {
    /// Insert one collect client and return the stored row.
    ///
    /// The caller must pass a token hash. The plaintext token never enters
    /// the database.
    pub fn create_collect_client(
        &self,
        slug: &str,
        name: &str,
        token_hash: &str,
        now_ms: i64,
    ) -> Result<CollectClient> {
        self.create_collect_client_with_subscriptions(slug, name, token_hash, &[], now_ms)
    }

    /// Insert one collect client and its pre-declared subscriptions in one
    /// transaction. Pre-declared subscriptions start disabled and unavailable.
    pub fn create_collect_client_with_subscriptions(
        &self,
        slug: &str,
        name: &str,
        token_hash: &str,
        subscription_names: &[String],
        now_ms: i64,
    ) -> Result<CollectClient> {
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO collect_clients
                    (slug, name, token_hash, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?4)",
                params![slug, name, token_hash, now_ms],
            )?;
            let id = tx.last_insert_rowid();
            for subscription_name in subscription_names {
                validate_owned_subscription_name(slug, subscription_name)?;
                tx.execute(
                    "INSERT INTO collect_subscriptions
                        (client_id, name, models, enabled, available,
                         last_seen_ms, created_at_ms, updated_at_ms)
                     VALUES (?1, ?2, NULL, 0, 0, NULL, ?3, ?3)",
                    params![id, subscription_name, now_ms],
                )?;
            }
            let client = tx.query_row(
                "SELECT * FROM collect_clients WHERE id = ?1",
                params![id],
                map_collect_client,
            )?;
            tx.commit()?;
            Ok(client)
        })
    }

    pub fn collect_client_by_slug(&self, slug: &str) -> Result<Option<CollectClient>> {
        self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT * FROM collect_clients WHERE slug = ?1",
                    params![slug],
                    map_collect_client,
                )
                .optional()?)
        })
    }

    pub fn collect_client(&self, id: i64) -> Result<Option<CollectClient>> {
        self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT * FROM collect_clients WHERE id = ?1",
                    params![id],
                    map_collect_client,
                )
                .optional()?)
        })
    }

    /// Return the first 8 characters of one client token hash.
    pub fn collect_client_token_fingerprint(&self, id: i64) -> Result<Option<String>> {
        self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT substr(token_hash, 1, 8) FROM collect_clients WHERE id = ?1",
                    params![id],
                    |row| row.get(0),
                )
                .optional()?)
        })
    }

    pub fn collect_client_auth_by_token_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<CollectClientAuth>> {
        self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT * FROM collect_clients WHERE token_hash = ?1",
                    params![token_hash],
                    map_collect_client_auth,
                )
                .optional()?)
        })
    }

    pub fn list_collect_clients(&self) -> Result<Vec<CollectClient>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare("SELECT * FROM collect_clients ORDER BY id")?;
            let clients = stmt
                .query_map([], map_collect_client)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(clients)
        })
    }

    /// Apply one partial client update.
    ///
    /// `None` keeps the stored value. Returns `None` when the client does not
    /// exist. A `Revoked` status records `revoked_at_ms` one time.
    pub fn update_collect_client(
        &self,
        client_id: i64,
        name: Option<&str>,
        status: Option<ClientStatus>,
        now_ms: i64,
    ) -> Result<Option<CollectClient>> {
        self.with_conn(|conn| {
            let status = status.map(|value| value.as_str());
            conn.execute(
                "UPDATE collect_clients
                    SET name = COALESCE(?2, name),
                        status = COALESCE(?3, status),
                        revoked_at_ms = CASE
                            WHEN ?3 = 'revoked' THEN COALESCE(revoked_at_ms, ?4)
                            WHEN ?3 IS NOT NULL THEN NULL
                            ELSE revoked_at_ms
                        END,
                        updated_at_ms = ?4
                  WHERE id = ?1",
                params![client_id, name, status, now_ms],
            )?;
            Ok(conn
                .query_row(
                    "SELECT * FROM collect_clients WHERE id = ?1",
                    params![client_id],
                    map_collect_client,
                )
                .optional()?)
        })
    }

    /// List the batch ids that have a job for this client.
    pub fn collect_client_batch_ids(&self, client_id: i64) -> Result<Vec<i64>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT batch_id FROM collect_jobs
                  WHERE client_id = ?1 AND batch_id IS NOT NULL
                  ORDER BY batch_id",
            )?;
            let ids = stmt
                .query_map(params![client_id], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(ids)
        })
    }

    /// Delete one client and all rows that belong to it.
    ///
    /// Foreign keys remove subscriptions, jobs, job items, and client schedules.
    /// Batch schedules lose this client. A schedule with no remaining clients
    /// is deleted. Returns `false` when the client does not exist.
    pub fn delete_collect_client(&self, id: i64) -> Result<bool> {
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let active: i64 = tx.query_row(
                "SELECT COUNT(*) FROM collect_jobs
                  WHERE client_id = ?1 AND status IN ('queued', 'delivered')",
                params![id],
                |row| row.get(0),
            )?;
            if active > 0 {
                bail!("client_busy");
            }
            let schedules: Vec<(i64, String)> = {
                let mut stmt = tx.prepare("SELECT id, client_ids FROM collect_batch_schedules")?;
                stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            };
            for (schedule_id, raw) in schedules {
                let mut client_ids: Vec<i64> = serde_json::from_str(&raw).unwrap_or_default();
                if !client_ids.contains(&id) {
                    continue;
                }
                client_ids.retain(|client_id| *client_id != id);
                if client_ids.is_empty() {
                    tx.execute(
                        "DELETE FROM collect_batch_schedules WHERE id = ?1",
                        params![schedule_id],
                    )?;
                } else {
                    tx.execute(
                        "UPDATE collect_batch_schedules SET client_ids = ?2 WHERE id = ?1",
                        params![schedule_id, serde_json::to_string(&client_ids)?],
                    )?;
                }
            }
            let deleted = tx.execute("DELETE FROM collect_clients WHERE id = ?1", params![id])?;
            tx.commit()?;
            Ok(deleted > 0)
        })
    }

    /// Set the client status and return whether a row changed.
    ///
    /// A `Revoked` status records `revoked_at_ms` one time. Any other status
    /// clears `revoked_at_ms`.
    pub fn set_collect_client_status(
        &self,
        id: i64,
        status: ClientStatus,
        now_ms: i64,
    ) -> Result<bool> {
        self.with_conn(|conn| {
            let changed = conn.execute(
                "UPDATE collect_clients
                    SET status = ?2,
                        revoked_at_ms = CASE
                            WHEN ?2 = 'revoked' THEN COALESCE(revoked_at_ms, ?3)
                            ELSE NULL
                        END,
                        updated_at_ms = ?3
                  WHERE id = ?1",
                params![id, status.as_str(), now_ms],
            )?;
            Ok(changed > 0)
        })
    }

    pub fn rotate_collect_client_token(
        &self,
        id: i64,
        token_hash: &str,
        now_ms: i64,
    ) -> Result<bool> {
        self.with_conn(|conn| {
            let changed = conn.execute(
                "UPDATE collect_clients
                    SET token_hash = ?2, updated_at_ms = ?3
                  WHERE id = ?1",
                params![id, token_hash, now_ms],
            )?;
            Ok(changed > 0)
        })
    }

    /// Record a poll timestamp at most one time per 5 seconds.
    pub fn touch_collect_client_seen(&self, id: i64, now_ms: i64) -> Result<bool> {
        self.with_conn(|conn| {
            let changed = conn.execute(
                "UPDATE collect_clients
                    SET last_seen_ms = ?2, updated_at_ms = ?2
                  WHERE id = ?1
                    AND (last_seen_ms IS NULL OR last_seen_ms < ?2 - 5000)",
                params![id, now_ms],
            )?;
            Ok(changed > 0)
        })
    }

    pub fn touch_collect_client_success(&self, id: i64, now_ms: i64) -> Result<bool> {
        self.with_conn(|conn| {
            let changed = conn.execute(
                "UPDATE collect_clients
                    SET last_success_ms = ?2, updated_at_ms = ?2
                  WHERE id = ?1",
                params![id, now_ms],
            )?;
            Ok(changed > 0)
        })
    }

    /// Store the agent version that one client reported.
    pub fn set_collect_client_agent_version(
        &self,
        client_id: i64,
        agent_version: &str,
        now_ms: i64,
    ) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE collect_clients
                    SET agent_version = ?2, updated_at_ms = ?3
                  WHERE id = ?1",
                params![client_id, agent_version, now_ms],
            )?;
            Ok(())
        })
    }

    /// Record the subscriptions that one client reported.
    ///
    /// A new subscription starts disabled and available. An existing subscription becomes
    /// available again. The stored models do not change.
    pub fn upsert_collect_subscriptions(
        &self,
        client_id: i64,
        subscription_names: &[String],
        now_ms: i64,
    ) -> Result<()> {
        self.with_conn(|conn| {
            let slug: Option<String> = conn
                .query_row(
                    "SELECT slug FROM collect_clients WHERE id = ?1",
                    params![client_id],
                    |row| row.get(0),
                )
                .optional()?;
            let slug = slug.ok_or_else(|| anyhow!("客户端 {client_id} 不存在"))?;

            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            for name in subscription_names {
                validate_owned_subscription_name(&slug, name)?;
                let owner: Option<i64> = tx
                    .query_row(
                        "SELECT client_id FROM collect_subscriptions WHERE name = ?1",
                        params![name],
                        |row| row.get(0),
                    )
                    .optional()?;
                if owner.is_some_and(|owner| owner != client_id) {
                    bail!("订阅 {name} 已属于其他客户端");
                }
                tx.execute(
                    "INSERT INTO collect_subscriptions
                        (client_id, name, models, enabled, available,
                         last_seen_ms, created_at_ms, updated_at_ms)
                     VALUES (?1, ?2, NULL, 0, 1, ?3, ?3, ?3)
                     ON CONFLICT(client_id, name) DO UPDATE SET
                        available = 1,
                        last_seen_ms = excluded.last_seen_ms,
                        updated_at_ms = excluded.updated_at_ms",
                    params![client_id, name, now_ms],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    /// Mark the reported subscriptions that already exist as available.
    ///
    /// Unknown names are ignored. The caller creates new names only when the
    /// allow-new-subscriptions setting is on.
    pub fn upsert_known_collect_subscriptions(
        &self,
        client_id: i64,
        subscription_names: &[String],
        now_ms: i64,
    ) -> Result<()> {
        if subscription_names.is_empty() {
            return Ok(());
        }
        self.with_conn(|conn| {
            let placeholders = vec!["?"; subscription_names.len()].join(",");
            let sql = format!(
                "UPDATE collect_subscriptions
                    SET available = 1, last_seen_ms = ?1, updated_at_ms = ?1
                  WHERE client_id = ?2 AND name IN ({placeholders})"
            );
            let mut args: Vec<&dyn rusqlite::ToSql> = vec![&now_ms, &client_id];
            args.extend(
                subscription_names
                    .iter()
                    .map(|name| name as &dyn rusqlite::ToSql),
            );
            conn.execute(&sql, args.as_slice())?;
            Ok(())
        })
    }

    /// Mark the subscriptions that the client did not report as unavailable.
    ///
    /// An empty report marks all subscriptions of the client unavailable.
    pub fn mark_collect_subscriptions_missing(
        &self,
        client_id: i64,
        present_subscription_names: &[String],
        now_ms: i64,
    ) -> Result<()> {
        self.with_conn(|conn| {
            if present_subscription_names.is_empty() {
                conn.execute(
                    "UPDATE collect_subscriptions
                        SET available = 0, updated_at_ms = ?2
                      WHERE client_id = ?1",
                    params![client_id, now_ms],
                )?;
                return Ok(());
            }

            let placeholders = vec!["?"; present_subscription_names.len()].join(",");
            let sql = format!(
                "UPDATE collect_subscriptions
                    SET available = 0, updated_at_ms = ?1
                  WHERE client_id = ?2 AND name NOT IN ({placeholders})"
            );
            let mut args: Vec<&dyn rusqlite::ToSql> = vec![&now_ms, &client_id];
            args.extend(
                present_subscription_names
                    .iter()
                    .map(|key| key as &dyn rusqlite::ToSql),
            );
            conn.execute(&sql, args.as_slice())?;
            Ok(())
        })
    }

    /// Mark every subscription of one client unavailable.
    pub fn mark_all_collect_subscriptions_unavailable(
        &self,
        client_id: i64,
        now_ms: i64,
    ) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE collect_subscriptions
                    SET available = 0, updated_at_ms = ?2
                  WHERE client_id = ?1",
                params![client_id, now_ms],
            )?;
            Ok(())
        })
    }

    /// Count enabled server-managed subscriptions with at least one model.
    ///
    /// Availability is not required. The result is keyed by client id.
    pub fn collect_configured_subscription_counts(&self) -> Result<HashMap<i64, i64>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT client_id, COUNT(*) FROM collect_subscriptions
                  WHERE enabled = 1
                    AND models IS NOT NULL
                    AND json_valid(models) = 1
                    AND json_array_length(models) > 0
                  GROUP BY client_id",
            )?;
            let counts = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<HashMap<_, _>>>()?;
            Ok(counts)
        })
    }

    /// List the subscriptions of one client, ordered by name.
    pub fn list_collect_subscriptions(&self, client_id: i64) -> Result<Vec<CollectSubscription>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT * FROM collect_subscriptions
                  WHERE client_id = ?1
                  ORDER BY name",
            )?;
            let rows = stmt
                .query_map(params![client_id], map_collect_subscription)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    /// Add one subscription for a client.
    ///
    /// The subscription starts unavailable until the client reports it.
    /// A subscription cannot start enabled without at least one model.
    pub fn add_collect_subscription(
        &self,
        client_id: i64,
        name: &str,
        models: &[String],
        enabled: bool,
        now_ms: i64,
    ) -> Result<CollectSubscription> {
        self.with_conn(|conn| {
            let slug: Option<String> = conn
                .query_row(
                    "SELECT slug FROM collect_clients WHERE id = ?1",
                    params![client_id],
                    |row| row.get(0),
                )
                .optional()?;
            let slug = slug.ok_or_else(|| anyhow!("客户端 {client_id} 不存在"))?;
            validate_owned_subscription_name(&slug, name)?;

            let models = if models.is_empty() {
                Vec::new()
            } else {
                validate_subscription_models(models)?
            };
            if enabled && models.is_empty() {
                bail!("启用订阅前必须设置至少一个模型");
            }
            let models_json = (!models.is_empty()).then(|| serde_json::to_string(&models));
            let models_json = models_json.transpose()?;

            conn.execute(
                "INSERT INTO collect_subscriptions
                    (client_id, name, models, enabled, available,
                     last_seen_ms, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, 0, NULL, ?5, ?5)",
                params![client_id, name, models_json, enabled, now_ms],
            )?;
            let id = conn.last_insert_rowid();
            conn.query_row(
                "SELECT * FROM collect_subscriptions WHERE id = ?1",
                params![id],
                map_collect_subscription,
            )
            .map_err(Into::into)
        })
    }

    /// Delete one subscription of one client.
    ///
    /// Returns `false` when the subscription does not exist for this client.
    pub fn delete_collect_subscription(
        &self,
        client_id: i64,
        subscription_id: i64,
    ) -> Result<bool> {
        self.with_conn(|conn| {
            let deleted = conn.execute(
                "DELETE FROM collect_subscriptions WHERE id = ?1 AND client_id = ?2",
                params![subscription_id, client_id],
            )?;
            Ok(deleted > 0)
        })
    }

    /// Apply one partial subscription update.
    ///
    /// A subscription cannot be enabled while its final model list is empty.
    pub fn update_collect_subscription(
        &self,
        client_id: i64,
        subscription_id: i64,
        patch: &CollectSubscriptionPatch,
        now_ms: i64,
    ) -> Result<()> {
        self.with_conn(|conn| {
            let existing: Option<CollectSubscription> = conn
                .query_row(
                    "SELECT * FROM collect_subscriptions
                      WHERE client_id = ?1 AND id = ?2",
                    params![client_id, subscription_id],
                    map_collect_subscription,
                )
                .optional()?;
            let existing = existing.ok_or_else(|| anyhow!("订阅 {subscription_id} 不存在"))?;

            let enabled = patch.enabled.unwrap_or(existing.enabled);
            let models = match &patch.models {
                Some(models) if models.is_empty() => Vec::new(),
                Some(models) => validate_subscription_models(models)?,
                None => existing.models,
            };

            if enabled && models.is_empty() {
                bail!("启用订阅前必须设置至少一个模型");
            }
            let models_json = if models.is_empty() {
                None
            } else {
                Some(serde_json::to_string(&models)?)
            };
            conn.execute(
                "UPDATE collect_subscriptions
                    SET enabled = ?3,
                        models = ?4,
                        updated_at_ms = ?5
                  WHERE client_id = ?1 AND id = ?2",
                params![client_id, subscription_id, enabled, models_json, now_ms],
            )?;
            Ok(())
        })
    }

    /// Insert one batch and return the stored row.
    ///
    /// The input type stays crate visible. The method is public for tests
    /// and for the crate modules that call it.
    #[allow(private_interfaces)]
    pub fn create_collect_batch(&self, row: &NewCollectBatchRow) -> Result<CollectBatch> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO collect_batches
                    (label, trigger, status, parent_batch_id, schedule_id, requested_by,
                     clients_total, clients_ok, clients_failed, clients_skipped,
                     subscription_timeout_ms, budget_ms, job_deadline_secs,
                     created_at_ms, note)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
                params![
                    row.label,
                    row.trigger.as_str(),
                    row.status.as_str(),
                    row.parent_batch_id,
                    row.schedule_id,
                    row.requested_by,
                    row.clients_total,
                    row.clients_ok,
                    row.clients_failed,
                    row.clients_skipped,
                    row.subscription_timeout_ms as i64,
                    row.budget_ms as i64,
                    row.job_deadline_secs as i64,
                    row.created_at_ms,
                    row.note,
                ],
            )?;
            let id = conn.last_insert_rowid();
            conn.query_row(
                "SELECT * FROM collect_batches WHERE id = ?1",
                params![id],
                map_collect_batch,
            )
            .map_err(Into::into)
        })
    }

    /// Insert one queued job and return the stored row.
    #[allow(clippy::too_many_arguments)]
    pub fn create_collect_job(
        &self,
        batch_id: i64,
        client_id: i64,
        trigger: CollectTrigger,
        requested_subscriptions: &[RequestedSubscription],
        budget_ms: u64,
        deadline_at_ms: i64,
        now_ms: i64,
    ) -> Result<CollectJob> {
        let job_uid = new_job_uid();
        let requested_subscriptions = serde_json::to_string(requested_subscriptions)?;
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO collect_jobs
                    (job_uid, batch_id, client_id, trigger, status,
                     requested_subscriptions, attempt, budget_ms, created_at_ms,
                     delivered_at_ms, deadline_at_ms, finished_at_ms)
                 VALUES (?1, ?2, ?3, ?4, 'queued', ?5, 0, ?6, ?7, NULL, ?8, NULL)",
                params![
                    job_uid,
                    batch_id,
                    client_id,
                    trigger.as_str(),
                    requested_subscriptions,
                    budget_ms as i64,
                    now_ms,
                    deadline_at_ms,
                ],
            )?;
            let id = conn.last_insert_rowid();
            conn.query_row(
                "SELECT * FROM collect_jobs WHERE id = ?1",
                params![id],
                map_collect_job,
            )
            .map_err(Into::into)
        })
    }

    /// Find the active job of one client.
    ///
    /// An active job has status `queued` or `delivered`.
    pub fn active_collect_job(&self, client_id: i64) -> Result<Option<CollectJob>> {
        self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT * FROM collect_jobs
                      WHERE client_id = ?1 AND status IN ('queued', 'delivered')
                      LIMIT 1",
                    params![client_id],
                    map_collect_job,
                )
                .optional()?)
        })
    }

    /// Find the oldest queued job of one client.
    pub(crate) fn next_queued_collect_job(&self, client_id: i64) -> Result<Option<CollectJob>> {
        self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT * FROM collect_jobs
                      WHERE client_id = ?1 AND status = 'queued'
                      ORDER BY created_at_ms ASC, id ASC
                      LIMIT 1",
                    params![client_id],
                    map_collect_job,
                )
                .optional()?)
        })
    }

    /// Find a delivered job that is due for redelivery.
    ///
    /// The job must be delivered at or before `cutoff_ms`. The deadline must
    /// still be in the future at `now_ms`.
    pub(crate) fn next_redeliverable_collect_job(
        &self,
        client_id: i64,
        cutoff_ms: i64,
        now_ms: i64,
    ) -> Result<Option<CollectJob>> {
        self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT * FROM collect_jobs
                      WHERE client_id = ?1 AND status = 'delivered'
                        AND delivered_at_ms IS NOT NULL
                        AND delivered_at_ms <= ?2
                        AND deadline_at_ms > ?3
                      ORDER BY delivered_at_ms ASC, id ASC
                      LIMIT 1",
                    params![client_id, cutoff_ms, now_ms],
                    map_collect_job,
                )
                .optional()?)
        })
    }

    /// Mark one job as delivered and increment its attempt counter.
    ///
    /// The job must be queued or delivered.
    pub fn mark_collect_job_delivered(
        &self,
        job_id: i64,
        delivered_at_ms: i64,
    ) -> Result<CollectJob> {
        self.with_conn(|conn| {
            let changed = conn.execute(
                "UPDATE collect_jobs
                    SET status = 'delivered',
                        delivered_at_ms = ?2,
                        attempt = attempt + 1
                  WHERE id = ?1 AND status IN ('queued', 'delivered')",
                params![job_id, delivered_at_ms],
            )?;
            if changed == 0 {
                bail!("任务 {job_id} 不存在或状态已变更");
            }
            conn.query_row(
                "SELECT * FROM collect_jobs WHERE id = ?1",
                params![job_id],
                map_collect_job,
            )
            .map_err(Into::into)
        })
    }

    /// Insert one skipped item when the item does not exist.
    ///
    /// An existing item never changes.
    pub(crate) fn insert_skipped_collect_item(
        &self,
        job_id: i64,
        subscription: &RequestedSubscription,
        now_ms: i64,
    ) -> Result<()> {
        let models = serde_json::to_string(&subscription.models)?;
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO collect_job_items
                    (job_id, name, status, models, error_code, created_at_ms)
                 VALUES (?1, ?2, 'skipped', ?3, 'unavailable', ?4)
                 ON CONFLICT(job_id, name) DO NOTHING",
                params![job_id, subscription.name, models, now_ms],
            )?;
            Ok(())
        })
    }

    /// Remove one non-success item so a later result can replace it.
    ///
    /// A retry can replace a failed or skipped item. A success item is final.
    pub(crate) fn remove_non_success_collect_item(&self, job_id: i64, name: &str) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM collect_job_items
                  WHERE job_id = ?1 AND name = ?2 AND status != 'success'",
                params![job_id, name],
            )?;
            Ok(())
        })
    }

    /// Return the ids of clients with one delivered job.
    /// Return true when the client has a queued or delivered job.
    pub fn collect_client_has_active_job(&self, client_id: i64) -> Result<bool> {
        self.with_conn(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM collect_jobs
                  WHERE client_id = ?1 AND status IN ('queued', 'delivered')",
                params![client_id],
                |row| row.get(0),
            )?;
            Ok(count > 0)
        })
    }

    pub fn collect_client_ids_with_active_job(&self) -> Result<Vec<i64>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT client_id FROM collect_jobs
                  WHERE status = 'delivered'
                  ORDER BY client_id",
            )?;
            let ids = stmt
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(ids)
        })
    }

    /// Record a job delivery. A queued batch becomes running. A batch that is
    /// already running keeps its status.
    ///
    /// The first start time is kept when it exists.
    pub(crate) fn start_collect_batch_if_queued(&self, batch_id: i64, now_ms: i64) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE collect_batches
                    SET status = CASE WHEN status = 'queued' THEN 'running' ELSE status END,
                        started_at_ms = COALESCE(started_at_ms, ?2)
                  WHERE id = ?1 AND status IN ('queued', 'running')",
                params![batch_id, now_ms],
            )?;
            Ok(())
        })
    }

    /// Expire queued jobs at the deadline. Expire delivered jobs after the
    /// deadline plus the result grace.
    ///
    /// A queued job never received a requested subscription. A delivered job
    /// that holds successful items keeps their result and ends as partial.
    ///
    /// Returns the affected batch ids in ascending order.
    pub fn expire_collect_jobs(&self, grace_ms: i64, now_ms: i64) -> Result<Vec<i64>> {
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let jobs: Vec<(i64, String, Option<i64>)> = {
                let mut stmt = tx.prepare(
                    "SELECT id, status, batch_id FROM collect_jobs
                      WHERE (status = 'queued' AND deadline_at_ms <= ?2)
                         OR (status = 'delivered' AND deadline_at_ms + ?1 <= ?2)
                      ORDER BY batch_id, id",
                )?;
                stmt.query_map(params![grace_ms, now_ms], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
            };
            let mut batch_ids = BTreeSet::new();
            for (job_id, status, batch_id) in jobs {
                if let Some(batch_id) = batch_id {
                    batch_ids.insert(batch_id);
                }
                if status == "delivered" {
                    let (success, total): (i64, i64) = tx.query_row(
                        "SELECT COALESCE(SUM(CASE WHEN status = 'success' THEN 1 ELSE 0 END), 0),
                                COUNT(*)
                           FROM collect_job_items
                          WHERE job_id = ?1",
                        params![job_id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )?;
                    if success > 0 {
                        let final_status = if success == total {
                            JobStatus::Succeeded
                        } else {
                            JobStatus::Partial
                        };
                        let error_code = (!matches!(final_status, JobStatus::Succeeded))
                            .then_some("result_timeout");
                        tx.execute(
                            "UPDATE collect_jobs
                                SET status = ?2,
                                    error_code = ?3,
                                    finished_at_ms = ?4
                              WHERE id = ?1",
                            params![job_id, final_status.as_str(), error_code, now_ms],
                        )?;
                    } else {
                        tx.execute(
                            "UPDATE collect_jobs
                                SET status = 'expired',
                                    error_code = 'result_timeout',
                                    finished_at_ms = ?2
                              WHERE id = ?1",
                            params![job_id, now_ms],
                        )?;
                    }
                    continue;
                }
                tx.execute(
                    "UPDATE collect_jobs
                        SET status = 'expired',
                            error_code = 'subscription_not_reported',
                            finished_at_ms = ?2
                      WHERE id = ?1",
                    params![job_id, now_ms],
                )?;
            }
            tx.commit()?;
            Ok(batch_ids.into_iter().collect())
        })
    }

    /// Fail delivered jobs after a service restart.
    ///
    /// A delivered job that holds successful items keeps their result and ends
    /// as partial. Queued jobs do not change. Returns the affected batch ids in
    /// ascending order.
    pub fn recover_collect_orphans(&self, now_ms: i64) -> Result<Vec<i64>> {
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let jobs: Vec<(i64, Option<i64>)> = {
                let mut stmt = tx.prepare(
                    "SELECT id, batch_id FROM collect_jobs
                      WHERE status = 'delivered'
                      ORDER BY batch_id, id",
                )?;
                stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            };
            let mut batch_ids = BTreeSet::new();
            for (job_id, batch_id) in jobs {
                if let Some(batch_id) = batch_id {
                    batch_ids.insert(batch_id);
                }
                let (success, total): (i64, i64) = tx.query_row(
                    "SELECT COALESCE(SUM(CASE WHEN status = 'success' THEN 1 ELSE 0 END), 0),
                            COUNT(*)
                       FROM collect_job_items
                      WHERE job_id = ?1",
                    params![job_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                let status = if success > 0 {
                    if success == total {
                        JobStatus::Succeeded
                    } else {
                        JobStatus::Partial
                    }
                } else {
                    JobStatus::Failed
                };
                let error_code =
                    (!matches!(status, JobStatus::Succeeded)).then_some("server_restart");
                tx.execute(
                    "UPDATE collect_jobs
                        SET status = ?2,
                            error_code = ?3,
                            finished_at_ms = ?4
                      WHERE id = ?1",
                    params![job_id, status.as_str(), error_code, now_ms],
                )?;
            }
            tx.commit()?;
            Ok(batch_ids.into_iter().collect())
        })
    }

    /// Cancel one batch and its active jobs.
    ///
    /// Only a queued or running batch can be canceled.
    pub fn cancel_collect_batch(&self, batch_id: i64, now_ms: i64) -> Result<()> {
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let status: Option<String> = tx
                .query_row(
                    "SELECT status FROM collect_batches WHERE id = ?1",
                    params![batch_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(status) = status else {
                bail!("批次 {batch_id} 不存在");
            };
            if status != "queued" && status != "running" {
                bail!("批次 {batch_id} 状态为 {status}，不能取消");
            }
            tx.execute(
                "UPDATE collect_jobs
                    SET status = 'canceled', finished_at_ms = ?2
                  WHERE batch_id = ?1 AND status IN ('queued', 'delivered')",
                params![batch_id, now_ms],
            )?;
            tx.execute(
                "UPDATE collect_batches
                    SET status = 'canceled',
                        finished_at_ms = COALESCE(finished_at_ms, ?2)
                  WHERE id = ?1",
                params![batch_id, now_ms],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    pub fn collect_batch(&self, id: i64) -> Result<Option<CollectBatch>> {
        self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT * FROM collect_batches WHERE id = ?1",
                    params![id],
                    map_collect_batch,
                )
                .optional()?)
        })
    }

    /// List batches, newest first.
    pub fn list_collect_batches(&self, limit: usize) -> Result<Vec<CollectBatch>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT * FROM collect_batches
                  ORDER BY created_at_ms DESC, id DESC
                  LIMIT ?1",
            )?;
            let rows = stmt
                .query_map(params![limit as i64], map_collect_batch)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    /// List one page of batches, newest first.
    pub fn list_collect_batches_page(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<CollectBatch>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT * FROM collect_batches
                  ORDER BY created_at_ms DESC, id DESC
                  LIMIT ?1 OFFSET ?2",
            )?;
            let rows = stmt
                .query_map(params![limit as i64, offset as i64], map_collect_batch)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    /// Count all batches.
    pub fn count_collect_batches(&self) -> Result<i64> {
        self.with_conn(|conn| {
            Ok(conn.query_row("SELECT COUNT(*) FROM collect_batches", [], |row| row.get(0))?)
        })
    }

    /// List the distinct client ids of one batch, ascending.
    pub fn collect_batch_job_client_ids(&self, batch_id: i64) -> Result<Vec<i64>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT client_id FROM collect_jobs
                  WHERE batch_id = ?1
                  ORDER BY client_id",
            )?;
            let rows = stmt
                .query_map(params![batch_id], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    /// List the jobs of one batch, ordered by client id.
    pub fn collect_batch_jobs(&self, batch_id: i64) -> Result<Vec<CollectJob>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT * FROM collect_jobs
                  WHERE batch_id = ?1
                  ORDER BY client_id",
            )?;
            let rows = stmt
                .query_map(params![batch_id], map_collect_job)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    /// List the items of one job.
    pub fn collect_job_items(&self, job_id: i64) -> Result<Vec<CollectJobItem>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT * FROM collect_job_items
                  WHERE job_id = ?1
                  ORDER BY id",
            )?;
            let rows = stmt
                .query_map(params![job_id], map_collect_job_item)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    /// Find one job by its public UID.
    pub fn collect_job_by_uid(&self, job_uid: &str) -> Result<Option<CollectJob>> {
        self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT * FROM collect_jobs WHERE job_uid = ?1",
                    params![job_uid],
                    map_collect_job,
                )
                .optional()?)
        })
    }

    /// Insert one job item only when the subscription has no row yet.
    ///
    /// An existing row never changes. The function returns the stored row.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_collect_job_item_if_absent(
        &self,
        job_id: i64,
        name: &str,
        status: ItemStatus,
        models: &[String],
        error_code: Option<&str>,
        now_ms: i64,
    ) -> Result<CollectJobItem> {
        let models = serde_json::to_string(models)?;
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO collect_job_items
                    (job_id, name, status, models, error_code, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(job_id, name) DO NOTHING",
                params![job_id, name, status.as_str(), models, error_code, now_ms],
            )?;
            conn.query_row(
                "SELECT * FROM collect_job_items
                  WHERE job_id = ?1 AND name = ?2",
                params![job_id, name],
                map_collect_job_item,
            )
            .map_err(Into::into)
        })
    }

    /// Set the final job status and finished time.
    ///
    /// The error code stays NULL.
    pub fn finish_collect_job(
        &self,
        job_id: i64,
        status: JobStatus,
        now_ms: i64,
    ) -> Result<CollectJob> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE collect_jobs
                    SET status = ?2, finished_at_ms = ?3
                  WHERE id = ?1",
                params![job_id, status.as_str(), now_ms],
            )?;
            conn.query_row(
                "SELECT * FROM collect_jobs WHERE id = ?1",
                params![job_id],
                map_collect_job,
            )
            .map_err(Into::into)
        })
    }

    /// Record the last result of one client.
    ///
    /// A success clears the error fields and sets `last_success_ms`.
    /// A failure stores the error code and clears `last_error`.
    pub fn set_collect_client_result(
        &self,
        client_id: i64,
        success: bool,
        error_code: Option<&str>,
        now_ms: i64,
    ) -> Result<()> {
        self.with_conn(|conn| {
            if success {
                conn.execute(
                    "UPDATE collect_clients
                        SET last_success_ms = ?2,
                            last_error_code = NULL,
                            last_error = NULL
                      WHERE id = ?1",
                    params![client_id, now_ms],
                )?;
            } else {
                conn.execute(
                    "UPDATE collect_clients
                        SET last_error_code = ?2, last_error = NULL
                      WHERE id = ?1",
                    params![client_id, error_code],
                )?;
            }
            Ok(())
        })
    }

    /// Ingest one key and write the matching job item.
    ///
    /// The item uses the server snapshot subscription and models. An existing item
    /// for the subscription returns unchanged and does not ingest again.
    pub fn ingest_collect_item(
        &self,
        job_id: i64,
        snapshot: &RequestedSubscription,
        key: &str,
        now_ms: i64,
    ) -> Result<CollectJobItem> {
        let name = snapshot.name.as_str();
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if let Some(existing) = tx
                .query_row(
                    "SELECT * FROM collect_job_items
                      WHERE job_id = ?1 AND name = ?2",
                    params![job_id, name],
                    map_collect_job_item,
                )
                .optional()?
            {
                tx.commit()?;
                return Ok(existing);
            }

            let input = NormalizedIngest {
                key: key.to_string(),
                subscription: snapshot.name.clone(),
                models: snapshot.models.clone(),
            };
            let outcome = crate::store::ingest_key_tx(&tx, input, now_ms)?;
            let models = serde_json::to_string(&snapshot.models)?;
            tx.execute(
                "INSERT INTO collect_job_items
                    (job_id, name, status, key_fingerprint, api_key_id,
                     replaced_api_key_id, models, created_at_ms)
                 VALUES (?1, ?2, 'success', ?3, ?4, ?5, ?6, ?7)",
                params![
                    job_id,
                    name,
                    fingerprint(key),
                    outcome.record.id,
                    outcome.replaced.as_ref().map(|replaced| replaced.id),
                    models,
                    now_ms,
                ],
            )?;
            let id = tx.last_insert_rowid();
            let row = tx.query_row(
                "SELECT * FROM collect_job_items WHERE id = ?1",
                params![id],
                map_collect_job_item,
            )?;
            tx.commit()?;
            Ok(row)
        })
    }

    /// Attach one push run to a batch. Status does not change.
    pub fn set_collect_batch_push_run(&self, batch_id: i64, push_run_id: i64) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE collect_batches SET push_run_id = ?2 WHERE id = ?1",
                params![batch_id, push_run_id],
            )?;
            Ok(())
        })
    }

    /// Insert one collect event and return the stored row.
    pub fn insert_collect_event(&self, event: &NewCollectEvent) -> Result<CollectEvent> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO collect_events
                    (at_ms, actor, kind, severity, client_id, batch_id, job_id, detail)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    event.at_ms,
                    event.actor,
                    event.kind,
                    event.severity,
                    event.client_id,
                    event.batch_id,
                    event.job_id,
                    event.detail,
                ],
            )?;
            let id = conn.last_insert_rowid();
            conn.query_row(
                "SELECT * FROM collect_events WHERE id = ?1",
                params![id],
                map_collect_event,
            )
            .map_err(Into::into)
        })
    }

    /// List events, newest first.
    pub fn list_collect_events(&self, limit: usize) -> Result<Vec<CollectEvent>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT * FROM collect_events
                  ORDER BY at_ms DESC, id DESC
                  LIMIT ?1",
            )?;
            let rows = stmt
                .query_map(params![limit as i64], map_collect_event)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    /// List scheduled batch templates.
    pub fn list_collect_batch_schedules(&self) -> Result<Vec<CollectBatchSchedule>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare("SELECT * FROM collect_batch_schedules ORDER BY id")?;
            let rows = stmt
                .query_map([], map_collect_batch_schedule)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    /// Find one scheduled batch template.
    pub fn collect_batch_schedule(&self, id: i64) -> Result<Option<CollectBatchSchedule>> {
        self.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT * FROM collect_batch_schedules WHERE id = ?1",
                    params![id],
                    map_collect_batch_schedule,
                )
                .optional()?)
        })
    }

    /// Insert one scheduled batch template.
    pub fn create_collect_batch_schedule(
        &self,
        input: &NewCollectBatchSchedule,
        now_ms: i64,
    ) -> Result<CollectBatchSchedule> {
        let client_ids = serde_json::to_string(&input.client_ids)?;
        let subscription_names = input
            .subscription_names
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO collect_batch_schedules
                    (label, client_ids, subscription_names, subscription_timeout_ms, budget_ms,
                     job_deadline_secs, expression, enabled, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
                params![
                    input.label,
                    client_ids,
                    subscription_names,
                    input.subscription_timeout_ms as i64,
                    input.budget_ms as i64,
                    input.job_deadline_secs as i64,
                    input.expression,
                    i64::from(input.enabled),
                    now_ms,
                ],
            )?;
            let id = conn.last_insert_rowid();
            conn.query_row(
                "SELECT * FROM collect_batch_schedules WHERE id = ?1",
                params![id],
                map_collect_batch_schedule,
            )
            .map_err(Into::into)
        })
    }

    /// Replace the mutable fields of one scheduled batch template.
    pub fn update_collect_batch_schedule(
        &self,
        id: i64,
        input: &NewCollectBatchSchedule,
        now_ms: i64,
    ) -> Result<Option<CollectBatchSchedule>> {
        let client_ids = serde_json::to_string(&input.client_ids)?;
        let subscription_names = input
            .subscription_names
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        self.with_conn(|conn| {
            let changed = conn.execute(
                "UPDATE collect_batch_schedules
                    SET label = ?2, client_ids = ?3, subscription_names = ?4,
                        subscription_timeout_ms = ?5, budget_ms = ?6, job_deadline_secs = ?7,
                        expression = ?8, enabled = ?9, updated_at_ms = ?10
                  WHERE id = ?1",
                params![
                    id,
                    input.label,
                    client_ids,
                    subscription_names,
                    input.subscription_timeout_ms as i64,
                    input.budget_ms as i64,
                    input.job_deadline_secs as i64,
                    input.expression,
                    i64::from(input.enabled),
                    now_ms,
                ],
            )?;
            if changed == 0 {
                return Ok(None);
            }
            Ok(conn
                .query_row(
                    "SELECT * FROM collect_batch_schedules WHERE id = ?1",
                    params![id],
                    map_collect_batch_schedule,
                )
                .optional()?)
        })
    }

    /// Delete one scheduled batch template.
    pub fn delete_collect_batch_schedule(&self, id: i64) -> Result<bool> {
        self.with_conn(|conn| {
            let changed = conn.execute(
                "DELETE FROM collect_batch_schedules WHERE id = ?1",
                params![id],
            )?;
            Ok(changed > 0)
        })
    }

    /// Record one successful scheduled batch.
    pub fn mark_collect_batch_schedule_run(
        &self,
        id: i64,
        batch_id: i64,
        now_ms: i64,
    ) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE collect_batch_schedules
                    SET last_batch_id = ?2, last_run_ms = ?3
                  WHERE id = ?1",
                params![id, batch_id, now_ms],
            )?;
            Ok(())
        })
    }

    /// Record one skipped scheduled occurrence.
    pub fn mark_collect_batch_schedule_skipped(
        &self,
        id: i64,
        reason: &str,
        now_ms: i64,
    ) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE collect_batch_schedules
                    SET last_skipped_at_ms = ?2, last_skip_reason = ?3
                  WHERE id = ?1",
                params![id, now_ms, reason],
            )?;
            Ok(())
        })
    }
}

/// Build a new job UID.
///
/// The format is `job_` plus 16 lowercase hex characters.
pub(crate) fn new_job_uid() -> String {
    format!("job_{:016x}", rand::random::<u64>())
}

/// Build a short key fingerprint.
///
/// The value is the first 8 hex characters of the SHA-256 token hash.
/// Never store the full key in a collect table.
fn fingerprint(key: &str) -> String {
    crate::credentials::hash_token(key)
        .chars()
        .take(8)
        .collect()
}

fn get_u64(row: &rusqlite::Row<'_>, name: &str) -> rusqlite::Result<u64> {
    let value: i64 = row.get(name)?;
    Ok(value.max(0) as u64)
}

fn map_collect_batch_schedule(row: &rusqlite::Row<'_>) -> rusqlite::Result<CollectBatchSchedule> {
    let client_ids: String = row.get("client_ids")?;
    let subscription_names: Option<String> = row.get("subscription_names")?;
    Ok(CollectBatchSchedule {
        id: row.get("id")?,
        label: row.get("label")?,
        client_ids: serde_json::from_str(&client_ids).unwrap_or_default(),
        subscription_names: subscription_names
            .map(|raw| serde_json::from_str(&raw).unwrap_or_default()),
        subscription_timeout_ms: get_u64(row, "subscription_timeout_ms")?,
        budget_ms: get_u64(row, "budget_ms")?,
        job_deadline_secs: get_u64(row, "job_deadline_secs")?,
        expression: row.get("expression")?,
        enabled: row.get("enabled")?,
        last_batch_id: row.get("last_batch_id")?,
        last_run_ms: row.get("last_run_ms")?,
        last_skipped_at_ms: row.get("last_skipped_at_ms")?,
        last_skip_reason: row.get("last_skip_reason")?,
        created_at_ms: row.get("created_at_ms")?,
        updated_at_ms: row.get("updated_at_ms")?,
    })
}

fn map_collect_batch(row: &rusqlite::Row<'_>) -> rusqlite::Result<CollectBatch> {
    let trigger: String = row.get("trigger")?;
    let status: String = row.get("status")?;
    Ok(CollectBatch {
        id: row.get("id")?,
        label: row.get("label")?,
        trigger: CollectTrigger::parse(&trigger).unwrap_or(CollectTrigger::Manual),
        status: BatchStatus::parse(&status).unwrap_or(BatchStatus::Failed),
        parent_batch_id: row.get("parent_batch_id")?,
        schedule_id: row.get("schedule_id")?,
        requested_by: row.get("requested_by")?,
        clients_total: row.get("clients_total")?,
        clients_ok: row.get("clients_ok")?,
        clients_failed: row.get("clients_failed")?,
        clients_skipped: row.get("clients_skipped")?,
        subscription_timeout_ms: get_u64(row, "subscription_timeout_ms")?,
        budget_ms: get_u64(row, "budget_ms")?,
        job_deadline_secs: get_u64(row, "job_deadline_secs")?,
        created_at_ms: row.get("created_at_ms")?,
        started_at_ms: row.get("started_at_ms")?,
        finished_at_ms: row.get("finished_at_ms")?,
        push_run_id: row.get("push_run_id")?,
        note: row.get("note")?,
    })
}

fn map_collect_job(row: &rusqlite::Row<'_>) -> rusqlite::Result<CollectJob> {
    let trigger: String = row.get("trigger")?;
    let status: String = row.get("status")?;
    Ok(CollectJob {
        id: row.get("id")?,
        job_uid: row.get("job_uid")?,
        batch_id: row.get("batch_id")?,
        client_id: row.get("client_id")?,
        trigger: CollectTrigger::parse(&trigger).unwrap_or(CollectTrigger::Manual),
        status: JobStatus::parse(&status).unwrap_or(JobStatus::Failed),
        requested_subscriptions: parse_requested_subscriptions(
            row.get("requested_subscriptions")?,
        )?,
        attempt: row.get("attempt")?,
        budget_ms: get_u64(row, "budget_ms")?,
        created_at_ms: row.get("created_at_ms")?,
        delivered_at_ms: row.get("delivered_at_ms")?,
        deadline_at_ms: row.get("deadline_at_ms")?,
        finished_at_ms: row.get("finished_at_ms")?,
        error_code: row.get("error_code")?,
        error: row.get("error")?,
    })
}

fn map_collect_job_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<CollectJobItem> {
    let status: String = row.get("status")?;
    Ok(CollectJobItem {
        id: row.get("id")?,
        job_id: row.get("job_id")?,
        name: row.get("name")?,
        status: ItemStatus::parse(&status).unwrap_or(ItemStatus::Failed),
        key_fingerprint: row.get("key_fingerprint")?,
        api_key_id: row.get("api_key_id")?,
        replaced_api_key_id: row.get("replaced_api_key_id")?,
        models: parse_json_string_list(row.get("models")?)?,
        error_code: row.get("error_code")?,
        error: row.get("error")?,
        duration_ms: row.get("duration_ms")?,
        created_at_ms: row.get("created_at_ms")?,
    })
}

fn map_collect_event(row: &rusqlite::Row<'_>) -> rusqlite::Result<CollectEvent> {
    Ok(CollectEvent {
        id: row.get("id")?,
        at_ms: row.get("at_ms")?,
        actor: row.get("actor")?,
        kind: row.get("kind")?,
        severity: row.get("severity")?,
        client_id: row.get("client_id")?,
        batch_id: row.get("batch_id")?,
        job_id: row.get("job_id")?,
        detail: row.get("detail")?,
    })
}

fn map_collect_subscription(row: &rusqlite::Row<'_>) -> rusqlite::Result<CollectSubscription> {
    Ok(CollectSubscription {
        id: row.get("id")?,
        client_id: row.get("client_id")?,
        name: row.get("name")?,
        models: parse_json_string_list(row.get("models")?)?,
        enabled: row.get("enabled")?,
        available: row.get("available")?,
        last_seen_ms: row.get("last_seen_ms")?,
        created_at_ms: row.get("created_at_ms")?,
        updated_at_ms: row.get("updated_at_ms")?,
    })
}

/// Convert a nullable JSON text column into a string list.
///
/// NULL and blank text become an empty list.
fn parse_json_string_list(raw: Option<String>) -> rusqlite::Result<Vec<String>> {
    match raw {
        None => Ok(Vec::new()),
        Some(raw) if raw.trim().is_empty() => Ok(Vec::new()),
        Some(raw) => serde_json::from_str(&raw).map_err(|err| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(err))
        }),
    }
}

/// Convert a nullable JSON text column into a requested subscription list.
///
/// NULL, blank text, and invalid JSON become an empty list.
fn parse_requested_subscriptions(
    raw: Option<String>,
) -> rusqlite::Result<Vec<RequestedSubscription>> {
    match raw {
        None => Ok(Vec::new()),
        Some(raw) if raw.trim().is_empty() => Ok(Vec::new()),
        Some(raw) => Ok(serde_json::from_str(&raw).unwrap_or_default()),
    }
}

fn map_collect_client(row: &rusqlite::Row<'_>) -> rusqlite::Result<CollectClient> {
    let status: String = row.get("status")?;
    Ok(CollectClient {
        id: row.get("id")?,
        slug: row.get("slug")?,
        name: row.get("name")?,
        // Fail closed if an unknown status ever reaches storage.
        status: ClientStatus::parse(&status).unwrap_or(ClientStatus::Revoked),
        agent_version: row.get("agent_version")?,
        last_seen_ms: row.get("last_seen_ms")?,
        last_success_ms: row.get("last_success_ms")?,
        last_error_code: row.get("last_error_code")?,
        last_error: row.get("last_error")?,
        created_at_ms: row.get("created_at_ms")?,
        updated_at_ms: row.get("updated_at_ms")?,
        revoked_at_ms: row.get("revoked_at_ms")?,
    })
}

fn map_collect_client_auth(row: &rusqlite::Row<'_>) -> rusqlite::Result<CollectClientAuth> {
    Ok(CollectClientAuth {
        client: map_collect_client(row)?,
        token_hash: row.get("token_hash")?,
    })
}
