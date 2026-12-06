# 主动 Key 采集 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让管理员对多个客户端发起人工采集批次，客户端用一次长轮询取任务、执行本地来源脚本并上报，最新 Key 进入现有 ingest，随后复用现有推送流程写入 NewAPI。

**Architecture:** 服务端新增 `collect` 模块和 V4 表；客户端用 POSIX shell 每 30 秒发一次长轮询（服务端持有 25 秒），收到任务后执行 `sources.d/<source_key>.sh`，用行文本协议上报结果。采集结果调用现有 `validate_ingest` 和 `Db::ingest_key`，不修改 `api_keys` 语义。

**Tech Stack:** Rust 2024、axum 0.8、tokio、rusqlite、serde、现有 `sha2`/`hex`；前端原生 HTML/CSS/JS；客户端 POSIX `sh` + `curl`。

**Spec:** `docs/superpowers/specs/2026-12-01-active-key-collection-design.md`

> 2026-12-02 计划评审修订：已修正管理路由挂载顺序与类型、长轮询竞态、body 限制、宽限时序、结果缺项覆盖、前端路由、shell 超时和测试命令。

## Global Constraints

- 传输只允许客户端发起；服务端不得向客户端发请求。
- Agent 协议使用行文本 `PROTOCOL 1`；管理 API 使用 JSON。
- 客户端每次 cron 运行只发一次长轮询：`POLL 25000`，curl 超时 35 秒，cron 建议 30 秒。
- 每个客户端同时只有一个 `queued` 或 `delivered` 任务。
- 来源必须 `enabled = 1`、`available = 1`、`ingest_source` 以 `<client_slug>/` 开头、`models` 非空，才进入任务。
- `source_key` 只允许 `[A-Za-z0-9._-]{1,64}`。`client_slug` 只允许 `[a-z0-9][a-z0-9_-]{0,31}`。两者都不能含 `/`、空白或控制字符。
- `collect_sources.models` 是权威值；客户端 `MODELS` 只写入 `reported_models`，不能覆盖。
- 任务在 `deadline + grace` 后才标记 `expired`；`deadline` 到 `deadline + grace` 之间接受迟到结果，不重投。
- 采集结果必须覆盖任务快照中的每个来源；缺失项只补写 `skipped` / `missing_item`，不得覆盖已有 `unavailable`；快照外来源整份拒绝。
- 有 skipped 客户端的批次状态是 `partial`；`partial` 批次推送必须在 API 层提交 `confirm_partial=true`。
- 推送复用现有 `push::run`，推送当前全部 active Key，不按批次过滤。
- 审计不记录完整 Key 或令牌，只记录指纹和错误码。
- `collect_enabled` 默认 `false`；关闭时 `/api/agent/v1/*` 返回 404。
- V4 只新增表，不修改现有表；不破坏现有 push 客户端和 API。
- 客户端不依赖 SQLite、cc-switch、`jq` 或 Node。
- 请求上限：poll 8 KiB，结果 128 KiB，poll 响应 64 KiB。
- 单任务来源上限 8；每客户端 poll 20 次/分钟；管理员批次创建 10 次/分钟。

## Review Focus

1. 客户端没有 `$XDG_RUNTIME_DIR` 或 home 只读时，锁目录仍可用；SIGKILL 后的残留锁不会永久阻塞。Task 10。
2. 反向代理在 25 秒前断开时，客户端把 504/超时当作可重试网络错误，不会误判任务成功。Task 6。
3. 来源脚本输出含制表符、换行或控制字符时，服务端拒绝 Key，不写入 `api_keys`。Task 4/7。
4. 采集较慢时下一次 cron 运行与上一次重叠，锁能阻止两个采集同时执行。Task 10。
5. 部分成功批次推送时，缺少 `confirm_partial` 必须被服务端拒绝，不能只靠 UI。Task 9。

---

## File Structure

| 文件 | 职责 |
| --- | --- |
| `src/store.rs` | V4 迁移、`Db::with_conn`、`ingest_key_tx` 重构 |
| `src/collect/mod.rs` | 模块导出 |
| `src/collect/model.rs` | 采集实体、状态枚举、视图类型 |
| `src/collect/auth.rs` | 客户端令牌创建、验证、轮换、吊销 |
| `src/collect/source.rs` | slug/source_key/ingest_source 校验 |
| `src/collect/protocol.rs` | 行文本请求/响应解析和序列化 |
| `src/collect/settings.rs` | `CollectSettings` 读写和范围校验 |
| `src/collect/store.rs` | `impl Db` 的采集表读写 |
| `src/collect/batch.rs` | 批次创建、跳过规则、状态汇总 |
| `src/collect/runner.rs` | 任务投递、重投、过期、启动恢复、后台扫描 |
| `src/collect/hub.rs` | 每客户端等待者和 poll 限速 |
| `src/collect/rate_limit.rs` | 简单滑动窗口限速器 |
| `src/collect/ingest.rs` | 结果校验、快照处理、调用 ingest、模型差异告警 |
| `src/collect/api.rs` | `/api/agent/v1/events`、`/send`、agent 认证 |
| `src/collect/admin.rs` | `/api/admin/collect/*` 管理 API |
| `src/state.rs` | 增加 `collect_hub`、启动恢复 |
| `src/main.rs` | 启动采集过期扫描任务 |
| `src/api.rs` | 挂载 agent/admin 路由、静态资源和 body 限制 |
| `src/assets/collect.js` | 前端采集页面 |
| `src/assets/index.html` | 导航、视图容器、脚本引用 |
| `src/assets/style.css` | 采集页面样式 |
| `client/keyhub-collect.sh` | 客户端采集脚本 |
| `client/agent.env.example` | 客户端配置样例 |
| `client/sources.d.example/env.sh` | 来源脚本样例 |
| `client/test/run.sh` | 客户端脚本测试 |
| `tests/common/mod.rs` | 集成测试共享 helper（含 NewAPI mock） |
| `tests/collect_flow.rs` | 端到端验收 |
| `tests/client_script.rs` | 在 `cargo test` 中运行 shell 测试 |
| `tests/collect_assets.rs` | 前端资源冒烟测试 |

---

### Task 1: V4 迁移、`Db::with_conn`、采集实体

**Files:**
- Modify: `src/store.rs:17`、`:886-936`；更新现有版本断言 `:1294`、`:1324`、`:1375`、`:1724`
- Create: `src/collect/mod.rs`、`src/collect/model.rs`
- Modify: `src/lib.rs`

**Interfaces:**
- Consumes: 现有 `Db`、`api_keys`、`push_runs`。
- Produces:
  - `pub const SCHEMA_VERSION: i64 = 4;`
  - `pub(crate) fn with_conn<T>(&self, f: impl FnOnce(&mut rusqlite::Connection) -> anyhow::Result<T>) -> anyhow::Result<T>`
  - `CollectClient`（不含 `token_hash`）、`CollectClientAuth { pub client: CollectClient, pub token_hash: String }`
  - `CollectSource`、`CollectBatch`、`CollectJob`、`CollectJobItem`、`CollectEvent`、`NewCollectEvent`
  - `RequestedSource`、`ClientStatus`、`BatchStatus`、`JobStatus`、`ItemStatus`、`CollectTrigger`

