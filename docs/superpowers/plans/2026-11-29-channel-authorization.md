# Channel Authorization and Rule Write Mode Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add per-rule replace/append modes, aggregate all rules per channel into one NewAPI write, move channel authorization into a dedicated page, add list refresh buttons, and fix the page header styling.

**Architecture:** SQLite schema v3 stores `channel_rules.key_mode` and `channel_approvals.approved_key_mode`. A single `plan_snapshot` read computes each channel's replace-key set `R`, append-key set `A`, final key list, and effective mode. Authorization is channel-level and bound to Host plus the previewed mode. The frontend adds a channel-authorization view and uses the same plan data for rules and push preview.

**Tech Stack:** Rust 2024, axum 0.8, rusqlite (bundled SQLite), tokio, reqwest/rustls, chrono, vanilla HTML/CSS/JS embedded with `include_str!`.

**Spec:** `docs/superpowers/specs/2026-11-29-channel-authorization-design.md` (section 21 is authoritative)

## Global Constraints

- Do not add crates. Use existing dependencies only.
- The application must not read `.env`. `.env` is test metadata only.
- Keep the single binary and embedded frontend.
- SQLite schema version becomes 3. Existing v1 and v2 databases must migrate without data loss.
- Preserve existing approvals. Existing rules and approvals default to `replace`.
- No inline scripts or inline styles. Keep the current CSP.
- UI copy is Chinese. API field names stay English.
- All old tests that assert removed behavior must be rewritten, not deleted, unless the behavior no longer exists.
- After every task: `cargo fmt --check`, `cargo test`, `cargo clippy --all-targets -- -D warnings`.
- Do not commit until the user asks. The plan's commit steps are for the executor when commits are authorized.

## Review Focus

- A Key matched by both a replace rule and an append rule must be written once; the channel uses replace.
- A replace rule with no matching Key plus a matching append rule must use append, not replace.
- A channel requiring reauthorization must produce `failed` or `partial`, never a silent `skipped`.
- An approval popup opened under Host A must not authorize the same channel after Host changes to B.
- Unknown or single-key channel mode must not silently turn an append rule into replace.

---

### Task 1: Schema v3, models, and migration ladder

**Files:**
- Modify: `src/model.rs`
- Modify: `src/store.rs`
- Modify: `src/validation.rs`
- Test: `src/model.rs`, `src/store.rs`, `src/validation.rs`

**Interfaces:**
- Produces:
  - `pub enum KeyMode { Replace, Append }` with `as_str() -> &'static str`, `parse(&str) -> Option<Self>`, `Display`.
  - `pub struct ChannelRule { ..., pub key_mode: KeyMode }`.
  - `pub struct ChannelApproval { pub channel_id: i64, pub approved_at_ms: i64, pub approved_key_mode: KeyMode }`.
  - `pub struct RuleInput { pub source: String, pub model: String, pub channel_id: i64, pub enabled: bool, pub key_mode: KeyMode }`.
  - `Db::create_rule(input: RuleInput, now_ms: i64) -> Result<ChannelRule>`.
  - `Db::update_rule(id: i64, input: RuleInput, now_ms: i64) -> Result<Option<ChannelRule>>`.
  - `Db::approve_channels(channel_ids: &[i64], mode: KeyMode, now_ms: i64) -> Result<()>`.
- Consumes: existing `RuleInput`, `ChannelRule`, `ChannelApproval`.

- [ ] **Step 1: Write failing migration tests**

Add tests in `src/store.rs`:

```rust
#[test]
fn migrates_v1_to_v3_and_adds_key_mode_columns() {
    // Create a v1 database with the SCHEMA_V1 SQL, insert one rule and one approval,
    // set user_version=1, open with Db::open, assert:
    // - PRAGMA user_version == 3
    // - channel_rules.key_mode == 'replace'
    // - channel_approvals.approved_key_mode == 'replace'
}

#[test]
fn migrates_v2_to_v3_and_preserves_approvals() {
    // Build a v2 database, insert a rule and approval, open with Db::open,
    // assert the approval remains and both columns default to replace.
}

#[test]
fn v3_failure_leaves_version_at_2() {
    // Use a temporary copy with a conflicting column/table to force V3 failure.
    // Assert open returns Err and user_version is still 2.
}
```

