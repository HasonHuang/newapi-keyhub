use anyhow::{Result, bail};

use crate::validation::{MAX_MODEL_LEN, MAX_MODELS};

/// One partial update of a subscription row.
///
/// `None` keeps the stored value. `Some` replaces it.
/// A subscription name is immutable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectSubscriptionPatch {
    pub enabled: Option<bool>,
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

/// Check one local subscription name.
///
/// The name must match `^[A-Za-z0-9._-]{1,64}$` and must not contain `..`.
pub fn validate_subscription_local_name(name: &str) -> Result<()> {
    let valid_len = (1..=64).contains(&name.len());
    let valid_chars = name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if !valid_len || !valid_chars || name.contains("..") {
        bail!("订阅标识必须匹配 ^[A-Za-z0-9._-]{{1,64}}$，且不能包含 `..`");
    }
    Ok(())
}

/// Check one full subscription name.
///
/// The name must have the form `<client slug>/<local name>`.
pub fn validate_subscription_name(name: &str) -> Result<()> {
    let Some((slug, local)) = name.split_once('/') else {
        bail!("订阅名称必须符合 `客户端标识/订阅标识`");
    };
    if local.contains('/') {
        bail!("订阅名称只能包含一个 `/`");
    }
    validate_client_slug(slug)?;
    validate_subscription_local_name(local)?;
    if name.len() > 97 {
        bail!("订阅名称不能超过 97 个字符");
    }
    Ok(())
}