- [ ] **Step 1: 写迁移测试**

在 `src/store.rs` 的测试模块新增：

```rust
#[test]
fn migrates_v3_to_v4_and_preserves_keys() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(SCHEMA_V1).unwrap();
    conn.execute_batch(SCHEMA_V2).unwrap();
    conn.execute_batch(SCHEMA_V3).unwrap();
    conn.pragma_update(None, "user_version", 3).unwrap();
    conn.execute(
        "INSERT INTO api_keys (source, model, models, key, status, reported_at_ms)
         VALUES ('s','m','[\"m\"]','k','active',1)",
        [],
    ).unwrap();
    migrate(&mut conn).unwrap();
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(version, 4);
    let count: i64 = conn.query_row("SELECT count(*) FROM api_keys", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 1);
    for table in ["collect_clients","collect_sources","collect_batches","collect_jobs",
                  "collect_job_items","collect_events","collect_schedules"] {
        let n: i64 = conn.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1",
            [table], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "missing table {table}");
    }
}
```

- [ ] **Step 2: 运行测试，确认失败**

Run: `cargo test --lib store::tests::migrates_v3_to_v4_and_preserves_keys -v`
Expected: FAIL。

- [ ] **Step 3: 实现 V4 和 `with_conn`**

把设计文档 §7.1 的建表 SQL 原样放入 `SCHEMA_V4`。`migrate` 增加 `version < 4` 分支。`SCHEMA_VERSION = 4`。把现有测试中的 `assert_eq!(version, 3)` 改为 `assert_eq!(version, SCHEMA_VERSION)`。新增：

```rust
pub(crate) fn with_conn<T>(
    &self,
    f: impl FnOnce(&mut rusqlite::Connection) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let mut conn = self.lock();
    f(&mut conn)
}
```

- [ ] **Step 4: 写实体测试**

```rust
#[test]
fn requested_source_roundtrips() {
    let value = RequestedSource {
        source_key: "claude-main".into(),
        ingest_source: "cli_ab12/claude-main".into(),
        models: vec!["claude-sonnet-4-5".into()],
        timeout_ms: 5000,
    };
    let json = serde_json::to_string(&value).unwrap();
    assert_eq!(serde_json::from_str::<RequestedSource>(&json).unwrap(), value);
}

#[test]
fn client_serialization_excludes_token_hash() {
    let client = CollectClient { /* 填必填字段 */ };
    let json = serde_json::to_string(&client).unwrap();
    assert!(!json.contains("token_hash"));
}
```

- [ ] **Step 5: 实现实体**

`CollectClient` 不包含 `token_hash`；令牌哈希只在 `CollectClientAuth`。`CollectJob.requested_sources` 使用 `Vec<RequestedSource>`。状态枚举提供 `as_str()` 和 `parse()`。`NewCollectEvent` 是插入事件的输入类型。

- [ ] **Step 6: 运行测试**

Run: `cargo test --lib store::tests::migrates_v3_to_v4_and_preserves_keys -v`
Run: `cargo test --lib collect::model -v`
Expected: PASS。

- [ ] **Step 7: 提交**

```bash
git add src/store.rs src/collect/mod.rs src/collect/model.rs src/lib.rs
git commit -m "feat: add collect schema and models"
```

---

### Task 2: 客户端令牌与客户端存储

**Files:**
- Create: `src/collect/auth.rs`
- Modify: `src/collect/store.rs`、`src/collect/mod.rs`

**Interfaces:**
- Consumes: Task 1 的 `CollectClient`、`CollectClientAuth`、`ClientStatus`、`Db::with_conn`、`credentials::{generate_token, hash_token, verify_token}`。
- Produces:
  - `pub struct NewCollectClient { pub slug: String, pub name: String }`
  - `pub fn create_client(db: &Db, input: &NewCollectClient, now_ms: i64) -> anyhow::Result<(CollectClient, String)>`
  - `pub fn authenticate(db: &Db, token: &str) -> anyhow::Result<Option<CollectClient>>`（返回 `Active` 和 `Disabled`；`Revoked`/未知返回 `None`）
  - `pub fn rotate_token(db: &Db, client_id: i64, now_ms: i64) -> anyhow::Result<String>`
  - `pub fn revoke_client(db: &Db, client_id: i64, now_ms: i64) -> anyhow::Result<()>`
  - `Db::{create_collect_client, collect_client_by_slug, collect_client_auth_by_token_hash, list_collect_clients, set_collect_client_status, rotate_collect_client_token, touch_collect_client_seen, touch_collect_client_success}`

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn create_client_stores_only_hash_and_returns_token_once() {
    let db = Db::in_memory().unwrap();
    let (client, token) = create_client(
        &db, &NewCollectClient { slug: "cli_a".into(), name: "A".into() }, 100,
    ).unwrap();
    assert_eq!(client.slug, "cli_a");
    assert_eq!(token.len(), 64);
    assert!(db.collect_client_auth_by_token_hash(&hash_token(&token)).unwrap().is_some());
    assert!(!serde_json::to_string(&client).unwrap().contains("token_hash"));
}

#[test]
fn authenticate_returns_active_and_disabled_but_not_revoked() {
    let db = Db::in_memory().unwrap();
    let (client, token) = create_client(&db, &NewCollectClient { slug: "cli_a".into(), name: "A".into() }, 100).unwrap();
    assert!(authenticate(&db, &token).unwrap().is_some());
    db.set_collect_client_status(client.id, ClientStatus::Disabled, 150).unwrap();
    assert!(authenticate(&db, &token).unwrap().is_some());
    revoke_client(&db, client.id, 200).unwrap();
    assert!(authenticate(&db, &token).unwrap().is_none());
    assert!(authenticate(&db, "bad").unwrap().is_none());
}

#[test]
fn rotate_invalidates_old_token() {
    let db = Db::in_memory().unwrap();
    let (client, old) = create_client(&db, &NewCollectClient { slug: "cli_a".into(), name: "A".into() }, 100).unwrap();
    let new = rotate_token(&db, client.id, 200).unwrap();
    assert!(authenticate(&db, &old).unwrap().is_none());
    assert!(authenticate(&db, &new).unwrap().is_some());
}
```

- [ ] **Step 2: 运行测试，确认失败**

Run: `cargo test --lib collect::auth -v`
Expected: FAIL。

- [ ] **Step 3: 实现**

`create_client` 校验 slug（共享 Task 3 的 `validate_client_slug`；本任务可先内联，Task 3 替换），生成令牌，保存哈希。`authenticate` 先 `hash_token`，按哈希取 `CollectClientAuth`，用 `verify_token` 复核；`Revoked` 返回 `None`，`Active`/`Disabled` 返回 `Some`。`touch_collect_client_seen`：

```sql
UPDATE collect_clients
SET last_seen_ms = ?2, updated_at_ms = ?2
WHERE id = ?1 AND (last_seen_ms IS NULL OR last_seen_ms < ?2 - 5000)
```

- [ ] **Step 4: 运行测试**

Run: `cargo test --lib collect::auth -v`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add src/collect/auth.rs src/collect/store.rs src/collect/mod.rs
git commit -m "feat: add collect client tokens and store"
```

---

### Task 3: 来源生命周期与校验