Add a `KeyMode` roundtrip test in `src/model.rs`:

```rust
#[test]
fn key_mode_roundtrips_lowercase_strings() {
    assert_eq!(KeyMode::parse("replace"), Some(KeyMode::Replace));
    assert_eq!(KeyMode::parse("append"), Some(KeyMode::Append));
    assert_eq!(KeyMode::parse("other"), None);
}
```

- [ ] **Step 2: Run the tests and verify they fail**

Run: `cargo test key_mode_roundtrips_lowercase_strings migrates_v1_to_v3_and_adds_key_mode_columns`
Expected: FAIL because `KeyMode` and the columns do not exist.

- [ ] **Step 3: Implement the model and migration**

- Add `KeyMode` to `src/model.rs`.
- Add `key_mode` to `ChannelRule` and `approved_key_mode` to `ChannelApproval`.
- Add `key_mode` to `RuleInput` in `src/validation.rs`; update `validate_rule` and all callers/tests.
- In `src/store.rs`:
  - Set `pub const SCHEMA_VERSION: i64 = 3;`.
  - Add `SCHEMA_V3`:
    ```sql
    ALTER TABLE channel_rules
    ADD COLUMN key_mode TEXT NOT NULL DEFAULT 'replace'
    CHECK (key_mode IN ('replace', 'append'));
    ALTER TABLE channel_approvals
    ADD COLUMN approved_key_mode TEXT NOT NULL DEFAULT 'replace'
    CHECK (approved_key_mode IN ('replace', 'append'));
    ```
  - Change the V2 migration to `pragma_update(None, "user_version", 2)`.
  - Add a separate V3 transaction; after success set `user_version = 3`.
  - Re-read `user_version` between steps.
- Update `map_rule`, `map_approval`, all `SELECT *` projections, `create_rule`, `update_rule`, `approve_channels`, and test helpers.
- Update every `ChannelRule`, `ChannelApproval`, and `RuleInput` fixture in `src/matching.rs`, `src/push.rs`, `src/api.rs`, and `src/validation.rs` to include `key_mode` / `approved_key_mode`.

- [ ] **Step 4: Run the tests and verify they pass**

Run: `cargo test key_mode migrates_v1_to_v3 migrates_v2_to_v3 v3_failure`
Expected: PASS.

- [ ] **Step 5: Run the full suite and commit (if authorized)**

Run: `cargo fmt --check && cargo test && cargo clippy --all-targets -- -D warnings`
Expected: clean.

```bash
git add src/model.rs src/store.rs src/validation.rs
git commit -m "feat: add key mode schema v3"
```

---

### Task 2: Atomic plan snapshot and R/A aggregation

**Files:**
- Modify: `src/store.rs`
- Modify: `src/matching.rs`
- Test: `src/store.rs`, `src/matching.rs`

**Interfaces:**
- Produces:
  - `pub struct PlanSnapshot { pub keys: Vec<ApiKey>, pub rules: Vec<ChannelRule>, pub approvals: Vec<ChannelApproval> }`.
  - `Db::plan_snapshot(&self) -> Result<PlanSnapshot>`.
  - `pub struct ChannelGroup { pub channel_id: i64, pub key_mode: KeyMode, pub keys: Vec<GroupedKey>, pub replace_key_count: i64, pub append_key_count: i64 }`.
  - `pub fn build_plan(keys: &[ApiKey], rules: &[ChannelRule]) -> PushPlan` unchanged signature; new fields in `ChannelGroup`.
- Consumes: `KeyMode`, existing `GroupedKey`, `PushPlan`.

- [ ] **Step 1: Write failing aggregation tests**

