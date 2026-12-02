use anyhow::{Result, anyhow, bail};
use rusqlite::{OptionalExtension, TransactionBehavior, params};

use crate::collect::model::{ClientStatus, CollectClient, CollectClientAuth, CollectSource};
use crate::collect::source::{
    CollectSourcePatch, default_ingest_source, validate_ingest_source, validate_source_key,
};
use crate::store::Db;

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
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO collect_clients
                    (slug, name, token_hash, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?4)",
                params![slug, name, token_hash, now_ms],
            )?;
            let id = conn.last_insert_rowid();
            conn.query_row(
                "SELECT * FROM collect_clients WHERE id = ?1",
                params![id],
                map_collect_client,
            )
            .map_err(Into::into)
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

    /// Record the sources that one client reported.
    ///
    /// A new source starts disabled and available. An existing source becomes
    /// available again. The stored `ingest_source` and `models` do not change.
    pub fn upsert_collect_sources(
        &self,
        client_id: i64,
        source_keys: &[String],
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
            for source_key in source_keys {
                validate_source_key(source_key)?;
                let ingest_source = default_ingest_source(&slug, source_key);
                tx.execute(
                    "INSERT INTO collect_sources
                        (client_id, source_key, kind, ingest_source,
                         models, reported_models, enabled, available,
                         last_seen_ms, created_at_ms, updated_at_ms)
                     VALUES (?1, ?2, 'unknown', ?3, NULL, NULL, 0, 1, ?4, ?4, ?4)
                     ON CONFLICT(client_id, source_key) DO UPDATE SET
                        available = 1,
                        last_seen_ms = excluded.last_seen_ms,
                        updated_at_ms = excluded.updated_at_ms",
                    params![client_id, source_key, ingest_source, now_ms],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    /// Mark the sources that the client did not report as unavailable.
    ///
    /// An empty report marks all sources of the client unavailable.
    pub fn mark_collect_sources_missing(
        &self,
        client_id: i64,
        present_source_keys: &[String],
        now_ms: i64,
    ) -> Result<()> {
        self.with_conn(|conn| {
            if present_source_keys.is_empty() {
                conn.execute(
                    "UPDATE collect_sources
                        SET available = 0, updated_at_ms = ?2
                      WHERE client_id = ?1",
                    params![client_id, now_ms],
                )?;
                return Ok(());
            }

            let placeholders = vec!["?"; present_source_keys.len()].join(",");
            let sql = format!(
                "UPDATE collect_sources
                    SET available = 0, updated_at_ms = ?1
                  WHERE client_id = ?2 AND source_key NOT IN ({placeholders})"
            );
            let mut args: Vec<&dyn rusqlite::ToSql> = vec![&now_ms, &client_id];
            args.extend(
                present_source_keys
                    .iter()
                    .map(|key| key as &dyn rusqlite::ToSql),
            );
            conn.execute(&sql, args.as_slice())?;
            Ok(())
        })
    }

    /// Mark every source of one client unavailable.
    pub fn mark_all_collect_sources_unavailable(&self, client_id: i64, now_ms: i64) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE collect_sources
                    SET available = 0, updated_at_ms = ?2
                  WHERE client_id = ?1",
                params![client_id, now_ms],
            )?;
            Ok(())
        })
    }

    /// List the sources of one client, ordered by source key.
    pub fn list_collect_sources(&self, client_id: i64) -> Result<Vec<CollectSource>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT * FROM collect_sources
                  WHERE client_id = ?1
                  ORDER BY source_key",
            )?;
            let rows = stmt
                .query_map(params![client_id], map_collect_source)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    /// Apply one partial source update.
    ///
    /// A source cannot be enabled while its final model list is empty. The
    /// final `ingest_source` must keep the `<slug>/` prefix.
    pub fn update_collect_source(
        &self,
        client_id: i64,
        source_key: &str,
        patch: &CollectSourcePatch,
        now_ms: i64,
    ) -> Result<()> {
        validate_source_key(source_key)?;
        self.with_conn(|conn| {
            let slug: Option<String> = conn
                .query_row(
                    "SELECT slug FROM collect_clients WHERE id = ?1",
                    params![client_id],
                    |row| row.get(0),
                )
                .optional()?;
            let slug = slug.ok_or_else(|| anyhow!("客户端 {client_id} 不存在"))?;

            let existing: Option<CollectSource> = conn
                .query_row(
                    "SELECT * FROM collect_sources
                      WHERE client_id = ?1 AND source_key = ?2",
                    params![client_id, source_key],
                    map_collect_source,
                )
                .optional()?;
            let existing = existing.ok_or_else(|| anyhow!("来源 {source_key} 不存在"))?;

            let enabled = patch.enabled.unwrap_or(existing.enabled);
            let ingest_source = patch
                .ingest_source
                .clone()
                .unwrap_or(existing.ingest_source);
            let models = patch.models.clone().unwrap_or(existing.models);

            validate_ingest_source(&slug, &ingest_source)?;
            if enabled && models.is_empty() {
                bail!("启用来源前必须设置至少一个模型");
            }
            let models_json = serde_json::to_string(&models)?;
            conn.execute(
                "UPDATE collect_sources
                    SET enabled = ?3,
                        ingest_source = ?4,
                        models = ?5,
                        updated_at_ms = ?6
                  WHERE client_id = ?1 AND source_key = ?2",
                params![
                    client_id,
                    source_key,
                    enabled,
                    ingest_source,
                    models_json,
                    now_ms
                ],
            )?;
            Ok(())
        })
    }
}

fn map_collect_source(row: &rusqlite::Row<'_>) -> rusqlite::Result<CollectSource> {
    Ok(CollectSource {
        id: row.get("id")?,
        client_id: row.get("client_id")?,
        source_key: row.get("source_key")?,
        kind: row.get("kind")?,
        ingest_source: row.get("ingest_source")?,
        models: parse_json_string_list(row.get("models")?)?,
        reported_models: parse_json_string_list(row.get("reported_models")?)?,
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

fn map_collect_client(row: &rusqlite::Row<'_>) -> rusqlite::Result<CollectClient> {
    let status: String = row.get("status")?;
    Ok(CollectClient {
        id: row.get("id")?,
        slug: row.get("slug")?,
        name: row.get("name")?,
        // Fail closed if an unknown status ever reaches storage.
        status: ClientStatus::parse(&status).unwrap_or(ClientStatus::Revoked),
        agent_version: row.get("agent_version")?,
        poll_interval_secs: row.get("poll_interval_secs")?,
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
