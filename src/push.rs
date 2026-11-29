use std::collections::HashSet;
use std::time::{Duration, Instant};

use anyhow::Result;
use serde::Serialize;
use tokio::time::sleep;

use crate::matching::{ChannelGroup, GroupedKey, build_plan};
use crate::model::{ChannelApproval, KeyMode, PushAttempt, PushRun, RunStatus, Trigger};
use crate::newapi::{ChannelInfo, NewApiClient, NewApiError, UpdateOutcome};
use crate::store::{Db, NewPushAttempt};

pub const SKIPPED_RUN_MIN_INTERVAL_MS: i64 = 300_000;
pub const MAX_RETRY_WAIT_MS: u64 = 30_000;
const ERROR_SNIPPET_CHARS: usize = 800;

#[derive(Debug, Clone, Serialize)]
pub struct PreviewChannel {
    pub channel_id: i64,
    pub approved: bool,
    pub keys: Vec<GroupedKey>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PushPreview {
    pub channels: Vec<PreviewChannel>,
    pub unmatched: Vec<GroupedKey>,
    pub total_active_keys: i64,
    pub unapproved_channel_ids: Vec<i64>,
}

#[derive(Debug, Clone)]
pub struct PushOptions<'a> {
    pub trigger: Trigger,
    pub schedule: Option<&'a str>,
    pub confirm_channels: &'a [i64],
    pub max_attempts: u32,
    pub retry_delay_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct PushSummary {
    pub run: PushRun,
    pub attempts: Vec<PushAttempt>,
    pub unapproved_channel_ids: Vec<i64>,
    pub deduplicated: bool,
}

pub fn preview(db: &Db) -> Result<PushPreview> {
    let keys = db.active_keys()?;
    let rules = db.list_rules(true)?;
    let approved = db.approved_channel_ids()?;
    let plan = build_plan(&keys, &rules);
    let channels: Vec<PreviewChannel> = plan
        .channels
        .into_iter()
        .map(|channel| PreviewChannel {
            approved: approved.contains(&channel.channel_id),
            channel_id: channel.channel_id,
            keys: channel.keys,
        })
        .collect();
    let unapproved_channel_ids = channels
        .iter()
        .filter(|channel| !channel.approved)
        .map(|channel| channel.channel_id)
        .collect();
    Ok(PushPreview {
        channels,
        unmatched: plan.unmatched,
        total_active_keys: plan.total_active_keys,
        unapproved_channel_ids,
    })
}

pub fn approved_channels(db: &Db) -> Result<Vec<ChannelApproval>> {
    db.approved_channels()
}

pub async fn run(db: &Db, client: &NewApiClient, options: &PushOptions<'_>) -> Result<PushSummary> {
    let now = crate::now_ms();
    let keys = db.active_keys()?;
    let rules = db.list_rules(true)?;
    let plan = build_plan(&keys, &rules);

    let plan_channel_ids: HashSet<i64> = plan
        .channels
        .iter()
        .map(|channel| channel.channel_id)
        .collect();
    let confirm: Vec<i64> = options
        .confirm_channels
        .iter()
        .copied()
        .filter(|channel_id| plan_channel_ids.contains(channel_id))
        .collect();
    if !confirm.is_empty() {
        db.approve_channels(&confirm, KeyMode::Replace, now)?;
    }

    let approved = db.approved_channel_ids()?;
    let unapproved_channel_ids: Vec<i64> = plan
        .channels
        .iter()
        .filter(|channel| !approved.contains(&channel.channel_id))
        .map(|channel| channel.channel_id)
        .collect();
    let to_push: Vec<ChannelGroup> = plan
        .channels
        .iter()
        .filter(|channel| approved.contains(&channel.channel_id))
        .cloned()
        .collect();

    if rules.is_empty() {
        return skipped(db, options, "no enabled rules", unapproved_channel_ids);
    }
    if plan.channels.is_empty() {
        return skipped(db, options, "no matching keys", unapproved_channel_ids);
    }
    if to_push.is_empty() {
        let reason = format!(
            "channels are not confirmed for replace: {}",
            format_ids(&unapproved_channel_ids)
        );
        return skipped(db, options, &reason, unapproved_channel_ids);
    }

    let run_id = db.create_push_run(options.trigger, options.schedule, now)?;
    let mut completion = RunCompletion {
        db,
        run_id,
        finished: false,
    };
    let mut channels_ok = 0i64;
    let mut channels_failed = 0i64;
    let mut keys_pushed = 0i64;

    for channel in &to_push {
        let key_values: Vec<String> = channel.keys.iter().map(|key| key.key.clone()).collect();
        let started = Instant::now();
        let mut attempts = 0u32;
        let mut http_status = None;
        let mut response = None;
        let mut success = false;
        let mut error = None;

        match fetch_channel(client, channel.channel_id, options).await {
            Ok(channel_info) => {
                let multi_key_state = channel_info.multi_key_state();
                let multi_key = multi_key_state == Some(true);
                let write_is_unsafe = match channel.key_mode {
                    KeyMode::Append => !multi_key,
                    KeyMode::Replace => key_values.len() > 1 && !multi_key,
                };
                if write_is_unsafe {
                    let state = match multi_key_state {
                        Some(true) => "enabled",
                        Some(false) => "disabled",
                        None => "unknown",
                    };
                    attempts = 1;
                    error = Some(format!(
                        "channel #{} cannot accept {} mode with {} key(s): NewAPI multi-key mode is {state}",
                        channel.channel_id,
                        channel.key_mode,
                        key_values.len()
                    ));
                }
            }
            Err((failure, get_attempts)) => {
                attempts = get_attempts;
                http_status = failure.http_status();
                error = Some(truncate(&failure.to_string()));
            }
        }

        if error.is_none() {
            match push_with_retry(
                client,
                channel.channel_id,
                &key_values,
                channel.key_mode,
                options,
                &mut attempts,
            )
            .await
            {
                Ok(outcome) => {
                    success = true;
                    http_status = Some(outcome.http_status);
                    response = Some(outcome.response_snippet);
                }
                Err(failure) => {
                    http_status = failure.http_status();
                    error = Some(truncate(&failure.to_string()));
                }
            }
        }

        if success {
            channels_ok += 1;
            keys_pushed += key_values.len() as i64;
        } else {
            channels_failed += 1;
        }

        db.insert_push_attempt(NewPushAttempt {
            run_id,
            channel_id: channel.channel_id,
            key_count: key_values.len() as i64,
            attempts: i64::from(attempts),
            http_status: http_status.map(i64::from),
            success,
            response: response.as_deref(),
            error: error.as_deref(),
            duration_ms: started.elapsed().as_millis() as i64,
            created_at_ms: crate::now_ms(),
        })?;
    }

    let skipped_channels = unapproved_channel_ids.len() as i64;
    let status = if channels_failed == 0 && skipped_channels == 0 {
        RunStatus::Success
    } else if channels_ok > 0 {
        RunStatus::Partial
    } else {
        RunStatus::Failed
    };
    let mut reasons = Vec::new();
    if channels_failed > 0 {
        reasons.push(format!(
            "{channels_failed} of {} attempted channel(s) failed",
            channels_ok + channels_failed
        ));
    }
    if skipped_channels > 0 {
        reasons.push(format!("{skipped_channels} channel(s) are not confirmed"));
    }
    let run_error = (!reasons.is_empty()).then(|| reasons.join("; "));
    db.finish_push_run(
        run_id,
        status,
        channels_ok + channels_failed + skipped_channels,
        channels_ok,
        channels_failed,
        keys_pushed,
        run_error.as_deref(),
        crate::now_ms(),
    )?;
    completion.finished = true;

    let run = db
        .get_push_run(run_id)?
        .ok_or_else(|| anyhow::anyhow!("push run disappeared"))?;
    let attempts = db.list_push_attempts(run_id)?;
    tracing::info!(
        run_id,
        status = run.status.as_str(),
        channels_ok,
        channels_failed,
        keys_pushed,
        "push run completed"
    );
    Ok(PushSummary {
        run,
        attempts,
        unapproved_channel_ids,
        deduplicated: false,
    })
}

struct RunCompletion<'a> {
    db: &'a Db,
    run_id: i64,
    finished: bool,
}

