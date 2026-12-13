use anyhow::Result;
use rusqlite::{TransactionBehavior, params};

use crate::store::Db;
use crate::validation::ValidationError;

const KEY_ENABLED: &str = "collect_enabled";
const KEY_ALLOW_NEW_SUBSCRIPTIONS: &str = "collect_allow_new_subscriptions";
const KEY_POLL_TIMEOUT_MS: &str = "collect_poll_timeout_ms";
const KEY_SUBSCRIPTION_TIMEOUT_MS: &str = "collect_subscription_timeout_ms";
const KEY_BUDGET_MS: &str = "collect_budget_ms";
const KEY_MAX_SUBSCRIPTIONS_PER_JOB: &str = "collect_max_subscriptions_per_job";
const KEY_JOB_DEADLINE_SECS: &str = "collect_job_deadline_secs";
const KEY_OFFLINE_AFTER_SECS: &str = "collect_offline_after_secs";
const KEY_REDELIVER_AFTER_SECS: &str = "collect_redeliver_after_secs";
const KEY_RESULT_GRACE_SECS: &str = "collect_result_grace_secs";

pub const SUBSCRIPTION_TIMEOUT_MS_RANGE: std::ops::RangeInclusive<u64> = 1..=30_000;
pub const BUDGET_MS_RANGE: std::ops::RangeInclusive<u64> = 1_000..=300_000;
pub const JOB_DEADLINE_SECS_RANGE: std::ops::RangeInclusive<u64> = 60..=4_200;

/// Runtime settings for the collect feature.
///
/// Values live in the `settings` table as text. Missing or bad values fall
/// back to the defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectSettings {
    pub enabled: bool,
    pub allow_new_subscriptions: bool,
    pub poll_timeout_ms: u64,
    pub subscription_timeout_ms: u64,
    pub budget_ms: u64,
    pub max_subscriptions_per_job: u32,
    pub job_deadline_secs: u64,
    pub offline_after_secs: u64,
    pub redeliver_after_secs: u64,
    pub result_grace_secs: u64,
}

impl Default for CollectSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            allow_new_subscriptions: false,
            poll_timeout_ms: 25_000,
            subscription_timeout_ms: 5_000,
            budget_ms: 60_000,
            max_subscriptions_per_job: 8,
            job_deadline_secs: 180,
            offline_after_secs: 180,
            redeliver_after_secs: 120,
            result_grace_secs: 10,
        }
    }
}

impl CollectSettings {
    /// Load settings from the database.
    ///
    /// One bad row never causes a failure. That field uses its default.
    pub fn load(db: &Db) -> Result<Self> {
        let defaults = Self::default();
        Ok(Self {
            enabled: read_bool(db, KEY_ENABLED, defaults.enabled),
            allow_new_subscriptions: read_bool(
                db,
                KEY_ALLOW_NEW_SUBSCRIPTIONS,
                defaults.allow_new_subscriptions,
            ),
            poll_timeout_ms: read_u64(
                db,
                KEY_POLL_TIMEOUT_MS,
                defaults.poll_timeout_ms,
                0..=25_000,
            ),
            subscription_timeout_ms: read_u64(
                db,
                KEY_SUBSCRIPTION_TIMEOUT_MS,
                defaults.subscription_timeout_ms,
                1..=30_000,
            ),
            budget_ms: read_u64(db, KEY_BUDGET_MS, defaults.budget_ms, 1_000..=300_000),
            max_subscriptions_per_job: read_u32(
                db,
                KEY_MAX_SUBSCRIPTIONS_PER_JOB,
                defaults.max_subscriptions_per_job,
                1..=8,
            ),
            job_deadline_secs: read_u64(
                db,
                KEY_JOB_DEADLINE_SECS,
                defaults.job_deadline_secs,
                60..=4_200,
            ),
            offline_after_secs: read_u64(
                db,
                KEY_OFFLINE_AFTER_SECS,
                defaults.offline_after_secs,
                60..=3_600,
            ),
            redeliver_after_secs: read_u64(
                db,
                KEY_REDELIVER_AFTER_SECS,
                defaults.redeliver_after_secs,
                30..=600,
            ),
            result_grace_secs: read_u64(
                db,
                KEY_RESULT_GRACE_SECS,
                defaults.result_grace_secs,
                0..=120,
            ),
        })
    }