Add to `src/matching.rs`:

```rust
#[test]
fn replace_rule_without_keys_does_not_trigger_replace() {
    // one enabled replace rule with no matching key
    // one enabled append rule matching one key
    // expect mode == Append and one key
}

#[test]
fn same_key_matching_replace_and_append_is_written_once() {
    // expect keys.len() == 1 and mode == Replace
}

#[test]
fn mixed_rules_preserve_active_key_order() {
    // keys reported at 300, 200, 100; R and A interleaved
    // expect keys order by reported_at_ms desc
}
```

Add to `src/store.rs`:

```rust
#[test]
fn plan_snapshot_reads_keys_rules_and_approvals_once() {
    // insert one active key, one rule, one approval
    // call plan_snapshot and assert all three are present
}
```

- [ ] **Step 2: Run the tests and verify they fail**

Run: `cargo test replace_rule_without_keys same_key_matching mixed_rules_preserve plan_snapshot_reads`
Expected: FAIL because `ChannelGroup.key_mode` and `plan_snapshot` do not exist.

- [ ] **Step 3: Implement the snapshot and aggregation**

- Add `PlanSnapshot` and `Db::plan_snapshot` using one `self.lock()` and three queries.
- Rewrite `build_plan`:
  - Filter active keys and sort by `reported_at_ms DESC, id DESC`.
  - For each key, check enabled rules.
  - Maintain per-channel `replace_keys: HashSet<String>`, `append_keys: HashSet<String>`, `keys: Vec<GroupedKey>`, `seen: HashSet<String>`.
  - If any replace rule matches, insert into `replace_keys`.
  - If any append rule matches, insert into `append_keys`.
  - First time a key is seen for the channel, push it into `keys`.
  - `key_mode = if replace_keys.is_empty() { Append } else { Replace }`.
  - `replace_key_count = replace_keys.len()`, `append_key_count = append_keys.len()`.
- Keep unmatched entries unchanged.
- Do not add a second wildcard matcher.

- [ ] **Step 4: Run the tests and verify they pass**

Run: `cargo test matching::tests store::tests::plan_snapshot_reads`
Expected: PASS.

- [ ] **Step 5: Update all `ChannelGroup` construction sites**

Search: `rg "ChannelGroup \\{" src`
Update `src/push.rs`, tests, and any fixtures.

- [ ] **Step 6: Run the full suite and commit (if authorized)**

Run: `cargo fmt --check && cargo test && cargo clippy --all-targets -- -D warnings`

```bash
git add src/store.rs src/matching.rs src/push.rs
git commit -m "feat: aggregate channel keys by rule write mode"
```

---

### Task 3: NewAPI write mode and channel metadata DTO

**Files:**
- Modify: `src/newapi.rs`
- Modify: `src/api.rs`
- Test: `src/newapi.rs`, `src/api.rs`

**Interfaces:**
- Produces:
  - `NewApiClient::update_channel_keys(&self, channel_id: i64, keys: &[String], mode: KeyMode) -> Result<UpdateOutcome, NewApiError>`.
  - `ChannelInfo::multi_key_state(&self) -> Option<bool>`; `None` when `channel_info` is absent.
  - `ChannelView { id, name, is_multi_key: Option<bool>, multi_key_size: Option<i64>, multi_key_mode: Option<String> }`.
- Consumes: `KeyMode`.

- [ ] **Step 1: Write failing tests**

In `src/newapi.rs`:

```rust
#[tokio::test]
async fn sends_append_key_mode() {
    // mock PUT, call update_channel_keys(7, &["a"], KeyMode::Append)
    // assert body["key_mode"] == "append"
}

#[test]
fn missing_channel_info_reports_unknown_mode() {
    let info: ChannelInfo = serde_json::from_value(json!({"id": 9, "name": "x"})).unwrap();
    assert_eq!(info.multi_key_state(), None);
}
```

In `src/api.rs`, add a handler test asserting `/api/admin/newapi/channels` returns:

