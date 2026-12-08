use std::collections::{BTreeMap, HashSet};

use serde::Serialize;

use crate::model::{ApiKey, ChannelRule, KeyMode, KeyStatus};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GroupedKey {
    pub id: i64,
    pub key: String,
    pub subscription: String,
    pub model: String,
    pub models: Vec<String>,
    pub reported_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChannelGroup {
    pub channel_id: i64,
    pub key_mode: KeyMode,
    pub keys: Vec<GroupedKey>,
    pub replace_key_count: i64,
    pub append_key_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PushPlan {
    pub channels: Vec<ChannelGroup>,
    pub unmatched: Vec<GroupedKey>,
    pub total_active_keys: i64,
}

impl PushPlan {
    pub fn total_assignments(&self) -> i64 {
        self.channels.iter().map(|c| c.keys.len() as i64).sum()
    }
}

pub fn rule_matches<S: AsRef<str>>(rule: &ChannelRule, subscription: &str, models: &[S]) -> bool {
    wildcard_match(&rule.subscription, subscription)
        && models
            .iter()
            .any(|model| wildcard_match(&rule.model, model.as_ref()))
}

/// Match a value against a glob pattern. `*` matches zero or more characters.
///
/// The comparison is case-sensitive. Only `*` is special.
pub fn wildcard_match(pattern: &str, value: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let value: Vec<char> = value.chars().collect();
    let (mut p, mut v) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut star_value = 0usize;

    while v < value.len() {
        if p < pattern.len() && pattern[p] == value[v] {
            p += 1;
            v += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            star_value = v;
            p += 1;
        } else if let Some(star_pos) = star {
            p = star_pos + 1;
            star_value += 1;
            v = star_value;
        } else {
            return false;
        }
    }

    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

#[derive(Default)]
struct ChannelAggregate {
    keys: Vec<GroupedKey>,
    seen: HashSet<String>,
    replace_keys: HashSet<String>,
    append_keys: HashSet<String>,
}

/// Group active keys by channel and derive each channel's write mode.
///
/// A key that matches replace and append rules for the same channel appears
/// once in `keys` and in both count sets. The channel mode is `Replace` when
/// at least one key matches a replace rule; otherwise it is `Append`.
pub fn build_plan(keys: &[ApiKey], rules: &[ChannelRule]) -> PushPlan {
    let enabled: Vec<&ChannelRule> = rules.iter().filter(|rule| rule.enabled).collect();

    let mut active: Vec<&ApiKey> = keys
        .iter()
        .filter(|key| key.status == KeyStatus::Active)
        .collect();
    active.sort_by(|a, b| {
        b.reported_at_ms
            .cmp(&a.reported_at_ms)
            .then_with(|| b.id.cmp(&a.id))
    });

    let mut groups: BTreeMap<i64, ChannelAggregate> = BTreeMap::new();
    let mut unmatched = Vec::new();

    for key in &active {
        let matches: Vec<&ChannelRule> = enabled
            .iter()
            .copied()
            .filter(|rule| rule_matches(rule, &key.subscription, &key.models))
            .collect();
        if matches.is_empty() {
            unmatched.push(grouped(key));
            continue;
        }
        for rule in matches {
            let entry = groups.entry(rule.channel_id).or_default();
            match rule.key_mode {
                KeyMode::Replace => {
                    entry.replace_keys.insert(key.key.clone());
                }
                KeyMode::Append => {
                    entry.append_keys.insert(key.key.clone());
                }
            }
            if entry.seen.insert(key.key.clone()) {
                entry.keys.push(grouped(key));
            }
        }
    }

    let channels = groups
        .into_iter()
        .map(|(channel_id, aggregate)| ChannelGroup {
            channel_id,
            key_mode: if aggregate.replace_keys.is_empty() {
                KeyMode::Append
            } else {
                KeyMode::Replace
            },
            replace_key_count: aggregate.replace_keys.len() as i64,
            append_key_count: aggregate.append_keys.len() as i64,
            keys: aggregate.keys,
        })
        .collect();

    PushPlan {
        channels,
        unmatched,
        total_active_keys: active.len() as i64,
    }
}

fn grouped(key: &ApiKey) -> GroupedKey {
    GroupedKey {
        id: key.id,
        key: key.key.clone(),
        subscription: key.subscription.clone(),
        model: key.model.clone(),
        models: key.models.clone(),
        reported_at_ms: key.reported_at_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{KeyMode, Trigger};

    fn key(id: i64, key: &str, subscription: &str, model: &str, reported_at_ms: i64) -> ApiKey {
        ApiKey {
            id,
            subscription: subscription.into(),
            model: model.into(),
            models: vec![model.into()],
            key: key.into(),
            status: KeyStatus::Active,
            reported_at_ms,
            invalidated_at_ms: None,
            replaced_by_id: None,
        }
    }

    fn rule_with_mode(
        id: i64,
        subscription: &str,
        model: &str,
        channel_id: i64,
        enabled: bool,
        key_mode: KeyMode,
    ) -> ChannelRule {
        ChannelRule {
            id,
            subscription: subscription.into(),
            model: model.into(),
            channel_id,
            enabled,
            key_mode,
            created_at_ms: 0,
            updated_at_ms: 0,
        }
    }

    fn rule(
        id: i64,
        subscription: &str,
        model: &str,
        channel_id: i64,
        enabled: bool,
    ) -> ChannelRule {
        rule_with_mode(
            id,
            subscription,
            model,
            channel_id,
            enabled,
            KeyMode::Replace,
        )
    }

    #[test]
    fn exact_rule_matches_only_same_subscription_and_model() {
        let r = rule(1, "repo-a", "gpt-4o", 2, true);
        assert!(rule_matches(&r, "repo-a", &["gpt-4o"]));
        assert!(!rule_matches(&r, "repo-b", &["gpt-4o"]));
        assert!(!rule_matches(&r, "repo-a", &["gpt-4o-mini"]));
        assert!(!rule_matches(&r, "REPO-A", &["gpt-4o"]));
    }

    #[test]
    fn wildcards_match_any_value() {
        assert!(rule_matches(&rule(1, "*", "*", 2, true), "x", &["y"]));
        assert!(rule_matches(&rule(1, "*", "m1", 2, true), "x", &["m1"]));
        assert!(!rule_matches(&rule(1, "*", "m1", 2, true), "x", &["m2"]));
        assert!(rule_matches(&rule(1, "s1", "*", 2, true), "s1", &["y"]));
        assert!(!rule_matches(&rule(1, "s1", "*", 2, true), "s2", &["y"]));
    }

    #[test]
    fn any_reported_model_can_match_the_rule() {
        let r = rule(1, "src", "gpt*", 2, true);
        assert!(rule_matches(&r, "src", &["claude", "gpt-4o"]));
        assert!(!rule_matches(&r, "src", &["claude", "o1"]));
    }

    #[test]
    fn wildcards_combine_with_literal_text() {
        assert!(wildcard_match("gpt*", "gpt-4o"));
        assert!(wildcard_match("gpt*", "gpt"));
        assert!(!wildcard_match("gpt*", "xgpt-4o"));
        assert!(wildcard_match("*4o", "gpt-4o"));
        assert!(wildcard_match("*4o", "4o"));
        assert!(!wildcard_match("*4o", "gpt-4o-mini"));
        assert!(wildcard_match("gpt-*-mini", "gpt-4o-mini"));
        assert!(wildcard_match("a*b*c", "a-x-b-y-c"));
        assert!(!wildcard_match("a*b*c", "a-x-c-y-b"));
        assert!(wildcard_match("**", "anything"));
        assert!(wildcard_match("模型-*", "模型-gpt"));
        assert!(wildcard_match("", ""));
        assert!(!wildcard_match("", "x"));
        assert!(rule_matches(
            &rule(1, "repo-*", "gpt*", 2, true),
            "repo-a",
            &["gpt-4o"]
        ));
        assert!(!rule_matches(
            &rule(1, "repo-*", "gpt*", 2, true),
            "other",
            &["gpt-4o"]
        ));
    }

    #[test]
    fn disabled_rules_are_ignored() {
        let keys = vec![key(1, "sk-a", "s1", "m1", 1_000)];
        let plan = build_plan(&keys, &[rule(1, "*", "*", 2, false)]);
        assert!(plan.channels.is_empty());
        assert_eq!(plan.unmatched.len(), 1);
    }

    #[test]
    fn one_key_can_go_to_multiple_channels() {
        let keys = vec![key(1, "sk-a", "s1", "m1", 1_000)];
        let rules = vec![
            rule(1, "s1", "m1", 2, true),
            rule(2, "s1", "*", 3, true),
            rule(3, "*", "m1", 4, true),
        ];
        let plan = build_plan(&keys, &rules);
        assert_eq!(
            plan.channels
                .iter()
                .map(|c| c.channel_id)
                .collect::<Vec<_>>(),
            vec![2, 3, 4]
        );
        assert!(plan.channels.iter().all(|c| c.keys.len() == 1));
        assert!(plan.unmatched.is_empty());
        assert_eq!(plan.total_assignments(), 3);
    }

    #[test]
    fn duplicate_rules_to_same_channel_do_not_duplicate_key() {
        let keys = vec![key(1, "sk-a", "s1", "m1", 1_000)];
        let rules = vec![rule(1, "s1", "m1", 2, true), rule(2, "*", "*", 2, true)];
        let plan = build_plan(&keys, &rules);
        assert_eq!(plan.channels.len(), 1);
        assert_eq!(plan.channels[0].keys.len(), 1);
    }

    #[test]
    fn replace_rule_without_keys_does_not_trigger_replace() {
        let keys = vec![key(1, "sk-a", "src-a", "m1", 1_000)];
        let rules = vec![
            rule(1, "src-missing", "*", 2, true),
            rule_with_mode(2, "*", "*", 2, true, KeyMode::Append),
        ];
        let plan = build_plan(&keys, &rules);
        assert_eq!(plan.channels.len(), 1);
        let channel = &plan.channels[0];
        assert_eq!(channel.key_mode, KeyMode::Append);
        assert_eq!(channel.keys.len(), 1);
        assert_eq!(channel.replace_key_count, 0);
        assert_eq!(channel.append_key_count, 1);
    }

    #[test]
    fn same_key_matching_replace_and_append_is_written_once() {
        let keys = vec![key(1, "sk-a", "src-a", "m1", 1_000)];
        let rules = vec![
            rule(1, "src-a", "m1", 2, true),
            rule_with_mode(2, "*", "*", 2, true, KeyMode::Append),
        ];
        let plan = build_plan(&keys, &rules);
        assert_eq!(plan.channels.len(), 1);
        let channel = &plan.channels[0];
        assert_eq!(channel.keys.len(), 1);
        assert_eq!(channel.key_mode, KeyMode::Replace);
        assert_eq!(channel.replace_key_count, 1);
        assert_eq!(channel.append_key_count, 1);
    }

    #[test]
    fn mixed_rules_preserve_active_key_order() {
        let keys = vec![
            key(1, "sk-low", "src-append", "m1", 100),
            key(2, "sk-high", "src-replace", "m1", 300),
            key(3, "sk-mid", "src-append", "m1", 200),
        ];
        let rules = vec![
            rule(1, "src-replace", "m1", 2, true),
            rule_with_mode(2, "src-append", "m1", 2, true, KeyMode::Append),
        ];
        let plan = build_plan(&keys, &rules);
        assert_eq!(plan.channels.len(), 1);
        let channel = &plan.channels[0];
        let ordered: Vec<&str> = channel.keys.iter().map(|item| item.key.as_str()).collect();
        assert_eq!(ordered, vec!["sk-high", "sk-mid", "sk-low"]);
        assert_eq!(channel.key_mode, KeyMode::Replace);
        assert_eq!(channel.replace_key_count, 1);
        assert_eq!(channel.append_key_count, 2);
    }

    #[test]
    fn same_key_from_two_subscriptions_appears_once_per_channel() {
        let keys = vec![
            key(1, "sk-shared", "s1", "m1", 1_000),
            key(2, "sk-shared", "s2", "m1", 2_000),
        ];
        let rules = vec![rule(1, "*", "*", 2, true)];
        let plan = build_plan(&keys, &rules);
        assert_eq!(plan.channels[0].keys.len(), 1);
        // The newest record wins the display metadata.
        assert_eq!(plan.channels[0].keys[0].subscription, "s2");
        assert_eq!(plan.total_active_keys, 2);
    }

    #[test]
    fn inactive_keys_are_not_planned() {
        let mut inactive = key(1, "sk-old", "s1", "m1", 1_000);
        inactive.status = KeyStatus::Invalidated;
        let keys = vec![inactive, key(2, "sk-new", "s1", "m1", 2_000)];
        let plan = build_plan(&keys, &[rule(1, "*", "*", 2, true)]);
        assert_eq!(plan.channels[0].keys.len(), 1);
        assert_eq!(plan.channels[0].keys[0].key, "sk-new");
        assert_eq!(plan.total_active_keys, 1);
    }

    #[test]
    fn unmatched_keys_are_reported_and_sorted_newest_first() {
        let keys = vec![
            key(1, "sk-a", "s1", "m1", 1_000),
            key(2, "sk-b", "s2", "m2", 2_000),
        ];
        let plan = build_plan(&keys, &[rule(1, "s1", "m1", 2, true)]);
        assert_eq!(plan.unmatched.len(), 1);
        assert_eq!(plan.unmatched[0].key, "sk-b");
        assert_eq!(plan.channels[0].keys[0].key, "sk-a");
    }

    #[test]
    fn keys_are_sorted_by_report_time_desc_within_a_channel() {
        let keys = vec![
            key(1, "sk-old", "s1", "m1", 1_000),
            key(2, "sk-new", "s2", "m1", 3_000),
            key(3, "sk-mid", "s3", "m1", 2_000),
        ];
        let plan = build_plan(&keys, &[rule(1, "*", "*", 2, true)]);
        let keys: Vec<_> = plan.channels[0]
            .keys
            .iter()
            .map(|k| k.key.as_str())
            .collect();
        assert_eq!(keys, vec!["sk-new", "sk-mid", "sk-old"]);
    }

    #[test]
    fn empty_inputs_produce_empty_plan() {
        let plan = build_plan(&[], &[]);
        assert!(plan.channels.is_empty());
        assert!(plan.unmatched.is_empty());
        assert_eq!(plan.total_active_keys, 0);
        let _ = Trigger::Manual;
    }
}