    /// Validate and write all ten keys in one transaction.
    pub fn save(&self, db: &Db) -> Result<()> {
        self.validate()?;
        let values = [
            (KEY_ENABLED, self.enabled.to_string()),
            (
                KEY_ALLOW_NEW_SUBSCRIPTIONS,
                self.allow_new_subscriptions.to_string(),
            ),
            (KEY_POLL_TIMEOUT_MS, self.poll_timeout_ms.to_string()),
            (
                KEY_SUBSCRIPTION_TIMEOUT_MS,
                self.subscription_timeout_ms.to_string(),
            ),
            (KEY_BUDGET_MS, self.budget_ms.to_string()),
            (
                KEY_MAX_SUBSCRIPTIONS_PER_JOB,
                self.max_subscriptions_per_job.to_string(),
            ),
            (KEY_JOB_DEADLINE_SECS, self.job_deadline_secs.to_string()),
            (KEY_OFFLINE_AFTER_SECS, self.offline_after_secs.to_string()),
            (
                KEY_REDELIVER_AFTER_SECS,
                self.redeliver_after_secs.to_string(),
            ),
            (KEY_RESULT_GRACE_SECS, self.result_grace_secs.to_string()),
        ];
        db.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            for (key, value) in &values {
                tx.execute(
                    "INSERT INTO settings (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![key, value],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    /// Check all range limits.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.poll_timeout_ms > 25_000 {
            return Err(ValidationError::new(
                KEY_POLL_TIMEOUT_MS,
                "must be in 0..=25000",
            ));
        }
        if !SUBSCRIPTION_TIMEOUT_MS_RANGE.contains(&self.subscription_timeout_ms) {
            return Err(ValidationError::new(
                KEY_SUBSCRIPTION_TIMEOUT_MS,
                "must be in 1..=30000",
            ));
        }
        if !BUDGET_MS_RANGE.contains(&self.budget_ms) {
            return Err(ValidationError::new(
                KEY_BUDGET_MS,
                "must be in 1000..=300000",
            ));
        }
        if !(1..=8).contains(&self.max_subscriptions_per_job) {
            return Err(ValidationError::new(
                KEY_MAX_SUBSCRIPTIONS_PER_JOB,
                "must be in 1..=8",
            ));
        }
        if !JOB_DEADLINE_SECS_RANGE.contains(&self.job_deadline_secs) {
            return Err(ValidationError::new(
                KEY_JOB_DEADLINE_SECS,
                "must be in 60..=4200",
            ));
        }
        if !(60..=3_600).contains(&self.offline_after_secs) {
            return Err(ValidationError::new(
                KEY_OFFLINE_AFTER_SECS,
                "must be in 60..=3600",
            ));
        }
        if !(30..=600).contains(&self.redeliver_after_secs) {
            return Err(ValidationError::new(
                KEY_REDELIVER_AFTER_SECS,
                "must be in 30..=600",
            ));
        }
        if self.result_grace_secs > 120 {
            return Err(ValidationError::new(
                KEY_RESULT_GRACE_SECS,
                "must be in 0..=120",
            ));
        }
        Ok(())
    }
}

/// Read a boolean text value. Only `true` and `false` are valid.
fn read_bool(db: &Db, key: &str, default: bool) -> bool {
    match db.get_setting(key).ok().flatten().as_deref() {
        Some("true") => true,
        Some("false") => false,
        _ => default,
    }
}

/// Read one `u64` text value inside a range.
fn read_u64(db: &Db, key: &str, default: u64, range: std::ops::RangeInclusive<u64>) -> u64 {
    db.get_setting(key)
        .ok()
        .flatten()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|value| range.contains(value))
        .unwrap_or(default)
}

