use serde::{Deserialize, Serialize};

/// Lifecycle state of one collect client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClientStatus {
    Active,
    Disabled,
    Revoked,
}

impl ClientStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Disabled => "disabled",
            Self::Revoked => "revoked",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "active" => Some(Self::Active),
            "disabled" => Some(Self::Disabled),
            "revoked" => Some(Self::Revoked),
            _ => None,
        }
    }
}

impl std::fmt::Display for ClientStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Lifecycle state of one collect batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BatchStatus {
    Queued,
    Running,
    Success,
    Partial,
    Failed,
    Canceled,
    Expired,
}

impl BatchStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Success => "success",
            Self::Partial => "partial",
            Self::Failed => "failed",
            Self::Canceled => "canceled",
            Self::Expired => "expired",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "queued" => Some(Self::Queued),
            "running" => Some(Self::Running),
            "success" => Some(Self::Success),
            "partial" => Some(Self::Partial),
            "failed" => Some(Self::Failed),
            "canceled" => Some(Self::Canceled),
            "expired" => Some(Self::Expired),
            _ => None,
        }
    }
}

impl std::fmt::Display for BatchStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Lifecycle state of one collect job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobStatus {
    Queued,
    Delivered,
    Succeeded,
    Partial,
    Failed,
    Expired,
    Canceled,
}

impl JobStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Delivered => "delivered",
            Self::Succeeded => "succeeded",
            Self::Partial => "partial",
            Self::Failed => "failed",
            Self::Expired => "expired",
            Self::Canceled => "canceled",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "queued" => Some(Self::Queued),
            "delivered" => Some(Self::Delivered),
            "succeeded" => Some(Self::Succeeded),
            "partial" => Some(Self::Partial),
            "failed" => Some(Self::Failed),
            "expired" => Some(Self::Expired),
            "canceled" => Some(Self::Canceled),
            _ => None,
        }
    }
}

impl std::fmt::Display for JobStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Result state of one subscription inside a collect job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ItemStatus {
    Success,
    Failed,
    Skipped,
}

impl ItemStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "success" => Some(Self::Success),
            "failed" => Some(Self::Failed),
            "skipped" => Some(Self::Skipped),
            _ => None,
        }
    }
}

impl std::fmt::Display for ItemStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Reason that creates a batch or a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CollectTrigger {
    Manual,
    Retry,
    Schedule,
}

impl CollectTrigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Retry => "retry",
            Self::Schedule => "schedule",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "manual" => Some(Self::Manual),
            "retry" => Some(Self::Retry),
            "schedule" => Some(Self::Schedule),
            _ => None,
        }
    }
}

impl std::fmt::Display for CollectTrigger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One subscription snapshot that a job asks the client to collect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestedSubscription {
    #[serde(alias = "source_key")]
    pub subscription_key: String,
    #[serde(alias = "ingest_source")]
    pub ingest_subscription: String,
    #[serde(default)]
    pub models: Vec<String>,
    pub timeout_ms: u64,
}

/// A registered collect client. This type never holds a token hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectClient {
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub status: ClientStatus,
    pub agent_version: Option<String>,
    pub last_seen_ms: Option<i64>,
    pub last_success_ms: Option<i64>,
    pub last_error_code: Option<String>,
    pub last_error: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub revoked_at_ms: Option<i64>,
}

/// Authentication material for one collect client.
///
/// Keep this type out of HTTP response bodies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectClientAuth {
    pub client: CollectClient,
    pub token_hash: String,
}

/// One subscription mirror row for a collect client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectSubscription {
    pub id: i64,
    pub client_id: i64,
    pub subscription_key: String,
    pub kind: String,
    pub ingest_subscription: String,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub reported_models: Vec<String>,
    pub enabled: bool,
    pub available: bool,
    pub last_seen_ms: Option<i64>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// One manual or scheduled collect batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectBatch {
    pub id: i64,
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
    pub started_at_ms: Option<i64>,
    pub finished_at_ms: Option<i64>,
    pub push_run_id: Option<i64>,
    pub note: Option<String>,
}

/// One recurring batch template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectBatchSchedule {
    pub id: i64,
    pub label: Option<String>,
    pub client_ids: Vec<i64>,
    pub subscription_keys: Option<Vec<String>>,
    pub subscription_timeout_ms: u64,
    pub budget_ms: u64,
    pub job_deadline_secs: u64,
    pub expression: String,
    pub enabled: bool,
    pub last_batch_id: Option<i64>,
    pub last_run_ms: Option<i64>,
    pub last_skipped_at_ms: Option<i64>,
    pub last_skip_reason: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// One job that asks one client to collect subscriptions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectJob {
    pub id: i64,
    pub job_uid: String,
    pub batch_id: Option<i64>,
    pub client_id: i64,
    pub trigger: CollectTrigger,
    pub status: JobStatus,
    #[serde(default)]
    pub requested_subscriptions: Vec<RequestedSubscription>,
    pub attempt: i64,
    pub budget_ms: u64,
    pub created_at_ms: i64,
    pub delivered_at_ms: Option<i64>,
    pub deadline_at_ms: i64,
    pub finished_at_ms: Option<i64>,
    pub error_code: Option<String>,
    pub error: Option<String>,
}