impl Drop for RunCompletion<'_> {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let attempts = self.db.list_push_attempts(self.run_id).unwrap_or_default();
        let ok = attempts.iter().filter(|attempt| attempt.success).count() as i64;
        let failed = attempts.len() as i64 - ok;
        let keys = attempts
            .iter()
            .filter(|attempt| attempt.success)
            .map(|attempt| attempt.key_count)
            .sum();
        if let Err(error) = self.db.finish_push_run(
            self.run_id,
            RunStatus::Failed,
            ok + failed,
            ok,
            failed,
            keys,
            Some("push run interrupted"),
            crate::now_ms(),
        ) {
            tracing::error!(run_id = self.run_id, %error, "cannot mark interrupted push run as failed");
        }
    }
}

fn skipped(
    db: &Db,
    options: &PushOptions<'_>,
    reason: &str,
    unapproved_channel_ids: Vec<i64>,
) -> Result<PushSummary> {
    let now = crate::now_ms();
    if options.trigger == Trigger::Schedule
        && let Some(last) = db.last_schedule_run()?
        && last.status == RunStatus::Skipped
        && now - last.started_at_ms < SKIPPED_RUN_MIN_INTERVAL_MS
        && last.error.as_deref() == Some(reason)
    {
        return Ok(PushSummary {
            run: last,
            attempts: Vec::new(),
            unapproved_channel_ids,
            deduplicated: true,
        });
    }

    let run_id = db.create_push_run(options.trigger, options.schedule, now)?;
    db.finish_push_run(run_id, RunStatus::Skipped, 0, 0, 0, 0, Some(reason), now)?;
    let run = db
        .get_push_run(run_id)?
        .ok_or_else(|| anyhow::anyhow!("skipped run disappeared"))?;
    tracing::info!(run_id, reason, "push skipped");
    Ok(PushSummary {
        run,
        attempts: Vec::new(),
        unapproved_channel_ids,
        deduplicated: false,
    })
}