**Files:**
- Create: `src/collect/source.rs`
- Modify: `src/collect/store.rs`、`src/collect/mod.rs`

**Interfaces:**
- Consumes: Task 1 的 `CollectSource`、Task 2 的客户端。
- Produces:
  - `pub fn validate_client_slug(slug: &str) -> anyhow::Result<()>` -> `^[a-z0-9][a-z0-9_-]{0,31}$`
  - `pub fn validate_source_key(key: &str) -> anyhow::Result<()>` -> `^[A-Za-z0-9._-]{1,64}$`
  - `pub fn default_ingest_source(slug: &str, source_key: &str) -> String`
  - `pub fn validate_ingest_source(slug: &str, ingest_source: &str) -> anyhow::Result<()>`（前缀 `<slug>/`，后缀必须通过 `validate_source_key`）
  - `pub struct CollectSourcePatch { pub enabled: Option<bool>, pub ingest_source: Option<String>, pub models: Option<Vec<String>> }`
  - `Db::{upsert_collect_sources, mark_collect_sources_missing, mark_all_collect_sources_unavailable, list_collect_sources, update_collect_source}`

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn first_report_creates_disabled_sources() {
    let db = Db::in_memory().unwrap();
    let (client, _) = create_client(&db, &NewCollectClient { slug: "cli_a".into(), name: "A".into() }, 1).unwrap();
    db.upsert_collect_sources(client.id, &["claude".into(), "codex".into()], 10).unwrap();
    let rows = db.list_collect_sources(client.id).unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| !r.enabled && r.available));
    assert_eq!(rows.iter().find(|r| r.source_key == "claude").unwrap().ingest_source, "cli_a/claude");
}

#[test]
fn missing_and_empty_sources_update_availability() {
    let db = Db::in_memory().unwrap();
    let (client, _) = create_client(&db, &NewCollectClient { slug: "cli_a".into(), name: "A".into() }, 1).unwrap();
    db.upsert_collect_sources(client.id, &["a".into(), "b".into()], 10).unwrap();
    db.mark_collect_sources_missing(client.id, &["a".into()], 20).unwrap();
    assert!(!db.list_collect_sources(client.id).unwrap().iter().find(|r| r.source_key == "b").unwrap().available);
    db.mark_all_collect_sources_unavailable(client.id, 30).unwrap();
    assert!(db.list_collect_sources(client.id).unwrap().iter().all(|r| !r.available));
}

#[test]
fn source_key_charset_is_restricted() {
    assert!(validate_source_key("claude-main").is_ok());
    assert!(validate_source_key("a/b").is_err());
    assert!(validate_source_key("a b").is_err());
    assert!(validate_source_key("../x").is_err());
    assert!(validate_ingest_source("cli_a", "cli_a/a/b").is_err());
}

#[test]
fn enabling_source_requires_models() {
    let db = Db::in_memory().unwrap();
    let (client, _) = create_client(&db, &NewCollectClient { slug: "cli_a".into(), name: "A".into() }, 1).unwrap();
    db.upsert_collect_sources(client.id, &["a".into()], 10).unwrap();
    assert!(db.update_collect_source(client.id, "a", &CollectSourcePatch {
        enabled: Some(true), ingest_source: None, models: None,
    }, 20).is_err());
}
```

- [ ] **Step 2: 运行测试，确认失败**

Run: `cargo test --lib collect::source -v`
Expected: FAIL。

- [ ] **Step 3: 实现**

`upsert_collect_sources` 使用 `INSERT ... ON CONFLICT(client_id, source_key) DO UPDATE SET available=1, last_seen_ms=?`。`list_collect_sources` 使用 `ORDER BY source_key`。`update_collect_source` 若最终 `enabled=true` 且 `models` 为空，返回错误。`ingest_source` 前缀和后缀都校验。

- [ ] **Step 4: 运行测试**

Run: `cargo test --lib collect::source -v`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add src/collect/source.rs src/collect/store.rs src/collect/mod.rs
git commit -m "feat: add collect source lifecycle"
```

---

### Task 4: 行文本协议

**Files:**
- Create: `src/collect/protocol.rs`
- Modify: `src/collect/mod.rs`

**Interfaces:**
- Produces:
  - `PollMode`、`PollRequest`、`parse_poll_request`
  - `PollResponse`、`JobSource`、`CheckSource`、`render_poll_response`
  - `ResultRequest`、`ResultItem`、`ResultItemStatus`、`parse_result_request`
  - `ResultResponse`、`render_result_response`

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn parses_poll_and_check() {
    let poll = parse_poll_request("PROTOCOL 1\nPOLL 25000\nAGENT_VERSION 0.1.0\nSOURCES a b\nEND\n").unwrap();
    assert_eq!(poll.mode, PollMode::Poll);
    assert_eq!(poll.wait_ms, 25000);
    assert_eq!(poll.sources.unwrap(), vec!["a", "b"]);
    let check = parse_poll_request("PROTOCOL 1\nCHECK\nSOURCES a\nEND\n").unwrap();
    assert_eq!(check.mode, PollMode::Check);
}

#[test]
fn rejects_missing_protocol_end_and_unknown_verb() {
    assert!(parse_poll_request("POLL 0\nEND\n").is_err());
    assert!(parse_poll_request("PROTOCOL 1\nPOLL 0\n").is_err());
    assert!(parse_poll_request("PROTOCOL 1\nWAT\nEND\n").is_err());
}

#[test]
fn parses_result_and_requires_key_for_ok() {
    let req = parse_result_request(
        "PROTOCOL 1\nRESULT job_1\nITEM a OK\nKEY\tsk-1\nMODELS\tm1,m2\nITEM b ERROR not_found\nEND\n"
    ).unwrap();
    assert_eq!(req.items.len(), 2);
    assert_eq!(req.items[0].key.as_deref(), Some("sk-1"));
    assert!(parse_result_request("PROTOCOL 1\nRESULT job_1\nITEM a OK\nEND\n").is_err());
}

#[test]
fn rejects_control_chars_and_duplicate_items() {
    assert!(parse_result_request("PROTOCOL 1\nRESULT j\nITEM a OK\nKEY\tsk\r1\nEND\n").is_err());
    assert!(parse_result_request("PROTOCOL 1\nRESULT j\nITEM a OK\nKEY\tsk\nITEM a OK\nKEY\tsk\nEND\n").is_err());
}
```

- [ ] **Step 2: 运行测试，确认失败**

Run: `cargo test --lib collect::protocol -v`
Expected: FAIL。

- [ ] **Step 3: 实现**

按行解析，忽略空行；第一行必须是 `PROTOCOL <n>`，最后一行必须是 `END`。`POLL` 只允许一次，参数非负整数。`CHECK` 与 `POLL` 互斥。`SOURCES` 按空格切分，去重。`RESULT` 后只允许 `ITEM`、`KEY`、`MODELS`。`KEY` 必须恰好一行，不能含 `\t`、`\r`、`\n` 或控制字符。`MODELS` 逗号分隔，最多 32 个。重复 `ITEM` 返回错误。

- [ ] **Step 4: 运行测试**

Run: `cargo test --lib collect::protocol -v`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add src/collect/protocol.rs src/collect/mod.rs
git commit -m "feat: add collect text protocol"
```

---