/// One subscription result inside a collect job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectJobItem {
    pub id: i64,
    pub job_id: i64,
    pub subscription_key: String,
    pub ingest_subscription: Option<String>,
    pub status: ItemStatus,
    pub key_fingerprint: Option<String>,
    pub api_key_id: Option<i64>,
    pub replaced_api_key_id: Option<i64>,
    #[serde(default)]
    pub models: Vec<String>,
    pub error_code: Option<String>,
    pub error: Option<String>,
    pub duration_ms: Option<i64>,
    pub created_at_ms: i64,
}

/// One audit event for the collect feature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectEvent {
    pub id: i64,
    pub at_ms: i64,
    pub actor: String,
    pub kind: String,
    pub severity: String,
    pub client_id: Option<i64>,
    pub batch_id: Option<i64>,
    pub job_id: Option<i64>,
    pub detail: String,
}

/// Input values for one audit event insert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCollectEvent {
    pub at_ms: i64,
    pub actor: String,
    pub kind: String,
    pub severity: String,
    pub client_id: Option<i64>,
    pub batch_id: Option<i64>,
    pub job_id: Option<i64>,
    pub detail: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requested_subscription_roundtrips() {
        let value = RequestedSubscription {
            subscription_key: "claude-main".into(),
            ingest_subscription: "cli_ab12/claude-main".into(),
            models: vec!["claude-sonnet-4-5".into()],
            timeout_ms: 5000,
        };
        let json = serde_json::to_string(&value).unwrap();
        assert_eq!(
            serde_json::from_str::<RequestedSubscription>(&json).unwrap(),
            value
        );
    }

    #[test]
    fn client_serialization_excludes_token_hash() {
        let client = CollectClient {
            id: 1,
            slug: "cli_a".into(),
            name: "A".into(),
            status: ClientStatus::Active,
            agent_version: None,
            last_seen_ms: None,
            last_success_ms: None,
            last_error_code: None,
            last_error: None,
            created_at_ms: 1,
            updated_at_ms: 1,
            revoked_at_ms: None,
        };
        let json = serde_json::to_string(&client).unwrap();
        assert!(!json.contains("token_hash"));
    }

    #[test]
    fn status_enums_roundtrip_through_strings() {
        for status in [
            ClientStatus::Active,
            ClientStatus::Disabled,
            ClientStatus::Revoked,
        ] {
            assert_eq!(ClientStatus::parse(status.as_str()), Some(status));
        }
        for status in [
            BatchStatus::Queued,
            BatchStatus::Running,
            BatchStatus::Success,
            BatchStatus::Partial,
            BatchStatus::Failed,
            BatchStatus::Canceled,
            BatchStatus::Expired,
        ] {
            assert_eq!(BatchStatus::parse(status.as_str()), Some(status));
        }
        for status in [
            JobStatus::Queued,
            JobStatus::Delivered,
            JobStatus::Succeeded,
            JobStatus::Partial,
            JobStatus::Failed,
            JobStatus::Expired,
            JobStatus::Canceled,
        ] {
            assert_eq!(JobStatus::parse(status.as_str()), Some(status));
        }
        for status in [ItemStatus::Success, ItemStatus::Failed, ItemStatus::Skipped] {
            assert_eq!(ItemStatus::parse(status.as_str()), Some(status));
        }
        for trigger in [
            CollectTrigger::Manual,
            CollectTrigger::Retry,
            CollectTrigger::Schedule,
        ] {
            assert_eq!(CollectTrigger::parse(trigger.as_str()), Some(trigger));
        }
    }

    #[test]
    fn job_serializes_requested_subscriptions_as_array() {
        let job = CollectJob {
            id: 1,
            job_uid: "job_1".into(),
            batch_id: Some(2),
            client_id: 3,
            trigger: CollectTrigger::Manual,
            status: JobStatus::Queued,
            requested_subscriptions: vec![RequestedSubscription {
                subscription_key: "claude-main".into(),
                ingest_subscription: "cli_a/claude-main".into(),
                models: vec!["m1".into()],
                timeout_ms: 5000,
            }],
            attempt: 1,
            budget_ms: 60_000,
            created_at_ms: 10,
            delivered_at_ms: None,
            deadline_at_ms: 20,
            finished_at_ms: None,
            error_code: None,
            error: None,
        };
        let json = serde_json::to_value(&job).unwrap();
        assert!(json["requested_subscriptions"].is_array());
        assert_eq!(
            json["requested_subscriptions"][0]["subscription_key"],
            "claude-main"
        );
        assert!(!json.to_string().contains("token_hash"));
    }
}
