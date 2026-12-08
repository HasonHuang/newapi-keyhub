use anyhow::{Result, bail};

use crate::validation::{MAX_MODEL_LEN, MAX_MODELS};

/// One partial update of a subscription row.
///
/// `None` keeps the stored value. `Some` replaces it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectSubscriptionPatch {
    pub enabled: Option<bool>,
    pub ingest_subscription: Option<String>,
    pub models: Option<Vec<String>>,
}

/// Check one client slug.
///
/// The slug must match `^[a-z0-9][a-z0-9_-]{0,31}$`.
pub fn validate_client_slug(slug: &str) -> Result<()> {
    let bytes = slug.as_bytes();
    let valid_first = bytes
        .first()
        .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit());
    let valid_rest = bytes.get(1..).is_some_and(|rest| {
        rest.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-' || *byte == b'_'
        })
    });
    if !valid_first || !valid_rest || bytes.len() > 32 {
        bail!("客户端 slug 必须匹配 ^[a-z0-9][a-z0-9_-]{{0,31}}$");
    }
    Ok(())
}

/// Check one subscription key.
///
/// The key must match `^[A-Za-z0-9._-]{1,64}$` and must not contain `..`.
pub fn validate_subscription_key(key: &str) -> Result<()> {
    let valid_len = (1..=64).contains(&key.len());
    let valid_chars = key
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if !valid_len || !valid_chars || key.contains("..") {
        bail!("订阅标识必须匹配 ^[A-Za-z0-9._-]{{1,64}}$，且不能包含 `..`");
    }
    Ok(())
}

/// Check and clean one server-authoritative model list.
///
/// The list must contain at least one model and at most [`MAX_MODELS`].
/// Each model is trimmed. It must not be empty, must not contain control
/// characters, and must be at most [`MAX_MODEL_LEN`] characters. Duplicate
/// models are removed. The error text always contains `model`.
pub fn validate_subscription_models(models: &[String]) -> Result<Vec<String>> {
    if models.is_empty() {
        bail!("model must contain at least one model");
    }
    if models.len() > MAX_MODELS {
        bail!("model must contain at most {MAX_MODELS} models");
    }

    let mut cleaned = Vec::new();
    for value in models {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            bail!("model must not be empty");
        }
        if trimmed.chars().any(char::is_control) {
            bail!("model must not contain control characters");
        }
        if trimmed.chars().count() > MAX_MODEL_LEN {
            bail!("model must be at most {MAX_MODEL_LEN} characters");
        }
        if !cleaned.iter().any(|known| known == trimmed) {
            cleaned.push(trimmed.to_string());
        }
    }
    Ok(cleaned)
}

/// Build the default ingest subscription for one client subscription.
pub fn default_ingest_subscription(slug: &str, subscription_key: &str) -> String {
    format!("{slug}/{subscription_key}")
}