### Task 5a: 采集设置、批次创建与状态汇总

**Files:**
- Create: `src/collect/settings.rs`、`src/collect/batch.rs`
- Modify: `src/collect/store.rs`、`src/collect/mod.rs`

**Interfaces:**
- Consumes: Task 1 实体、Task 3 来源、Task 2 客户端。
- Produces:
  - `CollectSettings::default()`、`load(&Db)`、`save(&Db)`
  - `NewBatch`、`SkippedClient`、`BatchCreation`、`create_batch`
  - `recompute_batch`
  - `Db::{create_collect_batch, create_collect_job, active_collect_job, collect_batch, list_collect_batches, collect_batch_jobs, collect_job_items, set_collect_batch_push_run, insert_collect_event, list_collect_events}`

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn batch_skips_disabled_busy_and_empty_sources() {
    let db = Db::in_memory().unwrap();
    let settings = CollectSettings::default();
    let (a, _) = create_client(&db, &NewCollectClient { slug: "cli_a".into(), name: "A".into() }, 1).unwrap();
    let (b, _) = create_client(&db, &NewCollectClient { slug: "cli_b".into(), name: "B".into() }, 1).unwrap();
    db.upsert_collect_sources(a.id, &["x".into()], 10).unwrap();
    db.update_collect_source(a.id, "x", &CollectSourcePatch {
        enabled: Some(true), ingest_source: None, models: Some(vec!["m".into()]),
    }, 20).unwrap();
    let creation = create_batch(&db, &NewBatch {
        label: Some("incident".into()), client_ids: vec![a.id, b.id],
        source_keys: None, trigger: CollectTrigger::Manual,
        parent_batch_id: None, requested_by: Some("admin".into()),
    }, &settings, 100).unwrap();
    assert_eq!(creation.jobs.len(), 1);
    assert_eq!(creation.skipped.len(), 1);
    assert_eq!(creation.batch.clients_skipped, 1);
}

#[test]
fn batch_with_no_eligible_clients_fails_with_note() {
    // 全部客户端 disabled；断言 status == Failed，note == Some("no_eligible_clients")。
}

#[test]
fn batch_truncates_sources_to_limit() {
    // settings.max_sources_per_job = 2；客户端有 4 个启用来源；
    // 断言任务的 requested_sources 按 source_key 排序后只保留前 2 个。
}

#[test]
fn incident_event_is_persisted_and_listed() {
    // insert_collect_event；list_collect_events 返回该事件，按时间倒序。
}
```

- [ ] **Step 2: 运行测试，确认失败**

Run: `cargo test --lib collect::batch -v`
Run: `cargo test --lib collect::settings -v`
Expected: FAIL。

- [ ] **Step 3: 实现设置和批次**

`CollectSettings` 从 `settings` 表读取；缺失时用设计文档 §12.1 默认值，`enabled=false`。保存前校验范围：`poll_timeout_ms <= 25_000`、`source_timeout_ms 1..=30_000`、`budget_ms 1_000..=300_000`、`max_sources_per_job 1..=32`、`job_deadline_secs 60..=4_200`、`offline_after_secs 60..=3_600`、`redeliver_after_secs 30..=600`、`result_grace_secs 0..=120`。

`create_batch`：
1. 插入批次，`clients_total = client_ids.len()`。
2. 对每个客户端：非 active -> skipped；`active_collect_job` 存在 -> `skipped_busy`；加载来源，按 `enabled && available && models 非空` 过滤，与 `source_keys` 取交集，按 `source_key` 排序，截断到 `max_sources_per_job`；为空 -> `skipped_no_sources`。
3. 创建任务，快照含 `source_key/ingest_source/models/timeout_ms`，`deadline_at_ms = now + job_deadline_secs*1000`。
4. 无任务时 `status=failed, note=Some("no_eligible_clients")`；否则 `queued`。

`recompute_batch`：无任务 -> failed；有 `queued`/`delivered` -> running；全部 `succeeded` 且 skipped=0 -> success；全部失败/过期/取消且无成功 -> failed；其他 -> partial。更新计数和 `finished_at_ms`。

- [ ] **Step 4: 运行测试**

Run: `cargo test --lib collect::batch -v`
Run: `cargo test --lib collect::settings -v`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add src/collect/settings.rs src/collect/batch.rs src/collect/store.rs src/collect/mod.rs
git commit -m "feat: add collect batches and settings"
```

---

### Task 5b: 任务投递、重投、过期、启动恢复与后台扫描

**Files:**
- Create: `src/collect/runner.rs`
- Modify: `src/collect/store.rs`、`src/main.rs`、`src/state.rs`、`src/collect/mod.rs`

**Interfaces:**
- Consumes: Task 5a 的批次、任务、设置。
- Produces:
  - `DeliverableJob { pub job: CollectJob, pub sources: Vec<RequestedSource>, pub budget_ms: u64 }`
  - `take_next_job(db, client_id, current_sources, settings, now_ms) -> Result<Option<DeliverableJob>>`
  - `expire_jobs(db, settings, now_ms) -> Result<Vec<i64>>`
  - `recover_orphans(db, settings, now_ms) -> Result<Vec<i64>>`
  - `run_expirer(state, shutdown)`
  - `Db::{mark_collect_job_delivered, expire_collect_jobs, recover_collect_orphans, cancel_collect_batch}`

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn take_next_job_filters_unavailable_sources_and_marks_delivered() {
    // 任务快照 a,b；current_sources=["a"]；断言 sources 只有 a，
    // b 写入 skipped/unavailable；任务 Delivered；attempt 仍为 1；批次 Running。
}

#[test]
fn no_available_sources_fails_job_and_returns_none() {
    // current_sources=[]；任务 Failed/no_available_sources；返回 None。
}

#[test]
fn redelivery_increments_attempt_only_on_second_delivery() {
    // 第一次 delivery attempt=1；超过 redeliver 阈值后第二次 delivery attempt=2。
}

#[test]
fn take_next_job_never_expires_after_deadline() {
    // now > deadline 但 < deadline+grace；返回 None，任务仍 Delivered/Queued。
}

#[test]
fn expires_only_after_deadline_plus_grace() {
    // expire_jobs(deadline+grace-1) 不改状态；expire_jobs(deadline+grace) -> Expired。
}

