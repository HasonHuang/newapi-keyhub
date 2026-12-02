use anyhow::Result;
use rusqlite::{OptionalExtension, params};

use crate::collect::model::{ClientStatus, CollectClient, CollectClientAuth};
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