/// Read one `u32` text value inside a range.
fn read_u32(db: &Db, key: &str, default: u32, range: std::ops::RangeInclusive<u32>) -> u32 {
    db.get_setting(key)
        .ok()
        .flatten()
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .filter(|value| range.contains(value))
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_values_match_the_contract() {
        let settings = CollectSettings::default();
        assert!(!settings.enabled);
        assert!(!settings.allow_new_subscriptions);
        assert_eq!(settings.poll_timeout_ms, 25_000);
        assert_eq!(settings.subscription_timeout_ms, 5_000);
        assert_eq!(settings.budget_ms, 60_000);
        assert_eq!(settings.max_subscriptions_per_job, 8);
        assert_eq!(settings.job_deadline_secs, 180);
        assert_eq!(settings.offline_after_secs, 180);
        assert_eq!(settings.redeliver_after_secs, 120);
        assert_eq!(settings.result_grace_secs, 10);
    }

    #[test]
    fn load_returns_defaults_when_keys_are_missing() {
        let db = Db::in_memory().unwrap();
        assert_eq!(
            CollectSettings::load(&db).unwrap(),
            CollectSettings::default()
        );
    }

    #[test]
    fn load_uses_the_default_for_each_bad_value() {
        let db = Db::in_memory().unwrap();
        db.set_setting("collect_enabled", "yes").unwrap();
        db.set_setting("collect_allow_new_subscriptions", "yes")
            .unwrap();
        db.set_setting("collect_poll_timeout_ms", "abc").unwrap();
        db.set_setting("collect_subscription_timeout_ms", "0")
            .unwrap();
        db.set_setting("collect_budget_ms", "999").unwrap();
        db.set_setting("collect_max_subscriptions_per_job", "33")
            .unwrap();
        db.set_setting("collect_job_deadline_secs", "59").unwrap();
        db.set_setting("collect_offline_after_secs", "3601")
            .unwrap();
        db.set_setting("collect_redeliver_after_secs", "601")
            .unwrap();
        db.set_setting("collect_result_grace_secs", "121").unwrap();
        assert_eq!(
            CollectSettings::load(&db).unwrap(),
            CollectSettings::default()
        );
    }

    #[test]
    fn save_round_trips_all_fields() {
        let db = Db::in_memory().unwrap();
        let settings = CollectSettings {
            enabled: true,
            allow_new_subscriptions: true,
            poll_timeout_ms: 1_000,
            subscription_timeout_ms: 2_000,
            budget_ms: 3_000,
            max_subscriptions_per_job: 4,
            job_deadline_secs: 600,
            offline_after_secs: 300,
            redeliver_after_secs: 240,
            result_grace_secs: 30,
        };
        settings.save(&db).unwrap();
        assert_eq!(CollectSettings::load(&db).unwrap(), settings);
        assert_eq!(
            db.get_setting("collect_enabled").unwrap().as_deref(),
            Some("true")
        );
    }

    #[test]
    fn validate_accepts_boundary_values() {
        let cases = [
            (0, 1, 1_000, 1, 60, 60, 30, 0),
            (25_000, 30_000, 300_000, 8, 4_200, 3_600, 600, 120),
        ];
        for (poll, subscription, budget, max, deadline, offline, redeliver, grace) in cases {
            let settings = CollectSettings {
                enabled: true,
                allow_new_subscriptions: true,
                poll_timeout_ms: poll,
                subscription_timeout_ms: subscription,
                budget_ms: budget,
                max_subscriptions_per_job: max,
                job_deadline_secs: deadline,
                offline_after_secs: offline,
                redeliver_after_secs: redeliver,
                result_grace_secs: grace,
            };
            settings.validate().unwrap();
        }
    }

    #[test]
    fn validate_rejects_more_subscriptions_than_the_protocol_accepts() {
        let settings = CollectSettings {
            max_subscriptions_per_job: 9,
            ..Default::default()
        };

        assert_eq!(
            settings.validate().unwrap_err().field,
            "collect_max_subscriptions_per_job"
        );
    }

    #[test]
    fn validate_rejects_each_out_of_range_field() {
        let valid = CollectSettings::default();
        let mut bad = valid.clone();
        bad.poll_timeout_ms = 25_001;
        assert_eq!(bad.validate().unwrap_err().field, "collect_poll_timeout_ms");

        let mut bad = valid.clone();
        bad.subscription_timeout_ms = 0;
        assert_eq!(
            bad.validate().unwrap_err().field,
            "collect_subscription_timeout_ms"
        );

        let mut bad = valid.clone();
        bad.budget_ms = 999;
        assert_eq!(bad.validate().unwrap_err().field, "collect_budget_ms");

        let mut bad = valid.clone();
        bad.max_subscriptions_per_job = 9;
        assert_eq!(
            bad.validate().unwrap_err().field,
            "collect_max_subscriptions_per_job"
        );

        let mut bad = valid.clone();
        bad.job_deadline_secs = 4_201;
        assert_eq!(
            bad.validate().unwrap_err().field,
            "collect_job_deadline_secs"
        );

        let mut bad = valid.clone();
        bad.offline_after_secs = 59;
        assert_eq!(
            bad.validate().unwrap_err().field,
            "collect_offline_after_secs"
        );

        let mut bad = valid.clone();
        bad.redeliver_after_secs = 601;
        assert_eq!(
            bad.validate().unwrap_err().field,
            "collect_redeliver_after_secs"
        );

        let mut bad = valid;
        bad.result_grace_secs = 121;
        assert_eq!(
            bad.validate().unwrap_err().field,
            "collect_result_grace_secs"
        );
    }

    #[test]
    fn save_does_not_write_when_validation_fails() {
        let db = Db::in_memory().unwrap();
        db.set_setting("collect_poll_timeout_ms", "1234").unwrap();
        let settings = CollectSettings {
            poll_timeout_ms: 25_001,
            ..Default::default()
        };
        assert!(settings.save(&db).is_err());
        assert_eq!(
            db.get_setting("collect_poll_timeout_ms")
                .unwrap()
                .as_deref(),
            Some("1234")
        );
    }

    #[test]
    fn load_ignores_non_boolean_text() {
        let db = Db::in_memory().unwrap();
        db.set_setting("collect_enabled", "TRUE").unwrap();
        assert!(!CollectSettings::load(&db).unwrap().enabled);
        db.set_setting("collect_enabled", "false").unwrap();
        assert!(!CollectSettings::load(&db).unwrap().enabled);
        db.set_setting("collect_enabled", "true").unwrap();
        assert!(CollectSettings::load(&db).unwrap().enabled);
    }
}