#[test]
fn recover_orphans_fails_delivered_recomputes_batch_and_keeps_queued() {
    // 两个任务：delivered、queued；断言 delivered -> failed/server_restart，
    // queued 不变，返回受影响批次，批次状态更新。
}
```

- [ ] **Step 2: 运行测试，确认失败**

Run: `cargo test --lib collect::runner -v`
Expected: FAIL。

- [ ] **Step 3: 实现投递和过期**

`take_next_job` 查询最早的 `queued`，或 `delivered` 且 `delivered_at_ms <= now - redeliver_after_ms` 且未到 `deadline` 的任务。按 `current_sources` 过滤；被过滤来源只在没有现有 item 时插入 `skipped/unavailable`。若无来源，标记 `failed/no_available_sources`，重算批次，返回 `None`。否则标记 `delivered`；首次投递 `attempt` 保持 1，重投时 `attempt += 1`；批次若为 `queued` 则改为 `running` 并写 `started_at_ms`。`budget_ms = min(settings.budget_ms, deadline - now)`。**不在投递时过期**；`budget_ms <= 0` 时跳过该任务并返回 `None`，任务仍保持原状态，由 `expire_jobs` 在 `deadline + grace` 后处理。

`expire_jobs(db, settings, now)`：`status IN ('queued','delivered') AND deadline_at_ms + grace_ms <= now` -> `expired`，返回受影响批次 ID。

`recover_orphans(db, settings, now)`：把 `delivered` 任务标记 `failed/server_restart`；`queued` 保留；返回受影响批次 ID。`AppState::new` 在初始化时调用它并 `recompute_batch`。

`run_expirer`：每 5 秒检查 `CollectSettings.enabled`；启用时调用 `expire_jobs`，对返回批次调用 `recompute_batch`。在 `main.rs` 与现有 `scheduler::run` 并列启动。

- [ ] **Step 4: 运行测试**

Run: `cargo test --lib collect::runner -v`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add src/collect/runner.rs src/collect/store.rs src/main.rs src/state.rs src/collect/mod.rs
git commit -m "feat: add collect job delivery and expiry"
```

---

### Task 6: 长轮询等待者、限速与 agent 端点

**Files:**
- Create: `src/collect/hub.rs`、`src/collect/rate_limit.rs`、`src/collect/api.rs`
- Modify: `src/state.rs`、`src/api.rs`、`src/collect/mod.rs`

**Interfaces:**
- Consumes: Task 2 认证、Task 3 来源、Task 4 协议、Task 5b `take_next_job`、Task 5a 设置。
- Produces:
  - `CollectHub::new()`、`begin_wait(client_id) -> Result<WaitGuard, WaitError>`、`notify(client_id)`、`allow_poll(client_id, limit, window) -> bool`
  - `WaitGuard::wait(Duration) -> bool`
  - `RateLimiter::new()`、`allow(key, limit, window) -> bool`
  - `pub fn agent_router(state: AppState) -> Router<AppState>`
  - `AppState.collect_hub: Arc<CollectHub>`

- [ ] **Step 1: 写失败测试**

```rust
#[tokio::test]
async fn only_one_waiter_per_client() {
    let hub = CollectHub::new();
    let first = hub.begin_wait(1).unwrap();
    assert!(matches!(hub.begin_wait(1), Err(WaitError::AlreadyPolling)));
    drop(first);
    assert!(hub.begin_wait(1).is_ok());
}

#[tokio::test]
async fn notify_wakes_waiter() {
    let hub = CollectHub::new();
    let guard = hub.begin_wait(1).unwrap();
    hub.notify(1);
    assert!(guard.wait(Duration::from_millis(200)).await);
}

#[test]
fn rate_limiter_allows_then_blocks() {
    let limiter = RateLimiter::new();
    assert!(limiter.allow(1, 2, Duration::from_secs(60)));
    assert!(limiter.allow(1, 2, Duration::from_secs(60)));
    assert!(!limiter.allow(1, 2, Duration::from_secs(60)));
}
```

在 `src/collect/api.rs` 或 `tests/collect_poll.rs`：

```rust
#[tokio::test]
async fn check_returns_sources_without_claiming_job() { /* 任务仍 queued */ }
#[tokio::test]
async fn poll_returns_idle_when_no_job() { /* POLL 0 -> IDLE */ }
#[tokio::test]
async fn poll_wakes_immediately_when_job_is_created() { /* 先 poll，再插任务并 notify */ }
#[tokio::test]
async fn second_concurrent_poll_returns_already_polling() {}
#[tokio::test]
async fn disabled_flag_returns_404() {}
#[tokio::test]
async fn unauthorized_returns_401_and_disabled_returns_403() {}
#[tokio::test]
async fn first_poll_updates_last_seen_from_null() {}
#[tokio::test]
async fn poll_body_over_8k_returns_413() {}
```

- [ ] **Step 2: 运行测试，确认失败**

Run: `cargo test --lib collect::hub -v`
Run: `cargo test --lib collect::api -v`
Expected: FAIL。

- [ ] **Step 3: 实现 Hub、限速和端点**

`CollectHub` 用 `parking_lot::Mutex<HashMap<i64, Arc<Notify>>>`。`begin_wait` 插入，已存在返回 `AlreadyPolling`；`WaitGuard::Drop` 删除；`notify` 调 `notify_one`。`WaitGuard::wait(timeout)` 用 `tokio::time::timeout`。`allow_poll` 使用 `RateLimiter`。

`agent_router(state) -> Router<AppState>`：
- `POST /events`、`POST /send`。
- `.layer(DefaultBodyLimit::max(128 * 1024))`；不使用 `disable()`。
- `.route_layer(middleware::from_fn_with_state(state.clone(), require_agent))`。
- `require_agent`：`enabled=false` 返回 404；Bearer 认证；`Revoked`/未知 401；`Disabled` 403；把 `CollectClient` 放进 extensions。

`events`：
1. 读取 body，`/events` 检查 8 KiB，超限 413。
2. `parse_poll_request`。
3. 按 `sources` 更新来源；`Some(list)` -> upsert + mark_missing；`Some(empty)` -> mark_all_unavailable；`None` -> 不动。
4. `allow_poll(client_id, 20, 60s)`；超限 429。
5. `touch_collect_client_seen`（SQL 已处理 NULL 和 5 秒节流）。
6. `CHECK` -> 返回 `CheckOk`，不领取任务。
7. `POLL`：
   - `wait_ms > 0` 时先 `begin_wait`；`AlreadyPolling` -> 409。
   - 然后 `take_next_job`；有任务则 drop guard，返回 `Job`。
   - 无任务则 `guard.wait(min(wait_ms, poll_timeout_ms))`；唤醒后再 `take_next_job` 一次；仍无 -> `Idle`。
   - `wait_ms == 0`：直接 `take_next_job`，无 -> `Idle`。
8. 响应 `text/plain`、`Cache-Control: no-store`。

- [ ] **Step 4: 挂载**

`AppState` 增加 `collect_hub`。`api::router`：

```rust
let agent = crate::collect::api::agent_router(state.clone());
...
.nest("/api/agent/v1", agent)
.with_state(state)
```

`bearer_token` 改为 `pub(crate)`。

- [ ] **Step 5: 运行测试**

Run: `cargo test --lib collect::hub -v`
Run: `cargo test --lib collect::api -v`
Expected: PASS。

- [ ] **Step 6: 提交**

```bash
git add src/collect/hub.rs src/collect/rate_limit.rs src/collect/api.rs src/state.rs src/api.rs src/collect/mod.rs
git commit -m "feat: add agent long-poll endpoints"
```

---

### Task 7: 结果入库与 `send` 端点

**Files:**
- Create: `src/collect/ingest.rs`
- Modify: `src/collect/api.rs`、`src/store.rs`、`src/collect/store.rs`