```json
{"is_multi_key": true, "multi_key_size": 2, "multi_key_mode": "polling"}
```

and for a missing `channel_info`, all three fields are `null`.

- [ ] **Step 2: Run the tests and verify they fail**

Run: `cargo test sends_append_key_mode missing_channel_info_reports_unknown_mode`
Expected: FAIL.

- [ ] **Step 3: Implement**

- Change `update_channel_keys` signature and use `mode.as_str()`.
- Add `multi_key_state`; keep the old `is_multi_key` only if needed, but update callers.
- Add `ChannelView` in `src/api.rs`; map each `ChannelInfo` in `list_channels`.
- `list_channels` returns `{"items": Vec<ChannelView>}`.
- `push.rs` preflight must distinguish `None` from `Some(false)`.

- [ ] **Step 4: Run tests**

Run: `cargo test sends_append_key_mode missing_channel_info_reports_unknown_mode`
Expected: PASS.

- [ ] **Step 5: Update all callers and commit (if authorized)**

Run: `cargo fmt --check && cargo test && cargo clippy --all-targets -- -D warnings`

```bash
git add src/newapi.rs src/api.rs src/push.rs
git commit -m "feat: support append writes and channel mode metadata"
```

---

### Task 4: Push preview, authorization state, and run matrix

**Files:**
- Modify: `src/push.rs`
- Modify: `src/api.rs`
- Test: `src/push.rs`, `src/api.rs`

**Interfaces:**
- Produces:
  - `PreviewChannel { channel_id, approved, approved_key_mode: Option<KeyMode>, key_mode: KeyMode, requires_reauthorization: bool, keys: Vec<GroupedKey> }`.
  - `PushPreview { channels, unmatched, total_active_keys, unapproved_channel_ids, requires_reauthorization_channel_ids }`.
  - `PushSummary` adds `requires_reauthorization_channel_ids`.
  - `PushOptions` removes `confirm_channels`.
- Consumes: `PlanSnapshot`, `build_plan`, `KeyMode`.

- [ ] **Step 1: Write failing tests**

Add tests:

```rust
#[test]
fn preview_marks_replace_with_append_approval_for_reauthorization() { ... }

#[tokio::test]
async fn all_channels_requiring_reauth_make_run_failed() {
    // approved append, current plan replace, no S channels
    // expect RunStatus::Failed, channels_failed=1, one attempt with attempts=0
}

#[tokio::test]
async fn success_plus_reauth_is_partial() { ... }

#[tokio::test]
async fn only_unapproved_channels_make_run_skipped() { ... }

#[tokio::test]
async fn append_channel_sends_append_key_mode() { ... }
```

Add a mock helper that records PUT bodies.

- [ ] **Step 2: Run tests and verify failure**

Run: `cargo test preview_marks_replace all_channels_requiring_reauth success_plus_reauth only_unapproved append_channel_sends`
Expected: FAIL.

- [ ] **Step 3: Implement preview and run**

- `preview(db)` uses `db.plan_snapshot()` and `build_plan`.
- For each plan channel, compute:
  - `approved` from snapshot approvals.
  - `approved_key_mode`.
  - `requires_reauthorization = approved && approved_mode == Append && plan_mode == Replace`.
  - `unapproved_channel_ids` includes unapproved but not reauth.
  - `requires_reauthorization_channel_ids` separate.
- `run`:
  - Remove `confirm_channels` handling and all auto-approval.
  - Partition channels into `S`, `R`, `U`.
  - Create a run for any plan except the existing "no rules/no plan" skipped case.
  - Insert a failed attempt for each `R` with `attempts=0` and a clear error.
  - Push `S` channels using `channel.key_mode`.
  - `channels_total = S + R + U`; `channels_ok`; `channels_failed = failed + R`; `keys_pushed` only successes.
  - Implement the status matrix from spec 21.3.
- Preflight:
  - `replace` + single-key + key count > 1: fail.
  - `append` + not multi-key: fail.
  - Unknown mode: append fail; replace with >1 fail with "无法确认渠道模式".