async fn fetch_channel(
    client: &NewApiClient,
    channel_id: i64,
    options: &PushOptions<'_>,
) -> Result<ChannelInfo, (NewApiError, u32)> {
    let mut attempts = 0u32;
    let max_attempts = options.max_attempts.max(1);
    loop {
        attempts += 1;
        match client.get_channel(channel_id).await {
            Ok(channel) => return Ok(channel),
            Err(error) => {
                if error.retryable()
                    && attempts < max_attempts
                    && let Some(delay) = retry_delay(&error, attempts, options.retry_delay_ms)
                {
                    sleep(Duration::from_millis(delay)).await;
                    continue;
                }
                return Err((error, attempts));
            }
        }
    }
}

async fn push_with_retry(
    client: &NewApiClient,
    channel_id: i64,
    keys: &[String],
    mode: KeyMode,
    options: &PushOptions<'_>,
    attempts: &mut u32,
) -> Result<UpdateOutcome, NewApiError> {
    let max_attempts = options.max_attempts.max(1);
    let mut used = 0u32;
    loop {
        used += 1;
        *attempts += 1;
        match client.update_channel_keys(channel_id, keys, mode).await {
            Ok(outcome) => return Ok(outcome),
            Err(error) => {
                if error.retryable()
                    && used < max_attempts
                    && let Some(delay) = retry_delay(&error, used, options.retry_delay_ms)
                {
                    sleep(Duration::from_millis(delay)).await;
                    continue;
                }
                return Err(error);
            }
        }
    }
}