**Interfaces:**
- Consumes: Task 4 `ResultRequest`、Task 5b 任务、Task 5a 设置、现有 `validate_ingest`、`Db::ingest_key`。
- Produces:
  - `AppliedResult { pub job_status: JobStatus, pub items: Vec<CollectJobItem> }`
  - `apply_result(state, client, request, now_ms) -> anyhow::Result<AppliedResult>`
  - `pub(crate) fn ingest_key_tx(tx: &Transaction<'_>, input: NormalizedIngest, now_ms: i64) -> anyhow::Result<IngestOutcome>`（在 `src/store.rs`）
  - `Db::ingest_collect_item(job_id, item, snapshot, now_ms) -> Result<CollectJobItem>`
  - `Db::{collect_job_by_uid, insert_collect_job_item_if_absent, update_collect_source_reported_models, finish_collect_job}`

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn result_ingests_key_and_finishes_job() { /* 快照 a；ITEM a OK KEY sk-1；断言 api_keys active，任务 Succeeded */ }
#[test]
fn missing_item_is_skipped_and_job_is_partial() { /* 快照 a,b；只提交 a；b Skipped/missing_item */ }
#[test]
fn unavailable_item_is_not_overwritten_by_missing_item() { /* 先写 b Skipped/unavailable，再提交缺 b；b 仍 unavailable */ }
#[test]
fn unexpected_source_rejects_whole_result() { /* 快照 a；提交 a 和 c；ERROR unexpected_source，不新增 api_keys */ }
#[test]
fn duplicate_result_does_not_ingest_twice() {}
#[test]
fn server_models_win_and_reported_models_is_stored() { /* 断言 ingest 用 server models，reported_models 记录客户端值 */ }
#[test]
fn model_mismatch_writes_warning_event() {}
#[test]
fn late_result_within_grace_is_accepted_after_deadline() {}
#[test]
fn audit_event_does_not_contain_key() { /* collect_events.detail 不含 sk-1 */ }
```

- [ ] **Step 2: 运行测试，确认失败**

Run: `cargo test --lib collect::ingest -v`
Expected: FAIL。

- [ ] **Step 3: 实现结果处理**

`Db::ingest_key` 重构：把事务体提取为 `pub(crate) fn ingest_key_tx(tx, input, now_ms)`；`Db::ingest_key` 开事务调用它；`Db::ingest_collect_item` 开事务，调用 `ingest_key_tx`，写 item，提交。

`apply_result`：
1. `collect_job_by_uid`；不存在或不属于客户端 -> `ERROR bad_request`。
2. 状态 `Delivered`；已终态 -> 返回 `OK`，不重复写入。
3. `now > deadline + grace` -> `ERROR job_expired`。
4. `ITEM` 必须在快照内；重复拒绝；快照外整份拒绝 `unexpected_source`。
5. 缺项：只在没有现有 item 时插入 `Skipped/missing_item`；已有 `unavailable` 保留。
6. `Ok`：`validate_ingest(key, snapshot.ingest_source, snapshot.models.clone())`；失败 -> 该项 failed；成功 -> `ingest_collect_item`。
7. `Error code`：校验 code；写入 failed。
8. 更新 `collect_sources.reported_models`（客户端 `MODELS`）；与 `models` 不同则写 `collect_events` 警告。
9. 汇总任务状态；`finish_collect_job`；`recompute_batch`；更新客户端 `last_success_ms`/`last_error_code`。
10. 写 `collect_events`，只存指纹。

`send` 处理器：128 KiB body 限制、认证、`parse_result_request`、`apply_result`、文本响应。

- [ ] **Step 4: 运行测试**

Run: `cargo test --lib collect::ingest -v`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add src/collect/ingest.rs src/collect/api.rs src/collect/store.rs src/store.rs
git commit -m "feat: ingest collect results"
```

---

### Task 8: 管理 API：设置、客户端、来源

**Files:**
- Create: `src/collect/admin.rs`
- Modify: `src/api.rs`、`src/collect/mod.rs`

**Interfaces:**
- Consumes: Task 2 客户端、Task 3 来源、Task 5a 设置。
- Produces:
  - `pub fn admin_router(state: AppState) -> Router<AppState>`（路由相对 `/collect/...`）
  - `CollectSettingsView`、`CreateClientRequest/Response`、`UpdateClientRequest`、`UpdateSourceRequest`
  - 路由（相对 `admin`）：
    - `GET/PUT /collect/settings`
    - `GET/POST /collect/clients`
    - `GET/PATCH /collect/clients/{id}`
    - `POST /collect/clients/{id}/rotate-token`
    - `POST /collect/clients/{id}/revoke`
    - `GET /collect/clients/{id}/sources`
    - `PUT /collect/clients/{id}/sources/{source_key}`

- [ ] **Step 1: 写失败测试**

```rust
#[tokio::test]
async fn create_client_returns_token_once_and_no_hash() { /* token 仅创建响应出现；列表不含 token/hash */ }
#[tokio::test]
async fn enable_source_requires_models() {}
#[tokio::test]
async fn ingest_source_must_keep_prefix() {}
#[tokio::test]
async fn settings_toggle_enables_agent_endpoints() { /* PUT enabled=true；agent 无令牌 -> 401 而不是 404 */ }
```

- [ ] **Step 2: 运行测试，确认失败**

Run: `cargo test --lib collect::admin -v`
Expected: FAIL。

- [ ] **Step 3: 实现管理路由**

在 `api.rs` 中把 `ok`、`SuccessEnvelope`、`ApiResult`、`ApiError` 及其构造函数改为 `pub(crate)`。

`api::router` 中先合并，再加管理员中间件：

```rust
let admin = Router::new()
    .route("/me", get(me))
    // ... 现有路由
    .merge(crate::collect::admin::admin_router(state.clone()))
    .route_layer(middleware::from_fn_with_state(state.clone(), require_admin));
```

`admin_router` 只注册相对路径 `/collect/...`，不要写 `/api/admin` 前缀。

- 设置：返回 `CollectSettings`；`PUT` 先 `save` 再返回。
- 创建客户端：`create_client`，响应 `{ client, token, notice }`；`client` 是 `CollectClient`，不含哈希。
- 更新客户端：只允许 `name`、`poll_interval_secs`、`status`（active/disabled）。
- 来源更新：`CollectSourcePatch`；`enabled=true` 且 models 为空 400；`ingest_source` 前缀校验。
- 所有写操作写 `collect_events`。

- [ ] **Step 4: 运行测试**