- `skipped` helper updated to accept reauth list and counts.

- [ ] **Step 4: Run tests**

Run: `cargo test push::tests`
Expected: PASS.

- [ ] **Step 5: Update API push request**

In `src/api.rs`:

```rust
#[derive(Debug, Deserialize, Default)]
struct PushRequest {
    #[serde(default)]
    confirm_channels: Option<Vec<i64>>,
}
```

- If `Some(v)` and `!v.is_empty()`, return 400 `confirm_channels_removed`.
- Do not pass confirm channels into `PushOptions`.
- Update old tests that expected auto-approval.
- Update `src/scheduler.rs` and all `PushOptions` constructions; remove `confirm_channels`.
- Run `rg "confirm_channels" src` and fix every remaining reference.

- [ ] **Step 6: Run full suite and commit (if authorized)**

Run: `cargo fmt --check && cargo test && cargo clippy --all-targets -- -D warnings`

```bash
git add src/push.rs src/api.rs src/scheduler.rs
git commit -m "feat: push aggregate plans with reauthorization states"
```

---

### Task 5: Authorization API, rules API, and stats summary

**Files:**
- Modify: `src/api.rs`
- Modify: `src/store.rs`
- Test: `src/api.rs`, `src/store.rs`

**Interfaces:**
- Produces:
  - `GET /api/admin/channels/authorizations` -> `{host, newapi_configured, items, summary}`.
  - `AuthorizationItem` fields: `channel_id, approved, approved_at_ms, approved_key_mode, key_mode, matching_key_count, enabled_rule_count, disabled_rule_count, state, rules`.
  - `PUT /api/admin/channels/{id}/approval` body `{expected_host, expected_key_mode}`.
  - `Db::approve_channel_checked(channel_id, expected_host, expected_mode, now_ms)`.
  - `Db::authorization_summary()` or a shared `push::authorization_overview`.
  - `/stats` adds `authorization_summary` and `newapi_configured`.
- Consumes: `PlanSnapshot`, `build_plan`, approvals, rules.

- [ ] **Step 1: Write failing tests**

Add API tests:

```rust
#[tokio::test]
async fn authorization_list_reports_waiting_and_requires_reauth() { ... }

#[tokio::test]
async fn approval_requires_expected_host_and_mode() {
    // missing/empty/invalid -> 400
    // wrong host -> 409 host_changed
    // mode changed -> 409 key_mode_changed
}

#[tokio::test]
async fn approval_does_not_downgrade_replace_to_append() { ... }

#[tokio::test]
async fn rule_requests_require_key_mode() {
    // POST/PUT without key_mode -> 400
    // with append -> stored and returned
}

#[tokio::test]
async fn stats_include_authorization_summary() { ... }
```

Add store test for `approve_channel_checked` atomicity.

- [ ] **Step 2: Run tests and verify failure**

Run: `cargo test authorization_list approval_requires rule_requests_require stats_include`
Expected: FAIL.

- [ ] **Step 3: Implement the authorization view**

- Build the channel ID set = all rule-referenced channels + approved channels.
- Use `plan_snapshot` and `build_plan` for matching counts/mode.
- For each channel:
  - `approved`, `approved_key_mode`.
  - `key_mode` from plan; `None` when no keys.
  - state: `ready_to_authorize`, `waiting_for_keys`, `requires_reauthorization`, `rules_disabled`, `approved`, `approved_waiting_for_keys`, `approved_no_plan`.
- Summary exact counts plus `approved_total` and `actionable_total`.
- `newapi_configured` from settings.

- [ ] **Step 4: Implement approval and rules**

- `PUT /approval` parses `ApprovalRequest`; validate host and mode.
- In one Immediate transaction:
  - Read current host; compare normalized.
  - Recompute plan snapshot; channel must have keys.
  - Compare current mode.
  - Keep `approved_key_mode = max(existing, current)` where replace > append.
  - Upsert.
