use serde::{Deserialize, Serialize};

/// Lifecycle state of one reported API key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyStatus {
    Active,
    Invalidated,
}

impl KeyStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Invalidated => "invalidated",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "active" => Some(Self::Active),
            "invalidated" => Some(Self::Invalidated),
            _ => None,
        }
    }
}

impl std::fmt::Display for KeyStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ApiKey {
    pub id: i64,
    pub subscription: String,
    /// First model. Kept for compatibility with older clients.
    pub model: String,
    pub models: Vec<String>,
    pub key: String,
    pub status: KeyStatus,
    pub reported_at_ms: i64,
    pub invalidated_at_ms: Option<i64>,
    pub replaced_by_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct KeySummary {
    pub id: i64,
    pub subscription: String,
    /// First model. Kept for compatibility with older clients.
    pub model: String,
    pub models: Vec<String>,
    pub status: KeyStatus,
    pub reported_at_ms: i64,
    pub invalidated_at_ms: Option<i64>,
    pub replaced_by_id: Option<i64>,
}

impl From<&ApiKey> for KeySummary {
    fn from(value: &ApiKey) -> Self {
        Self {
            id: value.id,
            subscription: value.subscription.clone(),
            model: value.model.clone(),
            models: value.models.clone(),
            status: value.status,
            reported_at_ms: value.reported_at_ms,
            invalidated_at_ms: value.invalidated_at_ms,
            replaced_by_id: value.replaced_by_id,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct IngestOutcome {
    pub record: KeySummary,
    pub replaced: Option<KeySummary>,
    pub refreshed: bool,
    /// Old primary model. Kept for compatibility with older clients.
    pub model_changed: Option<String>,
    pub models_changed: Option<Vec<String>>,
}

/// Write mode for one rule during a push.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyMode {
    Replace,
    Append,
}

impl KeyMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Replace => "replace",
            Self::Append => "append",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "replace" => Some(Self::Replace),
            "append" => Some(Self::Append),
            _ => None,
        }
    }
}

impl std::fmt::Display for KeyMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ChannelRule {
    pub id: i64,
    pub subscription: String,
    pub model: String,
    pub channel_id: i64,
    pub enabled: bool,
    pub key_mode: KeyMode,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunStatus {
    Running,
    Success,
    Partial,
    Failed,
    Skipped,
}

impl RunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Success => "success",
            Self::Partial => "partial",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "running" => Some(Self::Running),
            "success" => Some(Self::Success),
            "partial" => Some(Self::Partial),
            "failed" => Some(Self::Failed),
            "skipped" => Some(Self::Skipped),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Trigger {
    Manual,
    Schedule,
}

impl Trigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Schedule => "schedule",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "manual" => Some(Self::Manual),
            "schedule" => Some(Self::Schedule),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ChannelApproval {
    pub channel_id: i64,
    pub approved_at_ms: i64,
    pub approved_key_mode: KeyMode,
    pub enable_all_after_push: bool,
    /// The write mode this choice was made for.
    pub enable_all_key_mode: KeyMode,
}

impl ChannelApproval {
    /// Effective enable-all setting for one push mode.
    ///
    /// A stored choice applies only to the mode it was made for. Other modes
    /// fall back to the safe default: replace enables all, append does not.
    pub fn enable_all_for(&self, mode: KeyMode) -> bool {
        if self.enable_all_key_mode == mode {
            self.enable_all_after_push
        } else {
            mode == KeyMode::Replace
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PushRun {
    pub id: i64,
    pub trigger: Trigger,
    pub schedule: Option<String>,
    pub started_at_ms: i64,
    pub finished_at_ms: Option<i64>,
    pub status: RunStatus,
    pub channels_total: i64,
    pub channels_ok: i64,
    pub channels_failed: i64,
    pub keys_pushed: i64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PushAttempt {
    pub id: i64,
    pub run_id: i64,
    pub channel_id: i64,
    pub key_count: i64,
    pub attempts: i64,
    pub http_status: Option<i64>,
    pub success: bool,
    pub response: Option<String>,
    pub error: Option<String>,
    pub enable_all_attempted: bool,
    pub enable_all_success: Option<bool>,
    pub enable_all_http_status: Option<i64>,
    pub enable_all_count: Option<i64>,
    pub enable_all_attempts: i64,
    pub enable_all_error: Option<String>,
    pub duration_ms: i64,
    pub created_at_ms: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_mode_roundtrips_lowercase_strings() {
        assert_eq!(KeyMode::parse("replace"), Some(KeyMode::Replace));
        assert_eq!(KeyMode::parse("append"), Some(KeyMode::Append));
        assert_eq!(KeyMode::parse("other"), None);
        assert_eq!(KeyMode::Replace.to_string(), "replace");
        assert_eq!(KeyMode::Append.to_string(), "append");
        assert_eq!(
            serde_json::to_string(&KeyMode::Append).unwrap(),
            "\"append\""
        );
        assert_eq!(
            serde_json::from_str::<KeyMode>("\"replace\"").unwrap(),
            KeyMode::Replace
        );
    }
}