Run: `cargo test --lib collect::admin -v`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add src/collect/admin.rs src/api.rs src/collect/mod.rs
git commit -m "feat: add collect admin clients and sources"
```

---

### Task 9: 管理 API：批次、重试、取消、推送

**Files:**
- Modify: `src/collect/admin.rs`、`src/api.rs`

**Interfaces:**
- Consumes: Task 5a 批次、Task 5b 投递、现有 `push::preview`、`push::run`。
- Produces:
  - 路由（相对 `admin`）：
    - `POST/GET /collect/batches`
    - `GET /collect/batches/{id}`
    - `POST /collect/batches/{id}/retry`
    - `POST /collect/batches/{id}/cancel`
    - `POST /collect/batches/{id}/push`
    - `GET /collect/events`
  - `pub(crate) fn push_batch(state: &AppState, batch_id: i64, confirm_partial: bool) -> ApiResult<PushSummary>`
  - `run_manual_push(state) -> ApiResult<PushSummary>`（从 `trigger_push` 提取）

- [ ] **Step 1: 写失败测试**

```rust
#[tokio::test]
async fn create_batch_returns_jobs_and_skipped() {}
#[tokio::test]
async fn partial_batch_push_requires_confirm_partial() {
    // POST {} -> 409 confirm_partial_required；
    // POST {"confirm_partial":true} -> 200 或 skipped。
}
#[tokio::test]
async fn retry_creates_child_batch_with_failed_clients() {}
#[tokio::test]
async fn cancel_marks_active_jobs_canceled() {}
#[tokio::test]
async fn batch_creation_is_rate_limited() { /* 第 11 次 -> 429 */ }
```

- [ ] **Step 2: 运行测试，确认失败**

Run: `cargo test --lib collect::admin -v`
Expected: FAIL。

- [ ] **Step 3: 实现批次管理**

- 创建：`create_batch`；返回 `BatchCreation`；对新任务调用 `state.collect_hub.notify(client_id)`；用 `RateLimiter` 限制 10 次/分钟。
- 列表：分页，默认 50。
- 详情：批次 + 任务 + items；不返回 Key。
- 重试：父批次中 `failed`/`expired` 的客户端，创建 `trigger=Retry`、`parent_batch_id` 的新批次。
- 取消：`cancel_collect_batch` 把 `queued`/`delivered` 任务置 `canceled`，批次 `canceled`；写审计。
- 推送：
  - `success` -> 允许。
  - `partial` 且 `confirm_partial != true` -> 409 `confirm_partial_required`。
  - `failed`/`canceled` -> 409 `batch_not_pushable`。
  - 调用 `run_manual_push`；成功后 `set_collect_batch_push_run`；写审计。
- 事件：只读，按时间倒序，`limit <= 200`。

- [ ] **Step 4: 运行测试**

Run: `cargo test --lib collect::admin -v`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add src/collect/admin.rs src/api.rs src/collect/rate_limit.rs
git commit -m "feat: add collect batch admin and push handoff"
```

---

### Task 10: 客户端 shell 脚本与测试

**Files:**
- Create: `client/keyhub-collect.sh`、`client/agent.env.example`、`client/sources.d.example/env.sh`、`client/test/fake-bin/curl`、`client/test/run.sh`、`client/README.md`
- Create: `tests/client_script.rs`

**Interfaces:**
- Consumes: Agent 行文本协议。
- Produces: `keyhub-collect.sh run`、`check`；退出码 0/2/3/4/5/6。

- [ ] **Step 1: 写 shell 测试场景**

`client/test/run.sh` 使用临时目录和伪造 `curl`。伪造 `curl` 必须支持 `-sS`、`-o FILE`、`-w '%{http_code}'`、`--max-time`、`-H`、`--data-binary @FILE`，并按 URL 返回 `$FAKE_POLL_RESPONSE` 或记录 body 后返回 `$FAKE_SEND_RESPONSE`；HTTP 码由 `$FAKE_HTTP_CODE` 控制。

场景：

```sh
# 1 IDLE -> exit 0，无 send
# 2 COLLECT 成功 -> send 含 ITEM/KEY
# 3 来源 exit 1 -> ITEM ... ERROR command_failed
# 4 来源超时 -> ITEM ... ERROR timeout（watchdog 返回 124）
# 5 HTTP 401 -> exit 3
# 6 锁目录已存在且 PID 存活 -> exit 6
# 7 残留锁，PID 不存在 -> 正常执行
# 8 状态脚本不可执行 -> permission_denied
```

- [ ] **Step 2: 运行测试，确认失败**

Run: `sh client/test/run.sh`
Expected: FAIL。

- [ ] **Step 3: 实现脚本**

要点：

- `set -eu`；读取 `agent.env`；令牌文件权限检查。
- 锁：`mkdir "$LOCK_DIR"`；写 `pid`；`trap` 清理；残留锁按 PID 和 mtime 检测。
- `curl` 使用：
  ```sh
  http_code=$(curl -sS -o "$body" -w '%{http_code}' --max-time "$HTTP_TIMEOUT_SECS" ...)
  ```
  401/403 -> exit 3；5xx/超时/网络 -> exit 5。
- 解析 `COLLECT`/`SOURCE`/`IDLE`/`ERROR`。
- 来源：`sources.d/<key>.sh` 存在则运行；否则若 key 在 `ENV_SOURCES` 则 `printenv "$key"`；否则 `ERROR not_found`。
- 超时助手必须捕获非零退出而不中止：
  ```sh
  run_with_timeout() {
      limit=$1; shift
      "$@" &
      pid=$!
      ( sleep "$limit"; kill "$pid" 2>/dev/null; touch "$WATCHDOG_FIRED" ) &
      watchdog=$!
      set +e
      wait "$pid"
      rc=$?
      set -e
      kill "$watchdog" 2>/dev/null
      if [ -f "$WATCHDOG_FIRED" ]; then return 124; fi
      return "$rc"
  }
  ```
- 退出码映射按设计文档 §9.3。
- 结果写临时文件，`curl --data-binary @file`；失败重试 2 次。
- `check` 发送 `CHECK`，不执行来源。

- [ ] **Step 4: 添加 Rust 测试入口**

```rust
#[test]
fn shell_client_scenarios_pass() {
    let status = std::process::Command::new("sh")
        .arg("client/test/run.sh")
        .status()
        .unwrap();
    assert!(status.success());
}
```

- [ ] **Step 5: 运行测试**

Run: `sh client/test/run.sh`
Run: `cargo test --test client_script -v`
Expected: PASS。

- [ ] **Step 6: 提交**

```bash
git add client tests/client_script.rs
git commit -m "feat: add collect client shell script"
```

---

### Task 11: 前端采集客户端页与路由

**Files:**
- Create: `src/assets/collect.js`
- Modify: `src/assets/index.html:96-104`、`:529`、`src/assets/style.css`、`src/assets.rs`、`src/api.rs`、`src/assets/app.js:10`、`:318-360`
- Create: `tests/collect_assets.rs`

**Interfaces:**
- Consumes: Task 8 管理 API。
- Produces:
  - `window.CollectUI = { mountClients(root), mountBatches(root), mountBatchDetail(root, id) }`
  - `assets::COLLECT_JS`、路由 `/static/collect.js`
  - `app.js` 路由支持 `#/collect-clients`、`#/collect-batches`、`#/collect-batches/{id}`

- [ ] **Step 1: 写资源测试**

```rust
#[test]
fn index_has_collect_nav_and_script() {
    assert!(assets::INDEX_HTML.contains("data-view=\"collect-clients\""));
    assert!(assets::INDEX_HTML.contains("data-view=\"collect-batches\""));
    assert!(assets::INDEX_HTML.contains("/static/collect.js"));
}
#[test]
fn collect_js_has_mount_functions() {
    assert!(assets::COLLECT_JS.contains("mountClients"));
    assert!(assets::COLLECT_JS.contains("mountBatches"));
    assert!(assets::COLLECT_JS.contains("mountBatchDetail"));
}
#[test]
fn collect_js_is_served() { /* GET /static/collect.js -> 200 */ }
```

- [ ] **Step 2: 运行测试，确认失败**

Run: `cargo test --test collect_assets -v`
Expected: FAIL。

- [ ] **Step 3: 实现**