- `RuleRequest` requires `key_mode: KeyMode` (no default). Update create/update/toggle callers later.
- Remove `confirm_channels` auto-approval tests.

- [ ] **Step 5: Update stats**

- `stats` uses the shared authorization summary; keep `unapproved_channel_ids` for compatibility but add new fields.
- `newapi_configured` already exists; ensure it remains.

- [ ] **Step 6: Remove the old approvals endpoint**

- Delete or deprecate `GET /api/admin/channels/approvals` and `list_approvals`.
- Remove `loadApprovalsQuietly` uses from the frontend in Task 6.
- Update tests that call the old endpoint.

- [ ] **Step 7: Run tests and commit (if authorized)**

Run: `cargo fmt --check && cargo test && cargo clippy --all-targets -- -D warnings`

```bash
git add src/api.rs src/store.rs src/push.rs
git commit -m "feat: add channel authorization API"
```

---

### Task 6: Frontend API state and channel authorization view

**Files:**
- Modify: `src/assets/index.html`
- Modify: `src/assets/app.js`
- Modify: `src/assets/style.css`

**Interfaces:**
- Consumes: `GET /channels/authorizations`, `GET /newapi/channels`, `GET /push/preview`, `PUT /channels/{id}/approval`.
- Produces: route `#/channels`, nav item, `state.channelAuth: Map<number, AuthorizationItem>`, `loadAuthorizations()`, `renderAuthorizations()`, `openChannelAuth(id)`.

- [ ] **Step 1: Add the view and navigation**

In `index.html`:
- Add nav link `#/channels` with label “渠道授权” and a badge span.
- Add `view-channels` panel with tabs, table, empty state, refresh button.
- Remove the settings “渠道确认” section.

- [ ] **Step 2: Add frontend state and routing**

In `app.js`:
- Add `channels` to `VIEWS`/route switch.
- Load authorizations and NewAPI channels in parallel; merge by ID.
- Render states from the API; do not infer from old `approvedChannelIds`.
- Compute `pushable` from merged metadata:
  - append + `is_multi_key !== true` -> false.
  - replace + single key + key count > 1 -> false.
- Disable “预览并授权” when not pushable; show reason.
- Badge = API `actionable_total` minus unpushable channels.

- [ ] **Step 3: Authorization modal**

- Always call `/push/preview` when opening a channel.
- Use preview `keys`, `key_mode`, `host` for display and submit.
- Submit `{expected_host, expected_key_mode}`.
- On 409 `host_changed` or `key_mode_changed`, close/refresh and tell the user to preview again.
- Show replace/append warnings exactly as spec 11.2.

- [ ] **Step 4: Manual browser checks**

Run the app locally and verify:
- Waiting Key has no auth button.
- Reauth channel shows reason.
- Same channel has one row.
- Nav badge count.
- No console errors.

- [ ] **Step 5: Syntax and commit (if authorized)**

Run: `node --check src/assets/app.js`
Expected: no output.

```bash
git add src/assets/index.html src/assets/app.js src/assets/style.css
git commit -m "feat: add channel authorization view"
```

---

### Task 7: Rules table, rule editor, push preview, and banner

**Files:**
- Modify: `src/assets/index.html`
- Modify: `src/assets/app.js`
- Modify: `src/assets/style.css`

**Interfaces:**
- Consumes: rule `key_mode`, channel metadata, authorization state, push preview groups.
- Produces: required mode radio, read-only rule status, no inline confirm, grouped preview with reauth.

- [ ] **Step 1: Rule table**

- Remove the inline “确认渠道” button and `handleRulesTableClick` confirm branch.
- Add columns “规则” and “渠道授权”.
- Status map from `state.channelAuth`.
- Clicking a status opens `#/channels` detail or modal.
- Rule toggle sends `key_mode: rule.key_mode`.

- [ ] **Step 2: Rule editor**

