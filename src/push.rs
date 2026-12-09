use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{Duration, Instant};

use anyhow::Result;
use serde::Serialize;
use tokio::time::sleep;

use crate::matching::{ChannelGroup, GroupedKey, build_plan};
use crate::model::{
    ChannelApproval, ChannelRule, KeyMode, PushAttempt, PushRun, RunStatus, Trigger,
};
use crate::newapi::{ChannelInfo, NewApiClient, NewApiError, UpdateOutcome};
use crate::store::{Db, NewPushAttempt, PlanSnapshot, SETTING_NEWAPI_HOST, SETTING_NEWAPI_TOKEN};

pub const SKIPPED_RUN_MIN_INTERVAL_MS: i64 = 300_000;
pub const MAX_RETRY_WAIT_MS: u64 = 30_000;
const ERROR_SNIPPET_CHARS: usize = 800;

#[derive(Debug, Clone, Serialize)]
pub struct PreviewChannel {
    pub channel_id: i64,
    pub approved: bool,
    pub approved_key_mode: Option<KeyMode>,
    pub enable_all_after_push: bool,
    pub key_mode: KeyMode,
    pub requires_reauthorization: bool,
    pub keys: Vec<GroupedKey>,
    pub matching_key_count: i64,
    pub replace_key_count: i64,
    pub append_key_count: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct PushPreview {
    pub host: Option<String>,
    pub channels: Vec<PreviewChannel>,
    pub unmatched: Vec<GroupedKey>,
    pub total_active_keys: i64,
    pub unapproved_channel_ids: Vec<i64>,
    pub requires_reauthorization_channel_ids: Vec<i64>,
}

#[derive(Debug, Clone)]
pub struct PushOptions<'a> {
    pub trigger: Trigger,
    pub schedule: Option<&'a str>,
    pub max_attempts: u32,
    pub retry_delay_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct PushSummary {
    pub run: PushRun,
    pub attempts: Vec<PushAttempt>,
    pub unapproved_channel_ids: Vec<i64>,
    pub requires_reauthorization_channel_ids: Vec<i64>,
    pub deduplicated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PushAuthorizationState {
    Approved,
    RequiresReauthorization,
    Unapproved,
}

/// Approval `Replace` covers both modes. Approval `Append` covers only `Append`.
fn push_authorization_state(
    approved_key_mode: Option<KeyMode>,
    plan_key_mode: KeyMode,
) -> PushAuthorizationState {
    match approved_key_mode {
        None => PushAuthorizationState::Unapproved,
        Some(KeyMode::Append) if plan_key_mode == KeyMode::Replace => {
            PushAuthorizationState::RequiresReauthorization
        }
        Some(_) => PushAuthorizationState::Approved,
    }
}

fn approvals_by_channel(snapshot: &PlanSnapshot) -> HashMap<i64, ChannelApproval> {
    snapshot
        .approvals
        .iter()
        .map(|approval| (approval.channel_id, approval.clone()))
        .collect()
}

pub fn preview(db: &Db) -> Result<PushPreview> {
    let snapshot = db.plan_snapshot()?;
    let plan = build_plan(&snapshot.keys, &snapshot.rules);
    let approvals = approvals_by_channel(&snapshot);
    let host = db
        .get_setting(SETTING_NEWAPI_HOST)?
        .map(|host| host.trim().to_string())
        .filter(|host| !host.is_empty());

    let mut unapproved_channel_ids = Vec::new();
    let mut requires_reauthorization_channel_ids = Vec::new();
    let channels: Vec<PreviewChannel> = plan
        .channels
        .into_iter()
        .map(|channel| {
            let approval = approvals.get(&channel.channel_id);
            let approved_key_mode = approval.map(|approval| approval.approved_key_mode);
            let state = push_authorization_state(approved_key_mode, channel.key_mode);
            match state {
                PushAuthorizationState::Approved => {}
                PushAuthorizationState::RequiresReauthorization => {
                    requires_reauthorization_channel_ids.push(channel.channel_id);
                }
                PushAuthorizationState::Unapproved => {
                    unapproved_channel_ids.push(channel.channel_id);
                }
            }
            PreviewChannel {
                channel_id: channel.channel_id,
                approved: approved_key_mode.is_some(),
                approved_key_mode,
                enable_all_after_push: approval
                    .map(|approval| approval.enable_all_for(channel.key_mode))
                    .unwrap_or(channel.key_mode == KeyMode::Replace),
                key_mode: channel.key_mode,
                requires_reauthorization: state == PushAuthorizationState::RequiresReauthorization,
                matching_key_count: channel.keys.len() as i64,
                replace_key_count: channel.replace_key_count,
                append_key_count: channel.append_key_count,
                keys: channel.keys,
            }
        })
        .collect();

    Ok(PushPreview {
        host,
        channels,
        unmatched: plan.unmatched,
        total_active_keys: plan.total_active_keys,
        unapproved_channel_ids,
        requires_reauthorization_channel_ids,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorizationState {
    ReadyToAuthorize,
    WaitingForKeys,
    RequiresReauthorization,
    RulesDisabled,
    Approved,
    ApprovedWaitingForKeys,
    ApprovedNoPlan,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuthorizationRuleView {
    pub id: i64,
    pub subscription: String,
    pub model: String,
    pub enabled: bool,
    pub key_mode: KeyMode,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuthorizationItem {
    pub channel_id: i64,
    pub approved: bool,
    pub approved_at_ms: Option<i64>,
    pub approved_key_mode: Option<KeyMode>,
    pub enable_all_after_push: bool,
    pub key_mode: Option<KeyMode>,
    pub preauthorize_key_mode: Option<KeyMode>,
    pub matching_key_count: i64,
    pub replace_key_count: i64,
    pub append_key_count: i64,
    pub enabled_rule_count: i64,
    pub disabled_rule_count: i64,
    pub state: AuthorizationState,
    pub rules: Vec<AuthorizationRuleView>,
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct AuthorizationSummary {
    pub ready_to_authorize: i64,
    pub waiting_for_keys: i64,
    pub requires_reauthorization: i64,
    pub rules_disabled: i64,
    pub approved: i64,
    pub approved_waiting_for_keys: i64,
    pub approved_no_plan: i64,
    pub approved_total: i64,
    pub actionable_total: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuthorizationOverview {
    pub host: Option<String>,
    pub newapi_configured: bool,
    pub items: Vec<AuthorizationItem>,
    pub summary: AuthorizationSummary,
}

fn classify_authorization(
    approved: bool,
    approved_key_mode: Option<KeyMode>,
    key_mode: Option<KeyMode>,
    enabled_rule_count: i64,
) -> AuthorizationState {
    if approved {
        if enabled_rule_count == 0 {
            return AuthorizationState::ApprovedNoPlan;
        }
        return match (key_mode, approved_key_mode) {
            (Some(KeyMode::Replace), Some(KeyMode::Append)) => {
                AuthorizationState::RequiresReauthorization
            }
            (Some(_), Some(_)) => AuthorizationState::Approved,
            _ => AuthorizationState::ApprovedWaitingForKeys,
        };
    }
    if enabled_rule_count == 0 {
        AuthorizationState::RulesDisabled
    } else if key_mode.is_some() {
        AuthorizationState::ReadyToAuthorize
    } else {
        AuthorizationState::WaitingForKeys
    }
}

/// Build the channel authorization overview from one plan snapshot.
///
/// The item set is all channels referenced by rules, plus all approved
/// channels. This reader does not call NewAPI.
pub fn authorization_overview(db: &Db) -> Result<AuthorizationOverview> {
    let snapshot = db.plan_snapshot()?;
    let plan = build_plan(&snapshot.keys, &snapshot.rules);

    let plan_channels: HashMap<i64, (KeyMode, i64, i64, i64)> = plan
        .channels
        .iter()
        .map(|channel| {
            (
                channel.channel_id,
                (
                    channel.key_mode,
                    channel.keys.len() as i64,
                    channel.replace_key_count,
                    channel.append_key_count,
                ),
            )
        })
        .collect();
    let approvals: HashMap<i64, &ChannelApproval> = snapshot
        .approvals
        .iter()
        .map(|approval| (approval.channel_id, approval))
        .collect();
    let mut rules_by_channel: BTreeMap<i64, Vec<&ChannelRule>> = BTreeMap::new();
    for rule in &snapshot.rules {
        rules_by_channel
            .entry(rule.channel_id)
            .or_default()
            .push(rule);
    }

    let mut channel_ids: BTreeSet<i64> = rules_by_channel.keys().copied().collect();
    channel_ids.extend(approvals.keys().copied());

    let mut summary = AuthorizationSummary::default();
    let mut items = Vec::with_capacity(channel_ids.len());
    for channel_id in channel_ids {
        let rules: &[&ChannelRule] = rules_by_channel
            .get(&channel_id)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let enabled_rule_count = rules.iter().filter(|rule| rule.enabled).count() as i64;
        let disabled_rule_count = rules.len() as i64 - enabled_rule_count;
        let preauthorize_key_mode = if rules
            .iter()
            .any(|rule| rule.enabled && rule.key_mode == KeyMode::Replace)
        {
            Some(KeyMode::Replace)
        } else if rules.iter().any(|rule| rule.enabled) {
            Some(KeyMode::Append)
        } else {
            None
        };
        let (key_mode, matching_key_count, replace_key_count, append_key_count) = plan_channels
            .get(&channel_id)
            .map(|(mode, count, replace_count, append_count)| {
                (Some(*mode), *count, *replace_count, *append_count)
            })
            .unwrap_or((None, 0, 0, 0));
        let approval = approvals.get(&channel_id).copied();
        let approved = approval.is_some();
        let approved_key_mode = approval.map(|approval| approval.approved_key_mode);
        let approved_at_ms = approval.map(|approval| approval.approved_at_ms);
        let enable_all_after_push = match (approval, key_mode.or(preauthorize_key_mode)) {
            (Some(approval), Some(mode)) => approval.enable_all_for(mode),
            (Some(approval), None) => approval.enable_all_after_push,
            (None, Some(mode)) => mode == KeyMode::Replace,
            (None, None) => true,
        };
        let state =
            classify_authorization(approved, approved_key_mode, key_mode, enabled_rule_count);
        match state {
            AuthorizationState::ReadyToAuthorize => summary.ready_to_authorize += 1,
            AuthorizationState::WaitingForKeys => summary.waiting_for_keys += 1,
            AuthorizationState::RequiresReauthorization => summary.requires_reauthorization += 1,
            AuthorizationState::RulesDisabled => summary.rules_disabled += 1,
            AuthorizationState::Approved => summary.approved += 1,
            AuthorizationState::ApprovedWaitingForKeys => summary.approved_waiting_for_keys += 1,
            AuthorizationState::ApprovedNoPlan => summary.approved_no_plan += 1,
        }
        items.push(AuthorizationItem {
            channel_id,
            approved,
            approved_at_ms,
            approved_key_mode,
            enable_all_after_push,
            key_mode,
            preauthorize_key_mode,
            matching_key_count,
            replace_key_count,
            append_key_count,
            enabled_rule_count,
            disabled_rule_count,
            state,
            rules: rules
                .iter()
                .map(|rule| AuthorizationRuleView {
                    id: rule.id,
                    subscription: rule.subscription.clone(),
                    model: rule.model.clone(),
                    enabled: rule.enabled,
                    key_mode: rule.key_mode,
                })
                .collect(),
        });
    }
    summary.approved_total = summary.approved
        + summary.approved_waiting_for_keys
        + summary.approved_no_plan
        + summary.requires_reauthorization;
    summary.actionable_total = summary.ready_to_authorize + summary.requires_reauthorization;

    let host = db
        .get_setting(SETTING_NEWAPI_HOST)?
        .map(|host| host.trim().to_string())
        .filter(|host| !host.is_empty());
    let token = db.get_setting(SETTING_NEWAPI_TOKEN)?.unwrap_or_default();
    let newapi_configured = host.is_some() && !token.trim().is_empty();

    Ok(AuthorizationOverview {
        host,
        newapi_configured,
        items,
        summary,
    })
}

pub async fn run(db: &Db, client: &NewApiClient, options: &PushOptions<'_>) -> Result<PushSummary> {
    let now = crate::now_ms();
    let snapshot = db.plan_snapshot()?;
    let plan = build_plan(&snapshot.keys, &snapshot.rules);
    let approvals = approvals_by_channel(&snapshot);

    if !snapshot.rules.iter().any(|rule| rule.enabled) {
        return skipped(db, options, "no enabled rules", Vec::new(), Vec::new(), 0);
    }
    if plan.channels.is_empty() {
        return skipped(db, options, "no matching keys", Vec::new(), Vec::new(), 0);
    }

    let mut states = Vec::with_capacity(plan.channels.len());
    let mut approved_count = 0i64;
    let mut unapproved_channel_ids = Vec::new();
    let mut requires_reauthorization_channel_ids = Vec::new();
    for channel in &plan.channels {
        let approved_key_mode = approvals
            .get(&channel.channel_id)
            .map(|approval| approval.approved_key_mode);
        let state = push_authorization_state(approved_key_mode, channel.key_mode);
        match state {
            PushAuthorizationState::Approved => approved_count += 1,
            PushAuthorizationState::RequiresReauthorization => {
                requires_reauthorization_channel_ids.push(channel.channel_id);
            }
            PushAuthorizationState::Unapproved => unapproved_channel_ids.push(channel.channel_id),
        }
        states.push(state);
    }

    if approved_count == 0 && requires_reauthorization_channel_ids.is_empty() {
        let reason = format!(
            "channels are not confirmed: {}",
            format_ids(&unapproved_channel_ids)
        );
        let channels_total = plan.channels.len() as i64;
        return skipped(
            db,
            options,
            &reason,
            unapproved_channel_ids,
            Vec::new(),
            channels_total,
        );
    }

    let run_id = db.create_push_run(options.trigger, options.schedule, now)?;
    let mut completion = RunCompletion {
        db,
        run_id,
        finished: false,
    };
    let mut channels_ok = 0i64;
    let mut failed_approved = 0i64;
    let mut keys_pushed = 0i64;

    for (channel, state) in plan.channels.iter().zip(states.iter()) {
        match state {
            PushAuthorizationState::Unapproved => {}
            PushAuthorizationState::RequiresReauthorization => {
                let error = format!(
                    "渠道 #{} 当前计划使用覆盖，但授权是追加。请重新预览并授权覆盖。",
                    channel.channel_id
                );
                db.insert_push_attempt(NewPushAttempt {
                    run_id,
                    channel_id: channel.channel_id,
                    key_count: channel.keys.len() as i64,
                    attempts: 0,
                    http_status: None,
                    success: false,
                    response: None,
                    error: Some(&error),
                    enable_all_attempted: false,
                    enable_all_success: None,
                    enable_all_http_status: None,
                    enable_all_count: None,
                    enable_all_attempts: 0,
                    enable_all_error: None,
                    duration_ms: 0,
                    created_at_ms: crate::now_ms(),
                })?;
            }
            PushAuthorizationState::Approved => {
                let key_values: Vec<String> =
                    channel.keys.iter().map(|key| key.key.clone()).collect();
                let started = Instant::now();
                let mut attempts = 0u32;
                let mut http_status = None;
                let mut response = None;
                let mut success = false;
                let mut error = None;
                let mut fetched: Option<ChannelInfo> = None;

                match fetch_channel(client, channel.channel_id, options).await {
                    Ok(channel_info) => {
                        if let Some(message) = preflight_error(channel, &channel_info) {
                            attempts = 1;
                            error = Some(message);
                        }
                        fetched = Some(channel_info);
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

                let mut enable_all_attempted = false;
                let mut enable_all_success = None;
                let mut enable_all_http_status = None;
                let mut enable_all_count = None;
                let mut enable_all_attempts = 0u32;
                let mut enable_all_error = None;

                if success
                    && approvals
                        .get(&channel.channel_id)
                        .map(|approval| approval.enable_all_for(channel.key_mode))
                        .unwrap_or(channel.key_mode == KeyMode::Replace)
                    && let Some(channel_info) = &fetched
                {
                    let disabled = channel_info.disabled_key_count();
                    enable_all_count = disabled;
                    let is_multi_key = channel_info.multi_key_state() == Some(true);
                    if is_multi_key && disabled.is_none_or(|count| count > 0) {
                        enable_all_attempted = true;
                        match enable_all_with_retry(
                            client,
                            channel.channel_id,
                            options,
                            &mut enable_all_attempts,
                        )
                        .await
                        {
                            Ok(outcome) => {
                                enable_all_success = Some(true);
                                enable_all_http_status = Some(outcome.http_status);
                            }
                            Err(failure) => {
                                enable_all_success = Some(false);
                                enable_all_http_status = failure.http_status();
                                let message = format!(
                                    "Key 已写入，但启用全部密钥失败：{}",
                                    truncate(&failure.to_string())
                                );
                                enable_all_error = Some(message.clone());
                                error = Some(message);
                                success = false;
                            }
                        }
                    }
                }

                if success {
                    channels_ok += 1;
                    keys_pushed += key_values.len() as i64;
                } else {
                    failed_approved += 1;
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
                    enable_all_attempted,
                    enable_all_success,
                    enable_all_http_status: enable_all_http_status.map(i64::from),
                    enable_all_count,
                    enable_all_attempts: i64::from(enable_all_attempts),
                    enable_all_error: enable_all_error.as_deref(),
                    duration_ms: started.elapsed().as_millis() as i64,
                    created_at_ms: crate::now_ms(),
                })?;
            }
        }
    }

    let reauth_count = requires_reauthorization_channel_ids.len() as i64;
    let unapproved_count = unapproved_channel_ids.len() as i64;
    let channels_total = plan.channels.len() as i64;
    let channels_failed = failed_approved + reauth_count;
    let status = if approved_count == 0 {
        RunStatus::Failed
    } else if channels_failed == 0 && unapproved_count == 0 {
        RunStatus::Success
    } else if channels_ok > 0 {
        RunStatus::Partial
    } else {
        RunStatus::Failed
    };

    let mut reasons = Vec::new();
    if failed_approved > 0 {
        reasons.push(format!(
            "{failed_approved} of {approved_count} attempted channel(s) failed"
        ));
    }
    if reauth_count > 0 {
        reasons.push(format!(
            "{reauth_count} channel(s) require reauthorization: {}",
            format_ids(&requires_reauthorization_channel_ids)
        ));
    }
    if unapproved_count > 0 {
        reasons.push(format!(
            "{unapproved_count} channel(s) are not confirmed: {}",
            format_ids(&unapproved_channel_ids)
        ));
    }
    let run_error = (!reasons.is_empty()).then(|| reasons.join("; "));
    db.finish_push_run(
        run_id,
        status,
        channels_total,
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
        requires_reauthorization_channel_ids,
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

fn preflight_error(channel: &ChannelGroup, channel_info: &ChannelInfo) -> Option<String> {
    let multi_key_state = channel_info.multi_key_state();
    match channel.key_mode {
        KeyMode::Append => match multi_key_state {
            Some(true) => None,
            Some(false) => Some(format!(
                "渠道 #{} 是单 Key 渠道，不能追加。请改用覆盖方式，或在 NewAPI 中启用多 Key 模式。",
                channel.channel_id
            )),
            None => Some(format!(
                "无法确认渠道模式，渠道 #{} 不能追加。请在 NewAPI 中确认多 Key 模式后再试。",
                channel.channel_id
            )),
        },
        KeyMode::Replace => {
            let key_count = channel.keys.len();
            if key_count <= 1 {
                return None;
            }
            match multi_key_state {
                Some(true) => None,
                Some(false) => Some(format!(
                    "渠道 #{} 是单 Key 渠道，不能写入 {} 个 Key。请只保留一个 Key，或在 NewAPI 中启用多 Key 模式。",
                    channel.channel_id, key_count
                )),
                None => Some(format!(
                    "无法确认渠道模式，渠道 #{} 不能写入 {} 个 Key。请在 NewAPI 中确认多 Key 模式后再试。",
                    channel.channel_id, key_count
                )),
            }
        }
    }
}

fn skipped(
    db: &Db,
    options: &PushOptions<'_>,
    reason: &str,
    unapproved_channel_ids: Vec<i64>,
    requires_reauthorization_channel_ids: Vec<i64>,
    channels_total: i64,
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
            requires_reauthorization_channel_ids,
            deduplicated: true,
        });
    }

    let run_id = db.create_push_run(options.trigger, options.schedule, now)?;
    db.finish_push_run(
        run_id,
        RunStatus::Skipped,
        channels_total,
        0,
        0,
        0,
        Some(reason),
        now,
    )?;
    let run = db
        .get_push_run(run_id)?
        .ok_or_else(|| anyhow::anyhow!("skipped run disappeared"))?;
    tracing::info!(run_id, reason, "push skipped");
    Ok(PushSummary {
        run,
        attempts: Vec::new(),
        unapproved_channel_ids,
        requires_reauthorization_channel_ids,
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

async fn enable_all_with_retry(
    client: &NewApiClient,
    channel_id: i64,
    options: &PushOptions<'_>,
    attempts: &mut u32,
) -> Result<UpdateOutcome, NewApiError> {
    let max_attempts = options.max_attempts.max(1);
    let mut used = 0u32;
    loop {
        used += 1;
        *attempts += 1;
        match client.enable_all_keys(channel_id).await {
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
    use axum::http::StatusCode;
    use serde_json::json;

    use crate::model::KeyStatus;
    use crate::store::KeyFilter;
    use crate::test_support::{MockNewApi, MockReply};
    use crate::validation::{NormalizedIngest, RuleInput};

    use super::*;

    fn db() -> Db {
        Db::in_memory().unwrap()
    }

    fn ingest(db: &Db, key: &str, subscription: &str, model: &str, at: i64) {
        db.ingest_key(
            NormalizedIngest {
                key: key.into(),
                subscription: subscription.into(),
                models: vec![model.into()],
            },
            at,
        )
        .unwrap();
    }

    fn rule(db: &Db, subscription: &str, model: &str, channel_id: i64) {
        rule_with_mode(db, subscription, model, channel_id, KeyMode::Replace);
    }

    fn rule_with_mode(
        db: &Db,
        subscription: &str,
        model: &str,
        channel_id: i64,
        key_mode: KeyMode,
    ) {
        db.create_rule(
            RuleInput {
                subscription: subscription.into(),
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

    fn options(trigger: Trigger) -> PushOptions<'static> {
        PushOptions {
            trigger,
            schedule: Some("test"),
            max_attempts: 3,
            retry_delay_ms: 1,
        }
    }

    fn approve(db: &Db, channel_id: i64, mode: KeyMode) {
        db.approve_channels(&[channel_id], mode, 1_000).unwrap();
    }

    fn approve_checked(db: &Db, channel_id: i64, mode: KeyMode, enable_all_after_push: bool) {
        db.set_setting(SETTING_NEWAPI_HOST, "https://newapi.example")
            .unwrap();
        db.approve_channel_checked(
            channel_id,
            "https://newapi.example",
            mode,
            enable_all_after_push,
            1_000,
        )
        .unwrap();
    }

    fn put_bodies(mock: &MockNewApi) -> Vec<serde_json::Value> {
        mock.put_requests()
            .into_iter()
            .map(|request| request.body)
            .collect()
    }

    #[tokio::test]
    async fn pushes_keys_to_a_confirmed_channel() {
        let db = db();
        ingest(&db, "sk-old", "src-a", "m1", 1_000);
        ingest(&db, "sk-new", "src-b", "m1", 2_000);
        rule(&db, "*", "m1", 2);
        approve(&db, 2, KeyMode::Replace);
        let mock = MockNewApi::start().await;
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Manual)).await.unwrap();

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

    #[tokio::test]
    async fn replace_push_enables_all_keys_after_a_successful_write() {
        let db = db();
        ingest(&db, "sk-a", "src-a", "m1", 1_000);
        rule(&db, "*", "m1", 2);
        approve_checked(&db, 2, KeyMode::Replace, true);
        let mock = MockNewApi::start().await;
        mock.set_multi_key_status(json!({"1": 2}));
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Manual)).await.unwrap();

        assert_eq!(summary.run.status, RunStatus::Success);
        let manage = mock.manage_requests();
        assert_eq!(manage.len(), 1);
        assert_eq!(
            manage[0].body,
            json!({"channel_id": 2, "action": "enable_all_keys"})
        );

        let attempt = db
            .list_push_attempts(summary.run.id)
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        assert!(attempt.success);
        assert!(attempt.enable_all_attempted);
        assert_eq!(attempt.enable_all_success, Some(true));
        assert_eq!(attempt.enable_all_count, Some(1));
        assert_eq!(attempt.enable_all_attempts, 1);
    }

    #[tokio::test]
    async fn replace_push_skips_enable_all_when_no_key_is_disabled() {
        let db = db();
        ingest(&db, "sk-a", "src-a", "m1", 1_000);
        rule(&db, "*", "m1", 2);
        approve_checked(&db, 2, KeyMode::Replace, true);
        let mock = MockNewApi::start().await;
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Manual)).await.unwrap();

        assert!(mock.manage_requests().is_empty());
        let attempt = db
            .list_push_attempts(summary.run.id)
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        assert!(!attempt.enable_all_attempted);
        assert_eq!(attempt.enable_all_success, None);
        assert_eq!(attempt.enable_all_count, Some(0));
    }

    #[tokio::test]
    async fn replace_push_respects_an_explicit_opt_out() {
        let db = db();
        ingest(&db, "sk-a", "src-a", "m1", 1_000);
        rule(&db, "*", "m1", 2);
        approve_checked(&db, 2, KeyMode::Replace, false);
        let mock = MockNewApi::start().await;
        mock.set_multi_key_status(json!({"1": 2}));
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Manual)).await.unwrap();

        assert_eq!(summary.run.status, RunStatus::Success);
        assert!(mock.manage_requests().is_empty());
        let attempt = db
            .list_push_attempts(summary.run.id)
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        assert!(!attempt.enable_all_attempted);
        assert_eq!(attempt.enable_all_count, None);
    }

    #[tokio::test]
    async fn append_push_enables_all_keys_when_requested() {
        let db = db();
        ingest(&db, "sk-a", "src-a", "m1", 1_000);
        rule_with_mode(&db, "*", "m1", 2, KeyMode::Append);
        approve_checked(&db, 2, KeyMode::Append, true);
        let mock = MockNewApi::start().await;
        mock.set_multi_key_status(json!({"0": 2}));
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Manual)).await.unwrap();

        assert_eq!(summary.run.status, RunStatus::Success);
        assert_eq!(mock.manage_requests().len(), 1);
        let attempt = db
            .list_push_attempts(summary.run.id)
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        assert_eq!(attempt.enable_all_success, Some(true));
    }

    #[tokio::test]
    async fn append_push_does_not_enable_all_by_default() {
        let db = db();
        ingest(&db, "sk-a", "src-a", "m1", 1_000);
        rule_with_mode(&db, "*", "m1", 2, KeyMode::Append);
        approve(&db, 2, KeyMode::Append);
        let mock = MockNewApi::start().await;
        mock.set_multi_key_status(json!({"0": 2}));
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Manual)).await.unwrap();

        assert_eq!(summary.run.status, RunStatus::Success);
        assert!(mock.manage_requests().is_empty());
        let attempt = db
            .list_push_attempts(summary.run.id)
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        assert!(!attempt.enable_all_attempted);
    }

    #[tokio::test]
    async fn single_key_channel_skips_enable_all() {
        let db = db();
        ingest(&db, "sk-a", "src-a", "m1", 1_000);
        rule(&db, "*", "m1", 2);
        approve_checked(&db, 2, KeyMode::Replace, true);
        let mock = MockNewApi::start().await;
        mock.set_multi_key(false);
        mock.set_multi_key_status(json!({"0": 2}));
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Manual)).await.unwrap();

        assert!(mock.manage_requests().is_empty());
        let attempt = db
            .list_push_attempts(summary.run.id)
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        assert!(!attempt.enable_all_attempted);
    }

    #[tokio::test]
    async fn enable_all_failure_marks_the_channel_failed() {
        let db = db();
        ingest(&db, "sk-a", "src-a", "m1", 1_000);
        rule(&db, "*", "m1", 2);
        approve_checked(&db, 2, KeyMode::Replace, true);
        let mock = MockNewApi::start().await;
        mock.set_multi_key_status(json!({"1": 2}));
        mock.queue_manage(MockReply::status(StatusCode::INTERNAL_SERVER_ERROR));
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();
        let mut options = options(Trigger::Manual);
        options.max_attempts = 1;

        let summary = run(&db, &client, &options).await.unwrap();

        assert_eq!(summary.run.status, RunStatus::Failed);
        assert_eq!(summary.run.keys_pushed, 0);
        let attempt = db
            .list_push_attempts(summary.run.id)
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        assert!(!attempt.success);
        assert!(attempt.enable_all_attempted);
        assert_eq!(attempt.enable_all_success, Some(false));
        assert_eq!(attempt.enable_all_http_status, Some(500));
        assert_eq!(attempt.enable_all_attempts, 1);
        assert!(
            attempt
                .error
                .as_deref()
                .is_some_and(|error| error.contains("启用全部密钥失败"))
        );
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

        let summary = run(&db, &client, &options(Trigger::Manual)).await.unwrap();

        assert_eq!(summary.run.status, RunStatus::Partial);
        assert_eq!(summary.run.channels_total, 2);
        assert_eq!(summary.run.channels_ok, 1);
        assert_eq!(summary.run.channels_failed, 0);
        assert_eq!(summary.run.keys_pushed, 1);
        assert_eq!(summary.unapproved_channel_ids, vec![3]);
        assert!(summary.requires_reauthorization_channel_ids.is_empty());
        assert!(summary.run.error.unwrap().contains("not confirmed"));
    }

    #[tokio::test]
    async fn unconfirmed_channels_are_not_contacted() {
        let db = db();
        ingest(&db, "sk-a", "src", "m1", 1_000);
        rule(&db, "*", "*", 2);
        let mock = MockNewApi::start().await;
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Schedule))
            .await
            .unwrap();

        assert_eq!(summary.run.status, RunStatus::Skipped);
        assert_eq!(summary.run.channels_total, 1);
        assert_eq!(summary.unapproved_channel_ids, vec![2]);
        assert!(summary.requires_reauthorization_channel_ids.is_empty());
        assert!(summary.run.error.unwrap().contains("not confirmed"));
        assert!(mock.requests().is_empty());
    }

    #[tokio::test]
    async fn no_rules_produces_a_skipped_run() {
        let db = db();
        ingest(&db, "sk-a", "src", "m1", 1_000);
        let mock = MockNewApi::start().await;
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();
        let summary = run(&db, &client, &options(Trigger::Manual)).await.unwrap();
        assert_eq!(summary.run.status, RunStatus::Skipped);
        assert_eq!(summary.run.error.as_deref(), Some("no enabled rules"));
        assert!(mock.requests().is_empty());
    }

    #[tokio::test]
    async fn repeated_scheduled_skips_are_deduplicated() {
        let db = db();
        let mock = MockNewApi::start().await;
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();
        let first = run(&db, &client, &options(Trigger::Schedule))
            .await
            .unwrap();
        let second = run(&db, &client, &options(Trigger::Schedule))
            .await
            .unwrap();
        assert!(!first.deduplicated);
        assert!(second.deduplicated);
        assert_eq!(first.run.id, second.run.id);
        assert_eq!(db.list_push_runs(10, 0).unwrap().1, 1);

        let manual = run(&db, &client, &options(Trigger::Manual)).await.unwrap();
        assert!(!manual.deduplicated);
        assert_eq!(db.list_push_runs(10, 0).unwrap().1, 2);
    }

    #[tokio::test]
    async fn preflight_rejects_multiple_keys_on_a_single_key_channel() {
        let db = db();
        ingest(&db, "sk-a", "src-a", "m1", 1_000);
        ingest(&db, "sk-b", "src-b", "m1", 2_000);
        rule(&db, "*", "*", 2);
        approve(&db, 2, KeyMode::Replace);
        let mock = MockNewApi::start().await;
        mock.set_multi_key(false);
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Manual)).await.unwrap();