- `index.html` 增加两个导航项和视图容器。
- `app.js`：
  - `VIEWS` 增加 `collect-clients`、`collect-batches`。
  - `routeFromHash` 正则改为 `^#\/([a-z0-9-]+)(?:\/(\d+))?`。
  - `loadView` 增加分支：`collect-clients` -> `CollectUI.mountClients`；`collect-batches` 有 id -> `mountBatchDetail(root, id)`，无 id -> `mountBatches`。
- `collect.js` 用原生 `fetch`，读取管理员令牌；所有外部文本用 `textContent`。
- 客户端列表、新增（令牌一次）、详情、来源编辑、轮换/吊销。
- `assets.rs` 增加 `COLLECT_JS`；`api.rs` 增加 `/static/collect.js` 路由。

- [ ] **Step 4: 运行测试**

Run: `cargo test --test collect_assets -v`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add src/assets/collect.js src/assets/index.html src/assets/style.css src/assets/app.js src/assets.rs src/api.rs tests/collect_assets.rs
git commit -m "feat: add collect clients UI and routing"
```

---

### Task 12: 前端批次页、详情与推送

**Files:**
- Modify: `src/assets/collect.js`、`src/assets/index.html`、`src/assets/style.css`、`tests/collect_assets.rs`

**Interfaces:**
- Consumes: Task 9 管理 API、Task 11 路由。
- Produces: `CollectUI.mountBatches(root)`、`CollectUI.mountBatchDetail(root, id)`。

- [ ] **Step 1: 写资源测试**

```rust
#[test]
fn collect_js_has_batch_flow() {
    assert!(assets::COLLECT_JS.contains("mountBatches"));
    assert!(assets::COLLECT_JS.contains("mountBatchDetail"));
    assert!(assets::COLLECT_JS.contains("confirm_partial"));
}
```

- [ ] **Step 2: 运行测试，确认失败**

Run: `cargo test --test collect_assets -v`
Expected: FAIL。

- [ ] **Step 3: 实现批次页**

- 创建批次：客户端多选、可选来源、备注；`POST /api/admin/collect/batches`；创建后刷新。
- 列表：状态、客户端计数、时间、推送记录链接。
- 详情：每客户端一行、每来源一行；显示 Key 指纹和错误码，不显示完整 Key。
- 重试：`POST /retry`。
- 推送：`POST /push`；`partial` 时要求勾选确认，提交 `confirm_partial: true`。
- 详情每 3 秒刷新；离开页面清除定时器。

- [ ] **Step 4: 运行测试**

Run: `cargo test --test collect_assets -v`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add src/assets/collect.js src/assets/index.html src/assets/style.css tests/collect_assets.rs
git commit -m "feat: add collect batches UI"
```

---

### Task 13: 端到端验收、安全测试与文档

**Files:**
- Create: `tests/common/mod.rs`、`tests/collect_flow.rs`、`docs/adr/0012-client-pull-collection.md`
- Modify: `Cargo.toml`、`src/lib.rs`、`README.md`、`docs/usage.md`、`client/README.md`

**Interfaces:**
- Consumes: 全部前序任务。
- Produces: 验收测试、共享 mock、运维文档。

- [ ] **Step 1: 让 mock 可用于集成测试**

`src/test_support.rs` 目前是 `#[cfg(test)]`。选择 feature 方案：

```toml
[features]
test-support = []
```

```rust
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
```

`collect_flow` 测试目标加：

```toml
[[test]]
name = "collect_flow"
required-features = ["test-support"]
```

集成测试用 `cargo test --features test-support`。不要复制第二份 MockNewApi。

- [ ] **Step 2: 写端到端测试**

```rust
#[tokio::test]
async fn manual_batch_collects_and_pushes() {
    // 1. AppState + MockNewApi；collect_enabled=true。
    // 2. 创建客户端，保存 token。
    // 3. poll SOURCES claude -> IDLE；管理台启用来源并设置 models。
    // 4. POST 批次 -> 200；poll POLL 5000 -> COLLECT。
    // 5. POST /send -> OK；断言 api_keys active。
    // 6. 批次详情 -> success；push preview 有匹配渠道。
    // 7. POST /push -> 200；MockNewApi 收到 PUT。
    // 8. 现有 POST /api/v1/keys 仍返回 200。
}
```

- [ ] **Step 3: 补安全与恢复测试**

在 `tests/collect_flow.rs` 或独立测试中覆盖：

- 错误令牌 401、吊销令牌 401、disabled 客户端 403。
- 上报其他客户端任务的来源被拒绝。
- 未启用来源不被请求。
- poll body > 8 KiB -> 413；result body > 128 KiB -> 413。
- 审计 `collect_events.detail` 不含 Key。
- `CHECK` 不领取任务。
- 服务端重启后 `delivered` 任务变 failed/server_restart，批次重新计算。
- V4 迁移失败回滚（`store.rs` 单元测试）。

- [ ] **Step 4: 写文档**

- `README.md` 增加“主动采集”和快速开始。
- `docs/usage.md` 增加主动采集章节：B30 参数、cron/launchd/systemd、代理读超时、`sources.d` 契约、故障排查。
- `client/README.md` 写安装、配置、来源脚本、退出码、锁和权限。
- `docs/adr/0012-client-pull-collection.md` 记录传输方向、B30、行文本协议、来源本地化、模型服务端权威、批次推送选项 A。

- [ ] **Step 5: 全量验证**

Run: `cargo fmt --check`
Run: `cargo clippy --all-targets --features test-support -- -D warnings`
Run: `cargo test --features test-support`
Run: `sh client/test/run.sh`
Expected: 全部通过。

- [ ] **Step 6: 提交**

```bash
git add Cargo.toml src/lib.rs tests README.md docs/usage.md docs/adr/0012-client-pull-collection.md client/README.md
git commit -m "docs: document active key collection"
```

---

## Self-Review

**Spec coverage:** 设计文档 §1-§18 的目标、约束、协议、表、批次、推送、安全、时序、迁移、测试都有对应任务。§19 的决策已写入 Global Constraints。

**Step scan:** 每个任务先写失败测试，再实现，再运行通过，再提交。测试步骤给了测试名和关键断言；实现步骤只给签名、文件和语义。

**Type consistency:** `CollectClient` 不包含 `token_hash`；`CollectClientAuth` 只在认证路径使用。`CollectSettings`、`CollectSourcePatch`、`RequestedSource`、`DeliverableJob`、`BatchCreation` 在任务间使用相同名称和字段。`expire_jobs` 和 `recover_orphans` 都接收 `&CollectSettings`。

**Review Focus:** 五个高风险输入都有测试：锁/残留（Task 10）、代理超时（Task 6）、控制字符（Task 4/7）、cron 重叠（Task 10）、部分批次推送门禁（Task 9）。

**Plan review fixes applied:** 管理路由相对路径并在 `require_admin` 之前合并；返回 `Router<AppState>`；长轮询先占等待者再查任务；agent body 用 128 KiB 上限而非 disable；过期只在 `deadline + grace`；缺项不覆盖 `unavailable`；`last_seen` 处理 NULL；来源字符集和限速；前端路由正则和详情路由；`test_support` feature；shell 超时与 curl HTTP 码；测试命令改为 `--lib` / `--test`。

**Proportion:** 计划给出接口、测试和步骤，不复制实现。若实现时发现某任务过大，按“可独立拒绝”的边界拆分。