- Add required radio group `replace`/`append`, default replace.
- Disable append for single-key/unknown mode.
- For an existing append rule, keep append selected even if metadata is unknown/single-key; show warning; do not silently change.
- Save/create payload always includes `key_mode`.
- Show aggregation warning text from spec 11.3.

- [ ] **Step 3: Push preview**

- Render three groups: will push, will skip, requires reauthorization.
- Remove `confirm_channels` from `POST /push`.
- Button label “推送已授权渠道”.
- Show mode per channel and replace-priority warning.
- Show conflicts? No conflict state; show reauth only.

- [ ] **Step 4: Overview banner**

- Use `stats.authorization_summary`.
- If `actionable_total > 0`, show pending/reauth channels and link to `#/channels`; do not call `startPushFlow`.

- [ ] **Step 5: Manual browser checks**

- A key matching both modes results in one key in preview.
- Replace rule with no keys does not trigger replace warning.
- Reauth group appears; push button excludes it.
- No console errors.

- [ ] **Step 6: Syntax and commit (if authorized)**

Run: `node --check src/assets/app.js`

```bash
git add src/assets/index.html src/assets/app.js src/assets/style.css
git commit -m "feat: wire rule write modes into rules and push preview"
```

---

### Task 8: Settings token three-state and removal cleanup

**Files:**
- Modify: `src/assets/index.html`
- Modify: `src/assets/app.js`
- Test: manual browser check

**Interfaces:**
- Consumes: `GET/PUT /settings`.
- Produces: token mode radio (`keep`/`replace`/`delete`), save button label, confirm on delete; settings channel section removed.

- [ ] **Step 1: HTML**

- Replace the clear-token checkbox with three radio options.
- Disable the token input unless “替换” is selected.
- Remove the channel confirmation section and its button.
- Keep the approval list removal from JS (Task 6 already removed the section; ensure no `$('#settings-confirm-btn')` or `#settings-approved-list` references remain).

- [ ] **Step 2: JS**

- On save:
  - keep: do not send token/clear.
  - replace: require non-empty token; send token.
  - delete: confirm; send `clear_newapi_token: true` only.
- Reject clear + token both (frontend).
- Host change confirmation: if host differs, confirm that approvals are cleared.
- Reload settings after save.

- [ ] **Step 3: Manual checks**

- Keep + blank does not delete.
- Replace + blank shows field error.
- Delete shows confirmation and clears.
- Host change clears approvals.
- Settings page initializes after channel section removal.

- [ ] **Step 4: Syntax and commit (if authorized)**

Run: `node --check src/assets/app.js`

```bash
git add src/assets/index.html src/assets/app.js
git commit -m "feat: make NewAPI token changes explicit"
```

---

### Task 9: Refresh buttons

**Files:**
- Modify: `src/assets/index.html`
- Modify: `src/assets/app.js`
- Modify: `src/assets/style.css`

**Interfaces:**
- Produces: one refresh action per list page; fetch/render split; `setRefreshBusy(button, busy)`.

- [ ] **Step 1: Add buttons**

Add one refresh button to:
- API Keys toolbar
- Rules toolbar
- Channel authorization toolbar
- Schedules actions
- Runs toolbar (replace existing)
- Overview topbar (keep existing)

- [ ] **Step 2: Refactor loaders**

- Add `refresh` parameter to `loadKeys`, `loadRules`, `loadAuthorizations`, `loadRuns`, `loadSchedules`.
- In refresh mode, do not call `setTablePlaceholder` or clear old rows.
- On success, replace data; on failure, keep old data and toast.
- Preserve search/status/page/tab.
- Schedules: if dirty, confirm; fetch first; success replaces and clears dirty; failure keeps edits and dirty.

- [ ] **Step 3: Approvals error state**

- `loadApprovalsQuietly` returns `unknown`/`null` instead of empty arrays on failure.
- Render “状态未知”; do not show “未授权”.

- [ ] **Step 4: Manual checks**

