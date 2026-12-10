use anyhow::{Result, bail};

use crate::collect::model::{ClientStatus, CollectClient};
use crate::collect::subscription::validate_client_slug;
use crate::credentials::{generate_token, hash_token, verify_token};
use crate::store::Db;

/// Input values that create one collect client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCollectClient {
    pub slug: String,
    pub name: String,
}

/// Create one client and return the plaintext token exactly once.
pub fn create_client(
    db: &Db,
    input: &NewCollectClient,
    now_ms: i64,
) -> Result<(CollectClient, String)> {
    create_client_with_subscriptions(db, input, &[], now_ms)
}

/// Create one client with optional pre-declared subscriptions.
///
/// Pre-declared subscriptions are disabled and unavailable until the client reports
/// them for the first time.
pub fn create_client_with_subscriptions(
    db: &Db,
    input: &NewCollectClient,
    subscription_names: &[String],
    now_ms: i64,
) -> Result<(CollectClient, String)> {
    validate_client_slug(&input.slug)?;
    let token = generate_token();
    let token_hash = hash_token(&token);
    let client = db.create_collect_client_with_subscriptions(
        &input.slug,
        &input.name,
        &token_hash,
        subscription_names,
        now_ms,
    )?;
    Ok((client, token))
}

/// Find the client that owns this token.
///
/// `Active` and `Disabled` clients authenticate. `Revoked` clients and
/// unknown tokens return `None`.
pub fn authenticate(db: &Db, token: &str) -> Result<Option<CollectClient>> {
    let token_hash = hash_token(token);
    let Some(auth) = db.collect_client_auth_by_token_hash(&token_hash)? else {
        return Ok(None);
    };
    if !verify_token(Some(&token_hash), &auth.token_hash) {
        return Ok(None);
    }
    match auth.client.status {
        ClientStatus::Active | ClientStatus::Disabled => Ok(Some(auth.client)),
        ClientStatus::Revoked => Ok(None),
    }
}

/// Replace the token of one client and return the new plaintext token once.
pub fn rotate_token(db: &Db, client_id: i64, now_ms: i64) -> Result<String> {
    let token = generate_token();
    let token_hash = hash_token(&token);
    if !db.rotate_collect_client_token(client_id, &token_hash, now_ms)? {
        bail!("客户端 {client_id} 不存在");
    }
    Ok(token)
}

/// Revoke one client. The old token stops authentication immediately.
pub fn revoke_client(db: &Db, client_id: i64, now_ms: i64) -> Result<()> {
    if !db.set_collect_client_status(client_id, ClientStatus::Revoked, now_ms)? {
        bail!("客户端 {client_id} 不存在");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collect::model::ClientStatus;
    use crate::credentials::hash_token;

    fn new_client(slug: &str, name: &str) -> NewCollectClient {
        NewCollectClient {
            slug: slug.into(),
            name: name.into(),
        }
    }

    #[test]
    fn create_client_stores_only_hash_and_returns_token_once() {
        let db = Db::in_memory().unwrap();
        let (client, token) = create_client(&db, &new_client("cli_a", "A"), 100).unwrap();
        assert_eq!(client.slug, "cli_a");
        assert_eq!(token.len(), 64);
        assert!(
            db.collect_client_auth_by_token_hash(&hash_token(&token))
                .unwrap()
                .is_some()
        );
        assert!(
            !serde_json::to_string(&client)
                .unwrap()
                .contains("token_hash")
        );
    }

    #[test]
    fn authenticate_returns_active_and_disabled_but_not_revoked() {
        let db = Db::in_memory().unwrap();
        let (client, token) = create_client(&db, &new_client("cli_a", "A"), 100).unwrap();
        assert!(authenticate(&db, &token).unwrap().is_some());
        db.set_collect_client_status(client.id, ClientStatus::Disabled, 150)
            .unwrap();
        assert!(authenticate(&db, &token).unwrap().is_some());
        revoke_client(&db, client.id, 200).unwrap();
        assert!(authenticate(&db, &token).unwrap().is_none());
        assert!(authenticate(&db, "bad").unwrap().is_none());
    }

    #[test]
    fn rotate_invalidates_old_token() {
        let db = Db::in_memory().unwrap();
        let (client, old) = create_client(&db, &new_client("cli_a", "A"), 100).unwrap();
        let new = rotate_token(&db, client.id, 200).unwrap();
        assert!(authenticate(&db, &old).unwrap().is_none());
        assert!(authenticate(&db, &new).unwrap().is_some());
    }

    #[test]
    fn create_client_rejects_invalid_slugs() {
        let db = Db::in_memory().unwrap();
        for (index, slug) in [
            "",
            "Upper",
            "-leading",
            "white space",
            "工具",
            &"a".repeat(33),
        ]
        .iter()
        .enumerate()
        {
            let name = format!("A{index}");
            assert!(
                create_client(&db, &new_client(slug, &name), 100).is_err(),
                "slug {slug:?} must be rejected"
            );
        }
        assert!(create_client(&db, &new_client(&"a".repeat(32), "ok"), 100).is_ok());
    }

    #[test]
    fn touch_seen_records_first_poll_and_throttles_updates() {
        let db = Db::in_memory().unwrap();
        let (client, _) = create_client(&db, &new_client("cli_a", "A"), 100).unwrap();

        assert!(db.touch_collect_client_seen(client.id, 200).unwrap());
        assert_eq!(
            db.collect_client_by_slug("cli_a")
                .unwrap()
                .unwrap()
                .last_seen_ms,
            Some(200)
        );

        assert!(!db.touch_collect_client_seen(client.id, 5_200).unwrap());
        assert_eq!(
            db.collect_client_by_slug("cli_a")
                .unwrap()
                .unwrap()
                .last_seen_ms,
            Some(200)
        );

        assert!(db.touch_collect_client_seen(client.id, 5_201).unwrap());
        assert_eq!(
            db.collect_client_by_slug("cli_a")
                .unwrap()
                .unwrap()
                .last_seen_ms,
            Some(5_201)
        );
    }

    #[test]
    fn invalid_predeclared_subscription_rolls_back_client() {
        let db = Db::in_memory().unwrap();
        let error = create_client_with_subscriptions(
            &db,
            &new_client("cli_bad", "Bad"),
            &["bad/key".into()],
            100,
        )
        .unwrap_err();
        assert!(error.to_string().contains("订阅名称"));
        assert!(db.collect_client_by_slug("cli_bad").unwrap().is_none());
    }

    #[test]
    fn touch_success_records_last_success_time() {
        let db = Db::in_memory().unwrap();
        let (client, _) = create_client(&db, &new_client("cli_a", "A"), 100).unwrap();
        assert!(db.touch_collect_client_success(client.id, 300).unwrap());
        let stored = db.collect_client_by_slug("cli_a").unwrap().unwrap();
        assert_eq!(stored.last_success_ms, Some(300));
        assert_eq!(stored.last_seen_ms, None);
    }
}