        assert_eq!(summary.run.status, RunStatus::Failed);
        assert!(summary.run.error.unwrap().contains("1 of 1"));
        assert!(mock.put_requests().is_empty());
        let attempts = db.list_push_attempts(summary.run.id).unwrap();
        assert!(
            attempts[0]
                .error
                .as_deref()
                .unwrap()
                .contains("单 Key 渠道")
        );
    }

    #[tokio::test]
    async fn preflight_allows_one_key_on_a_single_key_channel() {
        let db = db();
        ingest(&db, "sk-a", "src-a", "m1", 1_000);
        rule(&db, "*", "*", 2);
        approve(&db, 2, KeyMode::Replace);
        let mock = MockNewApi::start().await;
        mock.set_multi_key(false);
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();
        let summary = run(&db, &client, &options(Trigger::Manual)).await.unwrap();
        assert_eq!(summary.run.status, RunStatus::Success);
        assert_eq!(mock.put_requests().len(), 1);
    }

    #[tokio::test]
    async fn append_channel_sends_append_key_mode() {
        let db = db();
        ingest(&db, "sk-a", "src-a", "m1", 1_000);
        rule_with_mode(&db, "*", "*", 2, KeyMode::Append);
        approve(&db, 2, KeyMode::Append);
        let mock = MockNewApi::start().await;
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Manual)).await.unwrap();

        assert_eq!(summary.run.status, RunStatus::Success);
        let puts = put_bodies(&mock);
        assert_eq!(puts.len(), 1);
        assert_eq!(puts[0]["key_mode"], "append");
    }

    #[tokio::test]
    async fn append_mode_fails_on_a_single_key_channel() {
        let db = db();
        ingest(&db, "sk-a", "src-a", "m1", 1_000);
        rule_with_mode(&db, "*", "*", 2, KeyMode::Append);
        approve(&db, 2, KeyMode::Append);
        let mock = MockNewApi::start().await;
        mock.set_multi_key(false);
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Manual)).await.unwrap();

        assert_eq!(summary.run.status, RunStatus::Failed);
        assert!(mock.put_requests().is_empty());
        assert_eq!(
            summary.attempts[0].error.as_deref(),
            Some(
                "渠道 #2 是单 Key 渠道，不能追加。请改用覆盖方式，或在 NewAPI 中启用多 Key 模式。"
            )
        );
    }

    #[tokio::test]
    async fn append_mode_fails_when_multi_key_state_is_unknown() {
        let db = db();
        ingest(&db, "sk-a", "src-a", "m1", 1_000);
        rule_with_mode(&db, "*", "*", 2, KeyMode::Append);
        approve(&db, 2, KeyMode::Append);
        let mock = MockNewApi::start().await;
        mock.queue_channel(channel_reply_without_info(2));
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Manual)).await.unwrap();

        assert_eq!(summary.run.status, RunStatus::Failed);
        assert!(mock.put_requests().is_empty());
        assert!(
            summary.attempts[0]
                .error
                .as_deref()
                .unwrap()
                .contains("无法确认渠道模式")
        );
    }

    #[tokio::test]
    async fn replace_mode_accepts_one_key_when_multi_key_state_is_unknown() {
        let db = db();
        ingest(&db, "sk-a", "src-a", "m1", 1_000);
        rule(&db, "*", "*", 2);
        approve(&db, 2, KeyMode::Replace);
        let mock = MockNewApi::start().await;
        mock.queue_channel(channel_reply_without_info(2));
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Manual)).await.unwrap();

        assert_eq!(summary.run.status, RunStatus::Success);
        assert_eq!(put_bodies(&mock)[0]["key_mode"], "replace");
    }

    #[tokio::test]
    async fn replace_mode_rejects_multiple_keys_when_multi_key_state_is_unknown() {
        let db = db();
        ingest(&db, "sk-a", "src-a", "m1", 1_000);
        ingest(&db, "sk-b", "src-b", "m1", 2_000);
        rule(&db, "*", "*", 2);
        approve(&db, 2, KeyMode::Replace);
        let mock = MockNewApi::start().await;
        mock.queue_channel(channel_reply_without_info(2));
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Manual)).await.unwrap();

        assert_eq!(summary.run.status, RunStatus::Failed);
        assert!(mock.put_requests().is_empty());
        assert!(
            summary.attempts[0]
                .error
                .as_deref()
                .unwrap()
                .contains("无法确认渠道模式")
        );
    }

    #[tokio::test]
    async fn retries_retryable_update_errors() {
        let db = db();
        ingest(&db, "sk-a", "src", "m1", 1_000);
        rule(&db, "*", "*", 2);
        approve(&db, 2, KeyMode::Replace);
        let mock = MockNewApi::start().await;
        mock.queue_put(MockReply::status(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        ));
        mock.queue_put(MockReply::status(axum::http::StatusCode::BAD_GATEWAY));
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();
        let summary = run(&db, &client, &options(Trigger::Manual)).await.unwrap();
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
        approve(&db, 2, KeyMode::Replace);
        let mock = MockNewApi::start().await;
        mock.queue_put(MockReply::ok(
            r#"{"success":false,"message":"channel does not exist"}"#,
        ));
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();
        let summary = run(&db, &client, &options(Trigger::Manual)).await.unwrap();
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
        approve(&db, 2, KeyMode::Replace);
        approve(&db, 3, KeyMode::Replace);
        let mock = MockNewApi::start().await;
        mock.queue_put(MockReply::ok(r#"{"success":false,"message":"denied"}"#));
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();
        let summary = run(&db, &client, &options(Trigger::Manual)).await.unwrap();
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
        approve(&db, 2, KeyMode::Replace);
        let mock = MockNewApi::start().await;
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();
        run(&db, &client, &options(Trigger::Manual)).await.unwrap();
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
        assert_eq!(preview.host, None);
        assert_eq!(preview.channels.len(), 1);
        let channel = &preview.channels[0];
        assert!(!channel.approved);
        assert_eq!(channel.approved_key_mode, None);
        assert_eq!(channel.key_mode, KeyMode::Replace);
        assert!(!channel.requires_reauthorization);
        assert_eq!(channel.matching_key_count, 1);
        assert_eq!(channel.replace_key_count, 1);
        assert_eq!(channel.append_key_count, 0);
        assert_eq!(preview.unapproved_channel_ids, vec![2]);
        assert!(preview.requires_reauthorization_channel_ids.is_empty());
        assert_eq!(preview.unmatched.len(), 1);
        assert_eq!(preview.total_active_keys, 2);
    }

    #[test]
    fn preview_and_authorization_expose_replace_and_append_counts() {
        let db = db();
        ingest(&db, "sk-a", "src-a", "m1", 1_000);
        ingest(&db, "sk-b", "src-b", "m1", 2_000);
        rule_with_mode(&db, "src-*", "m1", 2, KeyMode::Replace);
        rule_with_mode(&db, "*-a", "m1", 2, KeyMode::Append);

        let preview = preview(&db).unwrap();
        let channel = &preview.channels[0];
        assert_eq!(channel.key_mode, KeyMode::Replace);
        assert_eq!(channel.matching_key_count, 2);
        assert_eq!(channel.replace_key_count, 2);
        assert_eq!(channel.append_key_count, 1);

        let overview = authorization_overview(&db).unwrap();
        let item = &overview.items[0];
        assert_eq!(item.matching_key_count, 2);
        assert_eq!(item.replace_key_count, 2);
        assert_eq!(item.append_key_count, 1);
    }

    #[test]
    fn preview_maps_blank_host_to_none() {
        let db = db();
        db.set_setting(SETTING_NEWAPI_HOST, "   ").unwrap();
        assert_eq!(preview(&db).unwrap().host, None);

        db.set_setting(SETTING_NEWAPI_HOST, "https://newapi.example")
            .unwrap();
        assert_eq!(
            preview(&db).unwrap().host.as_deref(),
            Some("https://newapi.example")
        );
    }

    #[test]
    fn preview_marks_replace_with_append_approval_for_reauthorization() {
        let db = db();
        ingest(&db, "sk-a", "src", "m1", 1_000);
        rule(&db, "*", "*", 2);
        approve(&db, 2, KeyMode::Append);

        let preview = preview(&db).unwrap();
        let channel = &preview.channels[0];

        assert!(channel.approved);
        assert_eq!(channel.approved_key_mode, Some(KeyMode::Append));
        assert_eq!(channel.key_mode, KeyMode::Replace);
        assert!(channel.requires_reauthorization);
        assert_eq!(channel.matching_key_count, 1);
        assert!(preview.unapproved_channel_ids.is_empty());
        assert_eq!(preview.requires_reauthorization_channel_ids, vec![2]);
    }

    #[test]
    fn preview_replace_approval_covers_append_plan() {
        let db = db();
        ingest(&db, "sk-a", "src", "m1", 1_000);
        rule_with_mode(&db, "*", "*", 2, KeyMode::Append);
        approve(&db, 2, KeyMode::Replace);

        let preview = preview(&db).unwrap();
        let channel = &preview.channels[0];

        assert!(channel.approved);
        assert_eq!(channel.approved_key_mode, Some(KeyMode::Replace));
        assert_eq!(channel.key_mode, KeyMode::Append);
        assert!(!channel.requires_reauthorization);
        assert!(preview.unapproved_channel_ids.is_empty());
        assert!(preview.requires_reauthorization_channel_ids.is_empty());
    }

    #[tokio::test]
    async fn all_channels_requiring_reauth_make_run_failed() {
        let db = db();
        ingest(&db, "sk-a", "src", "m1", 1_000);
        rule(&db, "*", "*", 2);
        approve(&db, 2, KeyMode::Append);
        let mock = MockNewApi::start().await;
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Manual)).await.unwrap();

        assert_eq!(summary.run.status, RunStatus::Failed);
        assert_eq!(summary.run.channels_total, 1);
        assert_eq!(summary.run.channels_ok, 0);
        assert_eq!(summary.run.channels_failed, 1);
        assert_eq!(summary.run.keys_pushed, 0);
        assert!(summary.unapproved_channel_ids.is_empty());
        assert_eq!(summary.requires_reauthorization_channel_ids, vec![2]);
        assert!(mock.requests().is_empty());
        assert_eq!(summary.attempts.len(), 1);
        let attempt = &summary.attempts[0];
        assert_eq!(attempt.channel_id, 2);
        assert!(!attempt.success);
        assert_eq!(attempt.attempts, 0);
        assert_eq!(attempt.key_count, 1);
        assert_eq!(attempt.http_status, None);
        assert_eq!(attempt.duration_ms, 0);
        assert_eq!(
            attempt.error.as_deref(),
            Some("渠道 #2 当前计划使用覆盖，但授权是追加。请重新预览并授权覆盖。")
        );
    }

    #[tokio::test]
    async fn success_plus_reauth_is_partial() {
        let db = db();
        ingest(&db, "sk-a", "src", "m1", 1_000);
        rule(&db, "*", "*", 2);
        rule(&db, "*", "*", 3);
        approve(&db, 2, KeyMode::Replace);
        approve(&db, 3, KeyMode::Append);
        let mock = MockNewApi::start().await;
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Manual)).await.unwrap();

        assert_eq!(summary.run.status, RunStatus::Partial);
        assert_eq!(summary.run.channels_total, 2);
        assert_eq!(summary.run.channels_ok, 1);
        assert_eq!(summary.run.channels_failed, 1);
        assert_eq!(summary.run.keys_pushed, 1);
        assert!(summary.unapproved_channel_ids.is_empty());
        assert_eq!(summary.requires_reauthorization_channel_ids, vec![3]);
        let puts = put_bodies(&mock);
        assert_eq!(puts.len(), 1);
        assert_eq!(puts[0]["id"], 2);
        let reauth_attempt = summary
            .attempts
            .iter()
            .find(|attempt| attempt.channel_id == 3)
            .unwrap();
        assert!(!reauth_attempt.success);
        assert_eq!(reauth_attempt.attempts, 0);
    }

    #[tokio::test]
    async fn only_unapproved_channels_make_run_skipped() {
        let db = db();
        ingest(&db, "sk-a", "src", "m1", 1_000);
        rule(&db, "*", "*", 2);
        let mock = MockNewApi::start().await;
        let client = NewApiClient::new(mock.base_url(), "token", 5).unwrap();

        let summary = run(&db, &client, &options(Trigger::Manual)).await.unwrap();

        assert_eq!(summary.run.status, RunStatus::Skipped);
        assert_eq!(summary.run.channels_total, 1);
        assert_eq!(summary.run.channels_ok, 0);
        assert_eq!(summary.run.channels_failed, 0);
        assert_eq!(summary.run.keys_pushed, 0);
        assert_eq!(summary.unapproved_channel_ids, vec![2]);
        assert!(summary.requires_reauthorization_channel_ids.is_empty());
        assert!(summary.attempts.is_empty());
        assert!(mock.requests().is_empty());
    }
}
