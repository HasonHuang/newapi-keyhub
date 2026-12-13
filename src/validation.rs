use serde::{Deserialize, Serialize};

use crate::model::{ChannelRule, KeyMode};

pub const MAX_KEY_LEN: usize = 4096;
pub const MAX_SUBSCRIPTION_LEN: usize = 256;
pub const MAX_MODEL_LEN: usize = 256;
pub const MAX_MODELS: usize = 32;

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum ModelInput {
    One(String),
    Many(Vec<String>),
}

impl ModelInput {
    pub fn into_vec(self) -> Vec<String> {
        match self {
            Self::One(value) => vec![value],
            Self::Many(values) => values,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ValidationError {
    pub field: &'static str,
    pub message: String,
}

impl ValidationError {
    pub fn new(field: &'static str, message: impl Into<String>) -> Self {
        Self {
            field,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.field, self.message)
    }
}

impl std::error::Error for ValidationError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedIngest {
    pub key: String,
    pub subscription: String,
    pub models: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleInput {
    pub subscription: String,
    pub model: String,
    pub channel_id: i64,
    pub enabled: bool,
    pub key_mode: KeyMode,
}

/// Input for a batch rule create.
///
/// The batch creates one rule for each model. The database keeps the
/// "one rule, one model pattern" invariant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleBatchInput {
    pub subscription: String,
    pub models: Vec<String>,
    pub channel_id: i64,
    pub enabled: bool,
    pub key_mode: KeyMode,
}

pub fn validate_ingest(
    key: &str,
    subscription: &str,
    models: Vec<String>,
) -> Result<NormalizedIngest, ValidationError> {
    let key = clean_text("key", key, MAX_KEY_LEN)?;
    let subscription = clean_text("subscription", subscription, MAX_SUBSCRIPTION_LEN)?;
    let models = clean_models(models, "model")?;
    Ok(NormalizedIngest {
        key,
        subscription,
        models,
    })
}

/// Validate a key-only edit.
///
/// The function trims the value. It rejects empty values, control
/// characters, and values longer than `MAX_KEY_LEN`.
pub fn validate_key_update(key: &str) -> Result<String, ValidationError> {
    clean_text("key", key, MAX_KEY_LEN)
}

/// Validate one key that has no model list.
///
/// A record-only key has no models yet. It is stored, but it cannot match a
/// push rule until the subscription gets models.
pub fn validate_record_only_ingest(
    key: &str,
    subscription: &str,
) -> Result<NormalizedIngest, ValidationError> {
    let key = clean_text("key", key, MAX_KEY_LEN)?;
    let subscription = clean_text("subscription", subscription, MAX_SUBSCRIPTION_LEN)?;
    Ok(NormalizedIngest {
        key,
        subscription,
        models: Vec::new(),
    })
}

fn clean_models(models: Vec<String>, field: &'static str) -> Result<Vec<String>, ValidationError> {
    if models.is_empty() {
        return Err(ValidationError::new(
            field,
            "must contain at least one model",
        ));
    }
    if models.len() > MAX_MODELS {
        return Err(ValidationError::new(
            field,
            format!("must contain at most {MAX_MODELS} models"),
        ));
    }

    let mut cleaned = Vec::new();
    for value in models {
        let value = clean_text(field, &value, MAX_MODEL_LEN)?;
        if !cleaned.contains(&value) {
            cleaned.push(value);
        }
    }
    Ok(cleaned)
}

pub fn validate_rule(
    subscription: &str,
    model: &str,
    channel_id: i64,
    enabled: bool,
    key_mode: KeyMode,
) -> Result<RuleInput, ValidationError> {
    let subscription = clean_text("subscription", subscription, MAX_SUBSCRIPTION_LEN)?;
    let model = clean_text("model", model, MAX_MODEL_LEN)?;
    if channel_id <= 0 {
        return Err(ValidationError::new(
            "channel_id",
            "must be a positive integer",
        ));
    }
    Ok(RuleInput {
        subscription,
        model,
        channel_id,
        enabled,
        key_mode,
    })
}

pub fn validate_rule_edit(
    rule: &ChannelRule,
    subscription: &str,
    model: &str,
    channel_id: i64,
    enabled: bool,
    key_mode: KeyMode,
) -> Result<RuleInput, ValidationError> {
    let _ = rule;
    validate_rule(subscription, model, channel_id, enabled, key_mode)
}

/// Validate a batch rule create.
///
/// The function cleans and deduplicates the model patterns. It keeps the
/// request order.
pub fn validate_rule_batch(
    subscription: &str,
    models: Vec<String>,
    channel_id: i64,
    enabled: bool,
    key_mode: KeyMode,
) -> Result<RuleBatchInput, ValidationError> {
    let subscription = clean_text("subscription", subscription, MAX_SUBSCRIPTION_LEN)?;
    let models = clean_models(models, "models")?;
    if channel_id <= 0 {
        return Err(ValidationError::new(
            "channel_id",
            "must be a positive integer",
        ));
    }
    Ok(RuleBatchInput {
        subscription,
        models,
        channel_id,
        enabled,
        key_mode,
    })
}

fn clean_text(field: &'static str, value: &str, max_len: usize) -> Result<String, ValidationError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(ValidationError::new(field, "must not be empty"));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(ValidationError::new(
            field,
            "must not contain control characters",
        ));
    }
    if trimmed.chars().count() > max_len {
        return Err(ValidationError::new(
            field,
            format!("must be at most {max_len} characters"),
        ));
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ingest_trims_and_accepts_common_values() {
        let got =
            validate_ingest("  sk-abc  ", "  github  ", vec!["  claude-sonnet  ".into()]).unwrap();
        assert_eq!(got.key, "sk-abc");
        assert_eq!(got.subscription, "github");
        assert_eq!(got.models, vec!["claude-sonnet"]);
    }

    #[test]
    fn ingest_accepts_multiple_models_and_deduplicates() {
        let got = validate_ingest(
            "sk-abc",
            "src",
            vec!["gpt-4o".into(), "gpt-4o-mini".into(), "gpt-4o".into()],
        )
        .unwrap();
        assert_eq!(got.models, vec!["gpt-4o", "gpt-4o-mini"]);
        assert!(validate_ingest("sk", "src", vec![]).is_err());
        assert!(validate_ingest("sk", "src", vec![" ".into()]).is_err());
        assert!(
            validate_ingest(
                "sk",
                "src",
                (0..=MAX_MODELS).map(|index| format!("m{index}")).collect()
            )
            .is_err()
        );
    }

    #[test]
    fn ingest_rejects_empty_fields() {
        for (key, subscription, models, field) in [
            (" ", "src", vec!["model".into()], "key"),
            ("k", "", vec!["model".into()], "subscription"),
            ("k", "src", vec!["\t".into()], "model"),
        ] {
            let err = validate_ingest(key, subscription, models).unwrap_err();
            assert_eq!(err.field, field);
        }
    }

    #[test]
    fn ingest_rejects_newlines_in_key() {
        let err = validate_ingest("sk-a\nsk-b", "src", vec!["model".into()]).unwrap_err();
        assert_eq!(err.field, "key");
        assert!(err.message.contains("control"));
    }

    #[test]
    fn ingest_rejects_values_that_are_too_long() {
        let key = "x".repeat(MAX_KEY_LEN + 1);
        assert_eq!(
            validate_ingest(&key, "src", vec!["model".into()])
                .unwrap_err()
                .field,
            "key"
        );
        let subscription = "s".repeat(MAX_SUBSCRIPTION_LEN + 1);
        assert_eq!(
            validate_ingest("k", &subscription, vec!["model".into()])
                .unwrap_err()
                .field,
            "subscription"
        );
        let model = "m".repeat(MAX_MODEL_LEN + 1);
        assert_eq!(
            validate_ingest("k", "src", vec![model]).unwrap_err().field,
            "model"
        );
    }

    #[test]
    fn key_update_trims_and_rejects_bad_values() {
        assert_eq!(validate_key_update("  sk-abc  ").unwrap(), "sk-abc");
        assert_eq!(validate_key_update(" ").unwrap_err().field, "key");
        assert_eq!(validate_key_update("sk-a\nsk-b").unwrap_err().field, "key");
        let key = "x".repeat(MAX_KEY_LEN + 1);
        assert_eq!(validate_key_update(&key).unwrap_err().field, "key");
    }

    #[test]
    fn record_only_ingest_accepts_an_empty_model_list() {
        let got = validate_record_only_ingest("  sk-abc  ", " cli_a/new ").unwrap();
        assert_eq!(got.key, "sk-abc");
        assert_eq!(got.subscription, "cli_a/new");
        assert!(got.models.is_empty());

        assert_eq!(
            validate_record_only_ingest(" ", "cli_a/new")
                .unwrap_err()
                .field,
            "key"
        );
        assert_eq!(
            validate_record_only_ingest("sk", " ").unwrap_err().field,
            "subscription"
        );
    }

    #[test]
    fn rule_accepts_wildcards_and_positive_channel() {
        let rule = validate_rule(" * ", "*", 2, true, KeyMode::Replace).unwrap();
        assert_eq!(rule.subscription, "*");
        assert_eq!(rule.model, "*");
        assert_eq!(rule.channel_id, 2);
        assert!(rule.enabled);
        assert_eq!(rule.key_mode, KeyMode::Replace);
    }

    #[test]
    fn rule_rejects_non_positive_channel() {
        assert_eq!(
            validate_rule("src", "model", 0, true, KeyMode::Append)
                .unwrap_err()
                .field,
            "channel_id"
        );
        assert_eq!(
            validate_rule("src", "model", -1, true, KeyMode::Append)
                .unwrap_err()
                .field,
            "channel_id"
        );
    }

    #[test]
    fn rule_batch_trims_and_deduplicates_models() {
        let batch = validate_rule_batch(
            " n101 ",
            vec![" plus ".into(), "pro".into(), "plus".into()],
            1,
            true,
            KeyMode::Append,
        )
        .unwrap();
        assert_eq!(batch.subscription, "n101");
        assert_eq!(batch.models, vec!["plus", "pro"]);
        assert_eq!(batch.channel_id, 1);
        assert!(batch.enabled);
        assert_eq!(batch.key_mode, KeyMode::Append);
    }

    #[test]
    fn rule_batch_rejects_bad_models_and_channel() {
        assert_eq!(
            validate_rule_batch("src", vec![], 1, true, KeyMode::Replace)
                .unwrap_err()
                .field,
            "models"
        );
        assert_eq!(
            validate_rule_batch("src", vec![" ".into()], 1, true, KeyMode::Replace)
                .unwrap_err()
                .field,
            "models"
        );
        assert_eq!(
            validate_rule_batch("src", vec!["m".into()], 0, true, KeyMode::Replace)
                .unwrap_err()
                .field,
            "channel_id"
        );
        assert!(
            validate_rule_batch(
                "src",
                (0..=MAX_MODELS).map(|index| format!("m{index}")).collect(),
                1,
                true,
                KeyMode::Replace,
            )
            .is_err()
        );
    }
}