/// Check that one subscription name belongs to this client.
pub fn validate_owned_subscription_name(slug: &str, name: &str) -> Result<()> {
    let prefix = format!("{slug}/");
    let Some(local) = name.strip_prefix(&prefix) else {
        bail!("订阅名称必须以前缀 `{slug}/` 开头");
    };
    validate_subscription_local_name(local)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collect::auth::{NewCollectClient, create_client};
    use crate::collect::store::NewCollectBatchSchedule;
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
        db.upsert_collect_subscriptions(
            client.id,
            &["cli_a/claude".into(), "cli_a/codex".into()],
            10,
        )
        .unwrap();
        let rows = db.list_collect_subscriptions(client.id).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| !r.enabled && r.available));
        assert_eq!(rows[0].name, "cli_a/claude");
        assert_eq!(rows[1].name, "cli_a/codex");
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
        db.upsert_collect_subscriptions(client.id, &["cli_a/a".into(), "cli_a/b".into()], 10)
            .unwrap();
        db.mark_collect_subscriptions_missing(client.id, &["cli_a/a".into()], 20)
            .unwrap();
        let rows = db.list_collect_subscriptions(client.id).unwrap();
        assert!(rows.iter().find(|r| r.name == "cli_a/a").unwrap().available);
        assert!(!rows.iter().find(|r| r.name == "cli_a/b").unwrap().available);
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
    fn known_upsert_ignores_unknown_names() {
        let db = Db::in_memory().unwrap();
        let client = client(&db, "cli_a");
        db.upsert_collect_subscriptions(client.id, &["cli_a/a".into()], 10)
            .unwrap();
        db.mark_all_collect_subscriptions_unavailable(client.id, 20)
            .unwrap();

        db.upsert_known_collect_subscriptions(
            client.id,
            &["cli_a/a".into(), "cli_a/new".into()],
            30,
        )
        .unwrap();
        db.upsert_known_collect_subscriptions(client.id, &[], 40)
            .unwrap();

        let rows = db.list_collect_subscriptions(client.id).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "cli_a/a");
        assert!(rows[0].available);
        assert_eq!(rows[0].last_seen_ms, Some(30));
    }

    #[test]
    fn subscription_name_roundtrips_and_rejects_foreign_names() {
        assert!(validate_subscription_name("cli_a/a").is_ok());
        assert!(validate_subscription_name("cli_a/a.b-c_9").is_ok());
        assert!(validate_owned_subscription_name("cli_a", "cli_a/a").is_ok());
        assert!(validate_owned_subscription_name("cli_a", "cli_b/a").is_err());
        assert!(validate_subscription_name("a").is_err());
        assert!(validate_subscription_name("cli_a/a/b").is_err());
        assert!(validate_subscription_name("cli_a/").is_err());
        assert!(validate_subscription_name("cli_a/../x").is_err());
        assert!(validate_subscription_name("Upper/a").is_err());
        assert!(validate_subscription_name("cli_a/a b").is_err());
    }

    #[test]
    fn enabling_subscription_requires_models() {
        let db = Db::in_memory().unwrap();
        let client = client(&db, "cli_a");
        db.upsert_collect_subscriptions(client.id, &["cli_a/a".into()], 10)
            .unwrap();
        let subscription = db.list_collect_subscriptions(client.id).unwrap()[0].clone();
        assert!(
            db.update_collect_subscription(
                client.id,
                subscription.id,
                &CollectSubscriptionPatch {
                    enabled: Some(true),
                    models: None,
                },
                20
            )
            .is_err()
        );
    }

    #[test]
    fn add_and_delete_subscription() {
        let db = Db::in_memory().unwrap();
        let client = client(&db, "cli_a");
        let added = db
            .add_collect_subscription(
                client.id,
                "cli_a/claude",
                &["claude-sonnet".into()],
                false,
                10,
            )
            .unwrap();
        assert_eq!(added.name, "cli_a/claude");
        assert!(!added.available);
        assert!(!added.enabled);

        assert_eq!(db.list_collect_subscriptions(client.id).unwrap().len(), 1);
        assert!(db.delete_collect_subscription(client.id, added.id).unwrap());
        assert!(!db.delete_collect_subscription(client.id, added.id).unwrap());
        assert!(db.list_collect_subscriptions(client.id).unwrap().is_empty());
    }

    #[test]
    fn update_enables_subscription_and_preserves_it_on_later_report() {
        let db = Db::in_memory().unwrap();
        let client = client(&db, "cli_a");
        db.upsert_collect_subscriptions(client.id, &["cli_a/a".into()], 10)
            .unwrap();
        let subscription = db.list_collect_subscriptions(client.id).unwrap()[0].clone();
        db.update_collect_subscription(
            client.id,
            subscription.id,
            &CollectSubscriptionPatch {
                enabled: Some(true),
                models: Some(vec!["m1".into()]),
            },
            20,
        )
        .unwrap();

        db.upsert_collect_subscriptions(client.id, &["cli_a/a".into()], 30)
            .unwrap();
        let row = db.list_collect_subscriptions(client.id).unwrap()[0].clone();
        assert!(row.enabled);
        assert_eq!(row.name, "cli_a/a");
        assert_eq!(row.models, vec!["m1".to_string()]);
        assert_eq!(row.last_seen_ms, Some(30));
    }

    #[test]
    fn disabled_subscription_can_clear_models() {
        let db = Db::in_memory().unwrap();
        let client = client(&db, "cli_a");
        db.upsert_collect_subscriptions(client.id, &["cli_a/a".into()], 10)
            .unwrap();
        let subscription = db.list_collect_subscriptions(client.id).unwrap()[0].clone();
        db.update_collect_subscription(
            client.id,
            subscription.id,
            &CollectSubscriptionPatch {
                enabled: Some(true),
                models: Some(vec!["m1".into()]),
            },
            20,
        )
        .unwrap();
        db.update_collect_subscription(
            client.id,
            subscription.id,
            &CollectSubscriptionPatch {
                enabled: Some(false),
                models: Some(Vec::new()),
            },
            30,
        )
        .unwrap();
        let row = db.list_collect_subscriptions(client.id).unwrap()[0].clone();
        assert!(!row.enabled);
        assert!(row.models.is_empty());
    }

    #[test]
    fn update_unknown_subscription_is_an_error() {
        let db = Db::in_memory().unwrap();
        let client = client(&db, "cli_a");
        assert!(
            db.update_collect_subscription(
                client.id,
                999,
                &CollectSubscriptionPatch {
                    enabled: None,
                    models: None,
                },
                20
            )
            .is_err()
        );
    }

    #[test]
    fn upsert_rejects_foreign_subscription_names() {
        let db = Db::in_memory().unwrap();
        let client = client(&db, "cli_a");
        assert!(
            db.upsert_collect_subscriptions(client.id, &["cli_b/a".into()], 10)
                .is_err()
        );
    }

    #[test]
    fn upsert_unknown_client_is_an_error() {
        let db = Db::in_memory().unwrap();
        assert!(
            db.upsert_collect_subscriptions(999, &["cli_x/a".into()], 10)
                .is_err()
        );
    }

    #[test]
    fn delete_client_cascades_subscriptions() {
        let db = Db::in_memory().unwrap();
        let client = client(&db, "cli_a");
        db.upsert_collect_subscriptions(client.id, &["cli_a/a".into()], 10)
            .unwrap();
        assert!(db.delete_collect_client(client.id).unwrap());
        assert!(db.collect_client(client.id).unwrap().is_none());
        assert!(db.list_collect_subscriptions(client.id).unwrap().is_empty());
    }

    #[test]
    fn delete_client_removes_it_from_batch_schedules() {
        let db = Db::in_memory().unwrap();
        let first = client(&db, "cli_a");
        let other = client(&db, "cli_b");
        db.create_collect_batch_schedule(
            &NewCollectBatchSchedule {
                label: None,
                client_ids: vec![first.id],
                subscription_names: None,
                subscription_timeout_ms: 5_000,
                budget_ms: 60_000,
                job_deadline_secs: 180,
                expression: "0 */30 * * * *".into(),
                enabled: true,
            },
            10,
        )
        .unwrap();
        let shared = db
            .create_collect_batch_schedule(
                &NewCollectBatchSchedule {
                    label: None,
                    client_ids: vec![first.id, other.id],
                    subscription_names: None,
                    subscription_timeout_ms: 5_000,
                    budget_ms: 60_000,
                    job_deadline_secs: 180,
                    expression: "0 */10 * * * *".into(),
                    enabled: true,
                },
                10,
            )
            .unwrap();

        db.delete_collect_client(first.id).unwrap();

        let schedules = db.list_collect_batch_schedules().unwrap();
        assert_eq!(schedules.len(), 1);
        assert_eq!(schedules[0].id, shared.id);
        assert_eq!(schedules[0].client_ids, vec![other.id]);
    }

    #[test]
    fn list_subscriptions_are_ordered_by_name() {
        let db = Db::in_memory().unwrap();
        let client = client(&db, "cli_a");
        db.upsert_collect_subscriptions(
            client.id,
            &["cli_a/b".into(), "cli_a/a".into(), "cli_a/c".into()],
            10,
        )
        .unwrap();
        let names: Vec<String> = db
            .list_collect_subscriptions(client.id)
            .unwrap()
            .into_iter()
            .map(|row| row.name)
            .collect();
        assert_eq!(names, ["cli_a/a", "cli_a/b", "cli_a/c"]);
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
    fn validate_local_name_accepts_dots_and_rejects_dotdot() {
        assert!(validate_subscription_local_name("A.b_c-9").is_ok());
        assert!(validate_subscription_local_name(&"a".repeat(64)).is_ok());
        assert!(validate_subscription_local_name(&"a".repeat(65)).is_err());
        assert!(validate_subscription_local_name("").is_err());
        assert!(validate_subscription_local_name("..").is_err());
        assert!(validate_subscription_local_name("a..b").is_err());
        assert!(validate_subscription_local_name("a\nb").is_err());
    }
}