/// Check that one ingest subscription belongs to this client.
///
/// The prefix must be `<slug>/`. The suffix must pass
/// [`validate_subscription_key`].
pub fn validate_ingest_subscription(slug: &str, ingest_subscription: &str) -> Result<()> {
    let prefix = format!("{slug}/");
    let Some(suffix) = ingest_subscription.strip_prefix(&prefix) else {
        bail!("ingest_subscription 必须以前缀 `{slug}/` 开头");
    };
    validate_subscription_key(suffix)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collect::auth::{NewCollectClient, create_client};
    use crate::store::Db;

    fn client(db: &Db, slug: &str) -> crate::collect::model::CollectClient {
        let (client, _) = create_client(
            db,
            &NewCollectClient {
                slug: slug.into(),
                name: format!("N-{slug}"),
            },
            1,
        )
        .unwrap();
        client
    }

    #[test]
    fn first_report_creates_disabled_subscriptions() {
        let db = Db::in_memory().unwrap();
        let (client, _) = create_client(
            &db,
            &NewCollectClient {
                slug: "cli_a".into(),
                name: "A".into(),
            },
            1,
        )
        .unwrap();
        db.upsert_collect_subscriptions(client.id, &["claude".into(), "codex".into()], 10)
            .unwrap();
        let rows = db.list_collect_subscriptions(client.id).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| !r.enabled && r.available));
        assert_eq!(
            rows.iter()
                .find(|r| r.subscription_key == "claude")
                .unwrap()
                .ingest_subscription,
            "cli_a/claude"
        );
    }

    #[test]
    fn missing_and_empty_subscriptions_update_availability() {
        let db = Db::in_memory().unwrap();
        let (client, _) = create_client(
            &db,
            &NewCollectClient {
                slug: "cli_a".into(),
                name: "A".into(),
            },
            1,
        )
        .unwrap();
        db.upsert_collect_subscriptions(client.id, &["a".into(), "b".into()], 10)
            .unwrap();
        db.mark_collect_subscriptions_missing(client.id, &["a".into()], 20)
            .unwrap();
        assert!(
            !db.list_collect_subscriptions(client.id)
                .unwrap()
                .iter()
                .find(|r| r.subscription_key == "b")
                .unwrap()
                .available
        );
        db.mark_all_collect_subscriptions_unavailable(client.id, 30)
            .unwrap();
        assert!(
            db.list_collect_subscriptions(client.id)
                .unwrap()
                .iter()
                .all(|r| !r.available)
        );
    }

    #[test]
    fn subscription_key_charset_is_restricted() {
        assert!(validate_subscription_key("claude-main").is_ok());
        assert!(validate_subscription_key("a/b").is_err());
        assert!(validate_subscription_key("a b").is_err());
        assert!(validate_subscription_key("../x").is_err());
        assert!(validate_ingest_subscription("cli_a", "cli_a/a/b").is_err());
    }

    #[test]
    fn enabling_subscription_requires_models() {
        let db = Db::in_memory().unwrap();
        let (client, _) = create_client(
            &db,
            &NewCollectClient {
                slug: "cli_a".into(),
                name: "A".into(),
            },
            1,
        )
        .unwrap();
        db.upsert_collect_subscriptions(client.id, &["a".into()], 10)
            .unwrap();
        assert!(
            db.update_collect_subscription(
                client.id,
                "a",
                &CollectSubscriptionPatch {
                    enabled: Some(true),
                    ingest_subscription: None,
                    models: None,
                },
                20
            )
            .is_err()
        );
    }

    #[test]
    fn validate_client_slug_uses_the_fixed_pattern() {
        assert!(validate_client_slug("cli_a").is_ok());
        assert!(validate_client_slug("cli_ab12").is_ok());
        assert!(validate_client_slug("a-b_c9").is_ok());
        assert!(validate_client_slug(&"a".repeat(32)).is_ok());
        assert!(validate_client_slug(&"a".repeat(33)).is_err());
        assert!(validate_client_slug("").is_err());
        assert!(validate_client_slug("Upper").is_err());
        assert!(validate_client_slug("_leading").is_err());
        assert!(validate_client_slug("-leading").is_err());
        assert!(validate_client_slug("white space").is_err());
        assert!(validate_client_slug("工具").is_err());
    }

    #[test]
    fn validate_subscription_key_accepts_dots_and_rejects_dotdot() {
        assert!(validate_subscription_key("A.b_c-9").is_ok());
        assert!(validate_subscription_key(&"a".repeat(64)).is_ok());
        assert!(validate_subscription_key(&"a".repeat(65)).is_err());
        assert!(validate_subscription_key("").is_err());
        assert!(validate_subscription_key("..").is_err());
        assert!(validate_subscription_key("a..b").is_err());
        assert!(validate_subscription_key("a\nb").is_err());
    }

    #[test]
    fn ingest_subscription_requires_the_client_prefix_and_safe_suffix() {
        assert!(validate_ingest_subscription("cli_a", "cli_a/claude-main").is_ok());
        assert!(validate_ingest_subscription("cli_a", "cli_a/").is_err());
        assert!(validate_ingest_subscription("cli_a", "cli_a2/claude-main").is_err());
        assert!(validate_ingest_subscription("cli_a", "/claude-main").is_err());
        assert!(validate_ingest_subscription("cli_a", "cli_a/../x").is_err());
        assert_eq!(
            default_ingest_subscription("cli_a", "claude-main"),
            "cli_a/claude-main"
        );
    }

    #[test]
    fn list_collect_subscriptions_is_ordered_and_maps_null_models_to_empty() {
        let db = Db::in_memory().unwrap();
        let client = client(&db, "cli_a");
        db.upsert_collect_subscriptions(client.id, &["b".into(), "a".into(), "c".into()], 10)
            .unwrap();
        let rows = db.list_collect_subscriptions(client.id).unwrap();
        let keys: Vec<&str> = rows
            .iter()
            .map(|row| row.subscription_key.as_str())
            .collect();
        assert_eq!(keys, ["a", "b", "c"]);
        assert!(rows.iter().all(|row| row.models.is_empty()));
        assert!(rows.iter().all(|row| row.reported_models.is_empty()));
        assert!(rows.iter().all(|row| row.kind == "unknown"));
    }

    #[test]
    fn mark_missing_with_empty_list_marks_every_subscription_unavailable() {
        let db = Db::in_memory().unwrap();
        let client = client(&db, "cli_a");
        db.upsert_collect_subscriptions(client.id, &["a".into(), "b".into()], 10)
            .unwrap();
        db.mark_collect_subscriptions_missing(client.id, &[], 20)
            .unwrap();
        assert!(
            db.list_collect_subscriptions(client.id)
                .unwrap()
                .iter()
                .all(|row| !row.available)
        );
    }

    #[test]
    fn update_enables_subscription_and_preserves_it_on_later_report() {
        let db = Db::in_memory().unwrap();
        let client = client(&db, "cli_a");
        db.upsert_collect_subscriptions(client.id, &["a".into()], 10)
            .unwrap();
        db.update_collect_subscription(
            client.id,
            "a",
            &CollectSubscriptionPatch {
                enabled: Some(true),
                ingest_subscription: Some("cli_a/custom".into()),
                models: Some(vec!["m1".into()]),
            },
            20,
        )
        .unwrap();

        db.upsert_collect_subscriptions(client.id, &["a".into()], 30)
            .unwrap();
        let row = db
            .list_collect_subscriptions(client.id)
            .unwrap()
            .into_iter()
            .find(|row| row.subscription_key == "a")
            .unwrap();
        assert!(row.enabled);
        assert_eq!(row.ingest_subscription, "cli_a/custom");
        assert_eq!(row.models, vec!["m1".to_string()]);
        assert_eq!(row.last_seen_ms, Some(30));
    }

    #[test]
    fn update_rejects_foreign_ingest_prefix() {
        let db = Db::in_memory().unwrap();
        let client = client(&db, "cli_a");
        db.upsert_collect_subscriptions(client.id, &["a".into()], 10)
            .unwrap();
        assert!(
            db.update_collect_subscription(
                client.id,
                "a",
                &CollectSubscriptionPatch {
                    enabled: Some(false),
                    ingest_subscription: Some("cli_b/a".into()),
                    models: None,
                },
                20
            )
            .is_err()
        );
    }

    #[test]
    fn update_unknown_subscription_is_an_error() {
        let db = Db::in_memory().unwrap();
        let client = client(&db, "cli_a");
        assert!(
            db.update_collect_subscription(
                client.id,
                "missing",
                &CollectSubscriptionPatch {
                    enabled: None,
                    ingest_subscription: None,
                    models: None,
                },
                20
            )
            .is_err()
        );
    }

    #[test]
    fn upsert_rejects_invalid_subscription_keys() {
        let db = Db::in_memory().unwrap();
        let client = client(&db, "cli_a");
        assert!(
            db.upsert_collect_subscriptions(client.id, &["a/b".into()], 10)
                .is_err()
        );
    }

    #[test]
    fn upsert_unknown_client_is_an_error() {
        let db = Db::in_memory().unwrap();
        assert!(
            db.upsert_collect_subscriptions(999, &["a".into()], 10)
                .is_err()
        );
    }
}