- Refresh does not flash/clear.
- Failure keeps old data.
- Only one refresh button per page.
- Schedules dirty refresh preserves edits on failure.

- [ ] **Step 5: Commit (if authorized)**

```bash
git add src/assets/index.html src/assets/app.js src/assets/style.css
git commit -m "feat: add non-destructive list refresh"
```

---

### Task 10: Static header and mobile navigation

**Files:**
- Modify: `src/assets/style.css`
- Modify: `src/assets/index.html` if nav markup changes

**Interfaces:**
- Consumes: existing topbar/sidebar CSS.

- [ ] **Step 1: Make topbar static**

Set:

```css
.topbar {
  position: static;
  background: transparent;
  backdrop-filter: none;
  border-bottom: 0;
  box-shadow: none;
  z-index: auto;
}
```

- Keep max-width, margin, padding.
- Remove the color-mix background and blur.

- [ ] **Step 2: Mobile nav**

At `max-width: 1000px`:
- Keep `.sidebar` sticky.
- Set `background: var(--surface)`.
- Remove `backdrop-filter`.
- Add `border-bottom: 1px solid var(--border)`.
- Ensure nav horizontal scroll and active state.

- [ ] **Step 3: Verify**

At 390, 1024, 1440:
- No header background band.
- Header does not stick.
- Mobile nav is opaque and readable.
- No horizontal overflow.
- Contrast and focus rings pass.

- [ ] **Step 4: Commit (if authorized)**

```bash
git add src/assets/style.css src/assets/index.html
git commit -m "style: simplify page header and mobile navigation"
```

---

### Task 11: Documentation, ADR, and real NewAPI verification

**Files:**
- Modify: `README.md`
- Modify: `docs/usage.md`
- Create: `docs/adr/0011-rule-key-mode-and-channel-authorization.md`
- Test: real NewAPI temp channel + UI smoke

**Interfaces:**
- Consumes: all previous tasks.

- [ ] **Step 1: Update docs**

Document:
- Per-rule replace/append required.
- R/A aggregation and replace-priority warning.
- Authorization page and reauth.
- Token three-state.
- Refresh.
- Breaking changes: `confirm_channels`, `key_mode` required, `expected_host`/`expected_key_mode` required.
- Migration v1/v2 -> v3.

- [ ] **Step 2: ADR**

Record:
- Per-rule mode is aggregated per channel.
- Replace priority when R non-empty.
- One PUT per channel.
- Authorization bound to Host + mode.
- No pre-authorization without matching keys.

- [ ] **Step 3: Real NewAPI verification**

Using `.env` test config only:
- Read channels #29 (single), #2 (multi), #1 (multi).
- Create temp multi-key channel; test append/replace; delete.
- Create temp single-key channel; verify append blocked; delete.
- Verify channel #2 key hash unchanged.
- Run push through UI with mixed rules; verify final key set `R ∪ A` and one PUT.
- Verify reauth blocks push after mode change.

- [ ] **Step 4: Final checks**

```bash
cargo fmt --check
cargo test
cargo clippy --all-targets -- -D warnings
node --check src/assets/app.js
docker compose build
docker compose up -d --force-recreate
```

- [ ] **Step 5: Commit (if authorized)**

```bash
git add README.md docs/usage.md docs/adr/0011-rule-key-mode-and-channel-authorization.md
git commit -m "docs: document rule write modes and channel authorization"
```

---

## Self-Review Notes

- Spec coverage: schema, R/A, authorization, push matrix, channel metadata, frontend, refresh, header, docs, tests.
- Old behavior removed: `confirm_channels` auto-approval, inline rule confirmation, settings channel confirmation, token checkbox.
- Type names consistent: `KeyMode`, `PlanSnapshot`, `ChannelGroup.key_mode`, `approved_key_mode`, `expected_host`, `expected_key_mode`.
- Review Focus tests assigned: matching tests, push matrix tests, approval host/mode tests, mode-unknown UI checks.
- Commits are optional until the user authorizes them; the executor may run steps without committing.