fn retry_delay(error: &NewApiError, attempt: u32, base_ms: u64) -> Option<u64> {
    let backoff = base_ms.saturating_mul(1u64 << attempt.saturating_sub(1).min(5));
    let retry_after = error.retry_after_secs().map(|seconds| seconds * 1_000);
    let delay = backoff.max(retry_after.unwrap_or(0));
    (delay <= MAX_RETRY_WAIT_MS).then_some(delay)
}

fn format_ids(ids: &[i64]) -> String {
    if ids.is_empty() {
        "none".to_string()
    } else {
        ids.iter()
            .map(|id| format!("#{id}"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn truncate(value: &str) -> String {
    let mut text: String = value.chars().take(ERROR_SNIPPET_CHARS).collect();
    if value.chars().count() > ERROR_SNIPPET_CHARS {
        text.push('…');
    }
    text
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::model::KeyStatus;
    use crate::store::KeyFilter;
    use crate::test_support::{MockNewApi, MockReply};
    use crate::validation::{NormalizedIngest, RuleInput};

    use super::*;

    fn db() -> Db {
        Db::in_memory().unwrap()
    }

    fn ingest(db: &Db, key: &str, source: &str, model: &str, at: i64) {
        db.ingest_key(
            NormalizedIngest {
                key: key.into(),
                source: source.into(),
                models: vec![model.into()],
            },
            at,
        )
        .unwrap();
    }

    fn rule(db: &Db, source: &str, model: &str, channel_id: i64) {
        rule_with_mode(db, source, model, channel_id, KeyMode::Replace);
    }

    fn rule_with_mode(db: &Db, source: &str, model: &str, channel_id: i64, key_mode: KeyMode) {
        db.create_rule(
            RuleInput {
                source: source.into(),
                model: model.into(),
                channel_id,
                enabled: true,
                key_mode,
            },
            1_000,
        )
        .unwrap();
    }

    fn channel_reply_without_info(id: i64) -> MockReply {
        MockReply::ok(
            json!({
                "success": true,
                "data": {"id": id, "name": format!("Channel {id}"), "type": 1, "status": 1}
            })
            .to_string(),
        )
    }

    fn options<'a>(trigger: Trigger, confirm: &'a [i64]) -> PushOptions<'a> {
        PushOptions {
            trigger,
            schedule: Some("test"),
            confirm_channels: confirm,
            max_attempts: 3,
            retry_delay_ms: 1,
        }
    }

    #[tokio::test]
    async fn pushes_keys_to_a_confirmed_channel() {
        let db = db();
        ingest(&db, "sk-old", "src-a", "m1", 1_000);
        ingest(&db, "sk-new", "src-b", "m1", 2_000);
        rule(&db, "*", "m1", 2);
        let mock = MockNewApi::start().await;
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Manual, &[2]))
            .await
            .unwrap();

        assert_eq!(summary.run.status, RunStatus::Success);
        assert_eq!(summary.run.channels_total, 1);
        assert_eq!(summary.run.channels_ok, 1);
        assert_eq!(summary.run.keys_pushed, 2);
        assert!(summary.unapproved_channel_ids.is_empty());

        let puts = mock.put_requests();
        assert_eq!(puts.len(), 1);
        assert_eq!(puts[0].path, "/api/channel/");
        assert_eq!(puts[0].body["id"], 2);
        assert_eq!(puts[0].body["key"], "sk-new\nsk-old");
        assert_eq!(puts[0].body["key_mode"], "replace");
        assert!(db.approved_channel_ids().unwrap().contains(&2));

        let attempts = db.list_push_attempts(summary.run.id).unwrap();
        assert_eq!(attempts.len(), 1);
        assert!(attempts[0].success);
        assert_eq!(attempts[0].key_count, 2);
        assert_eq!(attempts[0].attempts, 1);
    }

    #[test]
    fn dropping_a_completion_guard_marks_the_run_failed() {
        let db = db();
        let run_id = db.create_push_run(Trigger::Manual, None, 1_000).unwrap();
        {
            let _guard = RunCompletion {
                db: &db,
                run_id,
                finished: false,
            };
        }
        let run = db.get_push_run(run_id).unwrap().unwrap();
        assert_eq!(run.status, RunStatus::Failed);
        assert_eq!(run.error.as_deref(), Some("push run interrupted"));
    }

    #[tokio::test]
    async fn unconfirmed_channels_make_a_push_partial() {
        let db = db();
        ingest(&db, "sk-a", "src", "m1", 1_000);
        rule(&db, "*", "*", 2);
        rule(&db, "*", "*", 3);
        db.approve_channels(&[2], KeyMode::Replace, 1_000).unwrap();
        let mock = MockNewApi::start().await;
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Manual, &[]))
            .await
            .unwrap();

        assert_eq!(summary.run.status, RunStatus::Partial);
        assert_eq!(summary.run.channels_total, 2);
        assert_eq!(summary.run.channels_ok, 1);
        assert_eq!(summary.run.channels_failed, 0);
        assert_eq!(summary.run.keys_pushed, 1);
        assert_eq!(summary.unapproved_channel_ids, vec![3]);
        assert!(summary.run.error.unwrap().contains("not confirmed"));
    }

    #[tokio::test]
    async fn unconfirmed_channels_are_not_contacted() {
        let db = db();
        ingest(&db, "sk-a", "src", "m1", 1_000);
        rule(&db, "*", "*", 2);
        let mock = MockNewApi::start().await;
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Schedule, &[]))
            .await
            .unwrap();

        assert_eq!(summary.run.status, RunStatus::Skipped);
        assert_eq!(summary.unapproved_channel_ids, vec![2]);
        assert!(summary.run.error.unwrap().contains("not confirmed"));
        assert!(mock.requests().is_empty());
    }

    #[tokio::test]
    async fn no_rules_produces_a_skipped_run() {
        let db = db();
        ingest(&db, "sk-a", "src", "m1", 1_000);
        let mock = MockNewApi::start().await;
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();
        let summary = run(&db, &client, &options(Trigger::Manual, &[]))
            .await
            .unwrap();
        assert_eq!(summary.run.status, RunStatus::Skipped);
        assert_eq!(summary.run.error.as_deref(), Some("no enabled rules"));
        assert!(mock.requests().is_empty());
    }

    #[tokio::test]
    async fn repeated_scheduled_skips_are_deduplicated() {
        let db = db();
        let mock = MockNewApi::start().await;
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();
        let first = run(&db, &client, &options(Trigger::Schedule, &[]))
            .await
            .unwrap();
        let second = run(&db, &client, &options(Trigger::Schedule, &[]))
            .await
            .unwrap();
        assert!(!first.deduplicated);
        assert!(second.deduplicated);
        assert_eq!(first.run.id, second.run.id);
        assert_eq!(db.list_push_runs(10, 0).unwrap().1, 1);

        let manual = run(&db, &client, &options(Trigger::Manual, &[]))
            .await
            .unwrap();
        assert!(!manual.deduplicated);
        assert_eq!(db.list_push_runs(10, 0).unwrap().1, 2);
    }

    #[tokio::test]
    async fn preflight_rejects_multiple_keys_on_a_single_key_channel() {
        let db = db();
        ingest(&db, "sk-a", "src-a", "m1", 1_000);
        ingest(&db, "sk-b", "src-b", "m1", 2_000);
        rule(&db, "*", "*", 2);
        let mock = MockNewApi::start().await;
        mock.set_multi_key(false);
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Manual, &[2]))
            .await
            .unwrap();

        assert_eq!(summary.run.status, RunStatus::Failed);
        assert!(summary.run.error.unwrap().contains("1 of 1"));
        assert!(mock.put_requests().is_empty());
        let attempts = db.list_push_attempts(summary.run.id).unwrap();
        assert!(attempts[0].error.as_deref().unwrap().contains("multi-key"));
    }

    #[tokio::test]
    async fn preflight_allows_one_key_on_a_single_key_channel() {
        let db = db();
        ingest(&db, "sk-a", "src-a", "m1", 1_000);
        rule(&db, "*", "*", 2);
        let mock = MockNewApi::start().await;
        mock.set_multi_key(false);
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();
        let summary = run(&db, &client, &options(Trigger::Manual, &[2]))
            .await
            .unwrap();
        assert_eq!(summary.run.status, RunStatus::Success);
        assert_eq!(mock.put_requests().len(), 1);
    }

    #[tokio::test]
    async fn append_mode_sends_append_key_mode() {
        let db = db();
        ingest(&db, "sk-a", "src-a", "m1", 1_000);
        rule_with_mode(&db, "*", "*", 2, KeyMode::Append);
        let mock = MockNewApi::start().await;
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Manual, &[2]))
            .await
            .unwrap();

        assert_eq!(summary.run.status, RunStatus::Success);
        let puts = mock.put_requests();
        assert_eq!(puts.len(), 1);
        assert_eq!(puts[0].body["key_mode"], "append");
    }

    #[tokio::test]
    async fn append_mode_fails_on_a_single_key_channel() {
        let db = db();
        ingest(&db, "sk-a", "src-a", "m1", 1_000);
        rule_with_mode(&db, "*", "*", 2, KeyMode::Append);
        let mock = MockNewApi::start().await;
        mock.set_multi_key(false);
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Manual, &[2]))
            .await
            .unwrap();

        assert_eq!(summary.run.status, RunStatus::Failed);
        assert!(mock.put_requests().is_empty());
        assert!(
            summary.attempts[0]
                .error
                .as_deref()
                .unwrap()
                .contains("multi-key")
        );
    }

    #[tokio::test]
    async fn append_mode_fails_when_multi_key_state_is_unknown() {
        let db = db();
        ingest(&db, "sk-a", "src-a", "m1", 1_000);
        rule_with_mode(&db, "*", "*", 2, KeyMode::Append);
        let mock = MockNewApi::start().await;
        mock.queue_channel(channel_reply_without_info(2));
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Manual, &[2]))
            .await
            .unwrap();

        assert_eq!(summary.run.status, RunStatus::Failed);
        assert!(mock.put_requests().is_empty());
        assert!(
            summary.attempts[0]
                .error
                .as_deref()
                .unwrap()
                .contains("multi-key")
        );
    }

    #[tokio::test]
    async fn replace_mode_accepts_one_key_when_multi_key_state_is_unknown() {
        let db = db();
        ingest(&db, "sk-a", "src-a", "m1", 1_000);
        rule(&db, "*", "*", 2);
        let mock = MockNewApi::start().await;
        mock.queue_channel(channel_reply_without_info(2));
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Manual, &[2]))
            .await
            .unwrap();

        assert_eq!(summary.run.status, RunStatus::Success);
        assert_eq!(mock.put_requests()[0].body["key_mode"], "replace");
    }

    #[tokio::test]
    async fn replace_mode_rejects_multiple_keys_when_multi_key_state_is_unknown() {
        let db = db();
        ingest(&db, "sk-a", "src-a", "m1", 1_000);
        ingest(&db, "sk-b", "src-b", "m1", 2_000);
        rule(&db, "*", "*", 2);
        let mock = MockNewApi::start().await;
        mock.queue_channel(channel_reply_without_info(2));
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Manual, &[2]))
            .await
            .unwrap();

        assert_eq!(summary.run.status, RunStatus::Failed);
        assert!(mock.put_requests().is_empty());
        assert!(
            summary.attempts[0]
                .error
                .as_deref()
                .unwrap()
                .contains("multi-key")
        );
    }

    #[tokio::test]
    async fn retries_retryable_update_errors() {
        let db = db();
        ingest(&db, "sk-a", "src", "m1", 1_000);
        rule(&db, "*", "*", 2);
        let mock = MockNewApi::start().await;
        mock.queue_put(MockReply::status(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        ));
        mock.queue_put(MockReply::status(axum::http::StatusCode::BAD_GATEWAY));
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();
        let summary = run(&db, &client, &options(Trigger::Manual, &[2]))
            .await
            .unwrap();
        assert_eq!(summary.run.status, RunStatus::Success);
        assert_eq!(mock.put_requests().len(), 3);
        let attempts = db.list_push_attempts(summary.run.id).unwrap();
        assert_eq!(attempts[0].attempts, 3);
        assert!(attempts[0].success);
    }

    #[tokio::test]
    async fn does_not_retry_permanent_update_errors() {
        let db = db();
        ingest(&db, "sk-a", "src", "m1", 1_000);
        rule(&db, "*", "*", 2);
        let mock = MockNewApi::start().await;
        mock.queue_put(MockReply::ok(
            r#"{"success":false,"message":"channel does not exist"}"#,
        ));
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();
        let summary = run(&db, &client, &options(Trigger::Manual, &[2]))
            .await
            .unwrap();
        assert_eq!(summary.run.status, RunStatus::Failed);
        assert_eq!(mock.put_requests().len(), 1);
        let attempts = db.list_push_attempts(summary.run.id).unwrap();
        assert_eq!(attempts[0].attempts, 1);
        assert!(
            attempts[0]
                .error
                .as_deref()
                .unwrap()
                .contains("does not exist")
        );
    }

    #[tokio::test]
    async fn partial_channel_failure_is_reported() {
        let db = db();
        ingest(&db, "sk-a", "src", "m1", 1_000);
        rule(&db, "*", "*", 2);
        rule(&db, "*", "*", 3);
        let mock = MockNewApi::start().await;
        mock.queue_put(MockReply::ok(r#"{"success":false,"message":"denied"}"#));
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();
        let summary = run(&db, &client, &options(Trigger::Manual, &[2, 3]))
            .await
            .unwrap();
        assert_eq!(summary.run.status, RunStatus::Partial);
        assert_eq!(summary.run.channels_ok, 1);
        assert_eq!(summary.run.channels_failed, 1);
        assert_eq!(summary.attempts.len(), 2);
    }

    #[tokio::test]
    async fn invalidated_keys_are_not_pushed() {
        let db = db();
        ingest(&db, "sk-old", "src", "m1", 1_000);
        ingest(&db, "sk-new", "src", "m1", 2_000);
        rule(&db, "*", "*", 2);
        let mock = MockNewApi::start().await;
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();
        run(&db, &client, &options(Trigger::Manual, &[2]))
            .await
            .unwrap();
        let body = &mock.put_requests()[0].body;
        assert_eq!(body["key"], "sk-new");
        let (keys, _) = db
            .list_keys(&KeyFilter {
                status: Some(KeyStatus::Invalidated),
                limit: 10,
                offset: 0,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(keys.len(), 1);
    }

    #[tokio::test]
    async fn preview_exposes_approval_state_and_unmatched_keys() {
        let db = db();
        ingest(&db, "sk-a", "src-a", "m1", 1_000);
        ingest(&db, "sk-b", "src-b", "m2", 2_000);
        rule(&db, "src-a", "m1", 2);
        let preview = preview(&db).unwrap();
        assert_eq!(preview.channels.len(), 1);
        assert!(!preview.channels[0].approved);
        assert_eq!(preview.unapproved_channel_ids, vec![2]);
        assert_eq!(preview.unmatched.len(), 1);
        assert_eq!(preview.total_active_keys, 2);
    }
}
