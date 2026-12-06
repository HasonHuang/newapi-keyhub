# 主动 Key 采集（客户端长轮询批次）设计

- 状态：待确认
- 日期：2026-12-01
- 适用版本：0.3.0 之后
- 方案：B30，一次 cron 运行只发一次长轮询，服务端最多持有 25 秒

> 本文档是构建契约。前文与第 18 节冲突时，以第 18 节为准。

## 1. 背景与目标

### 1.1 背景

NewAPI KeyHub 当前只有推送式上报。客户端调用 `POST /api/v1/keys`，服务端保存最新 Key，再按规则推送到 NewAPI 渠道。

实际运维中会出现异常情况：多个客户端的 Key 突然批量更新。管理员需要人工触发采集，尽快拿到最新 Key，再推送到 NewAPI。现有 push 模式要求客户端主动上报，管理员无法从服务端发起一次采集。

### 1.2 硬约束

1. KeyHub 不能主动连接客户端。服务端不能向客户端发起请求。
2. 客户端不能安装常驻服务。只能运行 `npx` 包或 shell 脚本，由客户端自己的 cron / launchd / systemd timer 触发。
3. 客户端无法感知自己的 Key 是否被更新。不能依赖客户端自推送。
4. 客户端有 `curl` 和 `npx`。不保证有 `jq`、`sqlite3` 或 Node 以外的运行时。
5. 服务端仍是单一 Rust 二进制、axum、rusqlite、SQLite。
6. 现有推送 API、上报 API、规则、渠道授权、调度都不能破坏。

### 1.3 目标

1. 管理员登记客户端，每个客户端有独立令牌。
2. 管理员可以一次选择多个客户端，人工触发“立即采集”。
3. 客户端按 B30 长轮询取任务。空闲客户端约 5 秒内拿到任务。
4. 客户端只负责执行本地采集脚本并上报。默认来源是环境变量，复杂来源由本地脚本负责。
5. 采集结果进入现有 ingest 语义：同一 `source` 只保留一个 `active` Key。
6. 批次可查看每个客户端、每个来源的结果。
7. 采集完成后，管理员可以把最新 Key 推送到 NewAPI。推送复用现有规则、渠道授权和预览。
8. 全流程可审计：操作人、批次、客户端、来源、结果、推送记录。

### 1.4 成功标准

- 管理员点击“立即采集”后，空闲客户端在 5 秒左右开始采集。
- 采集失败的客户端和来源在批次页可见，可单独重试。
- 推送不绕过渠道授权和预览。
- 现有 push 客户端和 API 完全不受影响。

## 2. 非目标

- 不在客户端安装常驻服务。
- 不做服务端到客户端的请求、WebSocket 推送或 SSE。
- 不做客户端 Key 变化监听。
- 不内置 SQLite、cc-switch 或具体文件格式解析器。
- 不做多用户、角色或细粒度 RBAC。
- 不做 Windows 专用客户端（可后续用 npx 支持）。
- 不做远程下发命令、路径或参数。
- 不做采集后无条件自动推送。

## 3. 反目标

以下情况即使功能“能跑”也算失败：

- 推送绕过渠道授权或覆盖预览。
- 批次部分成功时静默推送旧 Key。
- 审计表保存完整 Key 或令牌。
- 服务端可以指定客户端的采集命令或文件路径。
- 为主动采集修改现有 `api_keys` 的失效语义。
- 让现有 push 客户端需要改代码。

## 4. 约束与假设

| 项目 | 约束或假设 |
| --- | --- |
| 服务端 | Rust 2024、axum、tokio、rusqlite、单二进制 |
| 数据库 | SQLite，当前 `SCHEMA_VERSION = 3` |
| 客户端 | POSIX `sh` + `curl`；`npx` 可选 |
| 客户端调度 | cron、launchd 或 systemd timer；建议 30 秒 |
| 反向代理 | 长轮询需要读超时至少 35 秒 |
| 管理员 | 单管理员，管理员令牌即最高权限 |
| 并发 | 每个客户端同时只运行一个采集任务 |
| 采集来源 | 客户端本地 `sources.d/<source_key>.sh`，默认 `env` |
| 来源命名 | 服务端强制 `<client_slug>/<source_key>` |
| 模型 | 服务端 `collect_sources.models` 是权威值；客户端上报只作提示 |

## 5. 方案选择

### 5.1 传输方向

| 方案 | 做法 | 结论 |
| --- | --- | --- |
| 服务端直连拉取 | 服务端 HTTP 轮询客户端导出端点 | 淘汰。违反硬约束 1，且要求客户端监听端口 |
| 客户端反向长轮询 | 客户端向服务端 poll，服务端在响应里下发任务 | 采用 |

### 5.2 客户端运行时

| 方案 | 优点 | 缺点 | 结论 |
| --- | --- | --- | --- |
| npx 包 | JSON 和 HTTP 处理方便，跨平台 | 需要 Node，启动开销，供应链，包发布 | 二期可选 |
| POSIX shell + curl | 零额外运行时，易审计，符合现状 | JSON 解析弱，复杂来源需本地脚本 | 采用 |
| 两者并存 | 覆盖广 | 两份实现，容易分叉 | 只做 shell；npx 只做薄封装 |

选择 shell 的原因：采集源差异大，最终都要落到本地命令。shell 只负责协议和调度，采集交给 `sources.d`。这样客户端不依赖 SQLite、jq 或 Node。

### 5.3 延迟方案

| 方案 | 取任务延迟 | 客户端 | 服务端 | 常驻 | 结论 |
| --- | --- | --- | --- | --- | --- |
| A60 短轮询 | ≤60 秒 | 一次 curl | 最低 | 否 | 不采用，异常响应太慢 |
| A30 短轮询 | ≤30 秒 | 一次 curl | 最低 | 否 | 备用 |
| B30 单次长轮询 | ≤5 秒 | 一次 curl，最长 35 秒 | 中：等待者 | 否（cron） | **采用** |
| B-loop 有界循环 | ≈0–5 秒 | 循环 + 锁 | 中 | 否，高占空比 | 不需要 |
| C 无限循环 | ≈0 | 循环 | 中 | 是 | 违反约束 |
| D 客户端自推送 | 即时 | — | — | 否 | 不可行，客户端感知不到变化 |

B30 的请求率与 A30 相同：每 30 秒一次。区别只是服务端把请求持有 25 秒。因此 B30 不增加轮询次数，只增加服务端挂起请求数。

### 5.4 协议格式

| 方案 | 优点 | 缺点 | 结论 |
| --- | --- | --- | --- |
| JSON | 标准，易扩展 | shell 需要 jq 或 Node | 不采用 |
| 行文本 | 零依赖，shell 直接 `read` | 非标准，字段扩展需要约定 | 采用 |
| NDJSON | 每行可独立解析 | shell 仍需 JSON 解析 | 不采用 |

管理 API 仍然使用 JSON。只有 agent 协议使用行文本。

### 5.5 来源抽象

| 方案 | 优点 | 缺点 | 结论 |
| --- | --- | --- | --- |
| 内置 env/file/SQLite 解析器 | 开箱即用 | 依赖多，永远追不上客户端差异 | 淘汰 |
| 本地脚本 `sources.d` | 零依赖，任意来源 | 需要客户端维护脚本 | 采用 |
| 服务端下发命令 | 集中管理 | 服务端被攻破就等于客户端 RCE | 拒绝 |

默认来源是 `env`：如果 source key 在 `ENV_SOURCES` 白名单中且没有脚本，客户端执行 `printenv`。

### 5.6 批次与推送

- 人工采集天然是批量操作，因此引入 `collect_batches`。
- 推送复用现有推送流程，不新增写入路径。
- 默认不自动推送。批次成功后，管理员在预览页确认再推送。
- 批次部分成功时，仍然推送当前全部 active Key，但必须显式确认。

## 6. 架构

```text
管理员
  │ HTTPS + 管理员令牌
  v
keyhub 服务端（单二进制）
  ├─ /api/admin/collect/*        客户端、来源、批次、推送
  ├─ /api/agent/v1/events        客户端 poll（长轮询）
  ├─ /api/agent/v1/send          客户端提交结果
  ├─ collect::hub                每客户端等待者
  ├─ collect::runner             任务状态机、重投、过期
  ├─ collect::ingest             validate_ingest -> Db::ingest_key
  └─ 现有 push 流程              规则 -> 渠道授权 -> NewAPI
        ^
        │ 客户端发起，只有这个方向
        │
客户端主机（cron / launchd / systemd timer，每 30 秒）
  └─ keyhub-collect.sh
       ├─ 加锁
       ├─ POST /api/agent/v1/events  {PROTOCOL 1, POLL 25000, ...}
       ├─ 收到 COLLECT -> 执行 sources.d/<source_key>.sh
       ├─ POST /api/agent/v1/send    {RESULT ...}
       └─ 退出
```

### 6.1 服务端模块

| 模块 | 职责 |
| --- | --- |
| `collect::api` | 管理 API 和 agent API |
| `collect::protocol` | 行文本解析和序列化 |
| `collect::auth` | 客户端令牌哈希、验证、吊销 |
| `collect::hub` | 每客户端等待者、唤醒、超时 |
| `collect::runner` | 创建任务、投递、重投、过期、状态机 |
| `collect::batch` | 批次创建、状态汇总、重试 |
| `collect::ingest` | 来源归属检查、模型策略、调用现有 ingest |
| `collect::store` | 新表读写 |
| `collect::redact` | 日志和审计脱敏 |

### 6.2 客户端脚本

| 文件 | 作用 |
| --- | --- |
| `keyhub-collect.sh` | 取任务、执行来源、上报结果 |
| `agent.env` | URL、令牌文件、超时、白名单 |
| `sources.d/<source_key>.sh` | 客户端本地采集脚本 |
| `agent.token` | 客户端令牌，权限 `0600` |

## 7. 数据模型（V4）

### 7.1 迁移

`SCHEMA_VERSION` 从 3 升到 4。V4 只新增表，不修改现有表。

```sql
CREATE TABLE collect_clients (
    id                 INTEGER PRIMARY KEY AUTOINCREMENT,
    slug               TEXT    NOT NULL UNIQUE,
    name               TEXT    NOT NULL UNIQUE,
    token_hash         TEXT    NOT NULL,
    status             TEXT    NOT NULL DEFAULT 'active'
                               CHECK (status IN ('active','disabled','revoked')),
    agent_version      TEXT,
    poll_interval_secs INTEGER NOT NULL DEFAULT 30,
    last_seen_ms       INTEGER,
    last_success_ms    INTEGER,
    last_error_code    TEXT,
    last_error         TEXT,
    created_at_ms      INTEGER NOT NULL,
    updated_at_ms      INTEGER NOT NULL,
    revoked_at_ms      INTEGER
);
CREATE INDEX ix_collect_clients_status_seen
    ON collect_clients(status, last_seen_ms DESC);

CREATE TABLE collect_sources (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    client_id       INTEGER NOT NULL REFERENCES collect_clients(id) ON DELETE CASCADE,
    source_key      TEXT    NOT NULL,
    kind            TEXT    NOT NULL DEFAULT 'unknown',
    ingest_source   TEXT    NOT NULL,
    models          TEXT,              -- 服务端权威模型策略，JSON 数组
    reported_models TEXT,              -- 客户端最近一次上报，仅用于提示
    enabled         INTEGER NOT NULL DEFAULT 0,
    available       INTEGER NOT NULL DEFAULT 1,
    last_seen_ms    INTEGER,
    created_at_ms   INTEGER NOT NULL,
    updated_at_ms   INTEGER NOT NULL,
    UNIQUE (client_id, source_key),
    UNIQUE (ingest_source)
);
CREATE INDEX ix_collect_sources_client
    ON collect_sources(client_id, enabled);

CREATE TABLE collect_batches (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    label           TEXT,
    trigger         TEXT    NOT NULL DEFAULT 'manual'
                            CHECK (trigger IN ('manual','retry','schedule')),
    status          TEXT    NOT NULL DEFAULT 'queued'
                            CHECK (status IN ('queued','running','success',
                                              'partial','failed','canceled','expired')),
    parent_batch_id INTEGER REFERENCES collect_batches(id) ON DELETE SET NULL,
    requested_by    TEXT,
    clients_total   INTEGER NOT NULL DEFAULT 0,
    clients_ok      INTEGER NOT NULL DEFAULT 0,
    clients_failed  INTEGER NOT NULL DEFAULT 0,
    clients_skipped INTEGER NOT NULL DEFAULT 0,
    created_at_ms   INTEGER NOT NULL,
    started_at_ms   INTEGER,
    finished_at_ms  INTEGER,
    push_run_id     INTEGER REFERENCES push_runs(id) ON DELETE SET NULL,
    note            TEXT
);
CREATE INDEX ix_collect_batches_status_created
    ON collect_batches(status, created_at_ms DESC);

CREATE TABLE collect_jobs (
    id                 INTEGER PRIMARY KEY AUTOINCREMENT,
    job_uid            TEXT    NOT NULL UNIQUE,
    batch_id           INTEGER REFERENCES collect_batches(id) ON DELETE CASCADE,
    client_id          INTEGER NOT NULL REFERENCES collect_clients(id) ON DELETE CASCADE,
    trigger            TEXT    NOT NULL DEFAULT 'manual'
                               CHECK (trigger IN ('manual','retry','schedule')),
    status             TEXT    NOT NULL DEFAULT 'queued'
                               CHECK (status IN ('queued','delivered','succeeded',
                                                 'partial','failed','expired','canceled')),
    requested_sources  TEXT    NOT NULL DEFAULT '[]',
                               -- JSON 数组；元素含 source_key/ingest_source/models/timeout_ms
    attempt            INTEGER NOT NULL DEFAULT 1,
    created_at_ms      INTEGER NOT NULL,
    delivered_at_ms    INTEGER,
    deadline_at_ms     INTEGER NOT NULL,
    finished_at_ms     INTEGER,
    error_code         TEXT,
    error              TEXT
);
CREATE INDEX ix_collect_jobs_client_status
    ON collect_jobs(client_id, status, created_at_ms DESC);
CREATE INDEX ix_collect_jobs_status_deadline
    ON collect_jobs(status, deadline_at_ms);
CREATE INDEX ix_collect_jobs_batch
    ON collect_jobs(batch_id);
CREATE UNIQUE INDEX ux_collect_jobs_active_client
    ON collect_jobs(client_id)
    WHERE status IN ('queued','delivered');

CREATE TABLE collect_job_items (
    id                   INTEGER PRIMARY KEY AUTOINCREMENT,
    job_id               INTEGER NOT NULL REFERENCES collect_jobs(id) ON DELETE CASCADE,
    source_key           TEXT    NOT NULL,
    ingest_source        TEXT,
    status               TEXT    NOT NULL
                                 CHECK (status IN ('success','failed','skipped')),
    key_fingerprint      TEXT,
    api_key_id           INTEGER REFERENCES api_keys(id) ON DELETE SET NULL,
    replaced_api_key_id  INTEGER REFERENCES api_keys(id) ON DELETE SET NULL,
    models               TEXT,
    error_code           TEXT,
    error                TEXT,
    duration_ms          INTEGER,
    created_at_ms        INTEGER NOT NULL,
    UNIQUE (job_id, source_key)
);
CREATE INDEX ix_collect_job_items_job
    ON collect_job_items(job_id, status);

CREATE TABLE collect_events (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    at_ms      INTEGER NOT NULL,
    actor      TEXT    NOT NULL,
    kind       TEXT    NOT NULL,
    severity   TEXT    NOT NULL DEFAULT 'info'
                       CHECK (severity IN ('info','warning','error')),
    client_id  INTEGER REFERENCES collect_clients(id) ON DELETE SET NULL,
    batch_id   INTEGER REFERENCES collect_batches(id) ON DELETE SET NULL,
    job_id     INTEGER REFERENCES collect_jobs(id) ON DELETE SET NULL,
    detail     TEXT    NOT NULL DEFAULT ''
);
CREATE INDEX ix_collect_events_time
    ON collect_events(at_ms DESC);
CREATE INDEX ix_collect_events_client
    ON collect_events(client_id, at_ms DESC);

CREATE TABLE collect_schedules (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    client_id      INTEGER NOT NULL REFERENCES collect_clients(id) ON DELETE CASCADE,
    expression     TEXT    NOT NULL,
    enabled        INTEGER NOT NULL DEFAULT 1,
    last_run_ms    INTEGER,
    created_at_ms  INTEGER NOT NULL,
    updated_at_ms  INTEGER NOT NULL,
    UNIQUE (client_id, expression)
);
```

### 7.2 来源生命周期

1. 首次 poll 时，服务端为 `SOURCES` 中每个 key 创建 `collect_sources` 行：
   - `enabled = 0`
   - `available = 1`
   - `kind = unknown`
   - `ingest_source` 默认为 `<slug>/<source_key>`
   - `models` 为空
   - `reported_models` 为空
2. 管理员在 UI 中设置 `ingest_source`、`models`，并启用来源。
3. 后续 poll 中出现的来源：`available = 1`，更新 `last_seen_ms`。
4. 后续 poll 中缺失的来源：`available = 0`。不删除行。
5. `SOURCES` 字段缺失：不更新可用性，视为客户端未上报。
6. `SOURCES` 字段存在但为空：所有来源标记 `available = 0`。
7. 任务只请求满足以下条件的来源：
   - `enabled = 1`
   - `available = 1`
   - `ingest_source` 以 `<slug>/` 开头
   - `models` 非空
8. 投递任务时，服务端用本次 poll 的 `SOURCES` 再过滤一次。当前未上报的来源不投递，写入 `collect_job_items` 状态 `skipped`，错误码 `unavailable`。
9. 如果过滤后没有可执行来源，任务标记 `failed`，错误码 `no_available_sources`。

### 7.3 来源命名

- 每个客户端有 `slug`，例如 `cli_ab12`。
- `collect_sources.ingest_source` 必须以 `<slug>/` 开头。
- 例如 `cli_ab12/ANTHROPIC_AUTH_TOKEN`。
- 保存时在 Rust 中校验。`UNIQUE(ingest_source)` 再兜底。
- 不允许两个客户端共享同一个 `ingest_source`。否则一个客户端的 Key 会作废另一个客户端的 Key。
- 如果确实需要共享，属于后续显式设计，不在本版本。

### 7.4 与 `api_keys` 的关系

- 不修改 `api_keys` 表。
- `collect_job_items.api_key_id` 指向本次 ingest 产生的记录。
- `collect_job_items.replaced_api_key_id` 指向被作废的旧记录。
- 采集调用现有 `validate_ingest` 和 `Db::ingest_key`。
- 推送流程仍只读 `api_keys` 中的 `active` 记录。

### 7.5 模型策略

1. `collect_sources.models` 是权威值。结果 ingest 只使用它。
2. `collect_sources.reported_models` 保存客户端最近一次 `MODELS` 上报，只用于 UI 提示和差异告警。
3. 首次上报时，如果 `models` 为空，服务端可以把 `reported_models` 作为建议值显示给管理员，但不自动启用来源。
4. 来源启用前必须设置至少一个模型。UI 阻止保存空模型。
5. 任务创建时如果 `models` 仍为空，该来源不进入任务；如果所有来源都不满足，客户端记为 `skipped`，错误码 `missing_models`。
6. 客户端 `MODELS` 不能覆盖服务端 `models`。如果两者不同，写 `collect_events` 警告，不改变 ingest。
7. 任务在创建时把 `models` 快照写入 `requested_sources`。结果使用快照，不读取最新配置。这样任务执行期间修改模型不会改变本次路由。

### 7.6 设置项

| 键 | 默认值 | 说明 |
| --- | --- | --- |
| `collect_enabled` | `false` | 关闭时 agent 端点返回 404 |
| `collect_poll_timeout_ms` | `25000` | 服务端长轮询持有上限 |
| `collect_source_timeout_ms` | `5000` | 单来源默认超时 |
| `collect_budget_ms` | `60000` | 单任务总采集预算 |
| `collect_max_sources_per_job` | `8` | 单任务来源上限 |
| `collect_job_deadline_secs` | `180` | 任务截止 |
| `collect_offline_after_secs` | `180` | 离线判定 |
| `collect_redeliver_after_secs` | `120` | 重投阈值 |
| `collect_result_grace_secs` | `60` | 迟到结果宽限 |
| `collect_retention_days` | `180` | 批次和任务保留 |

## 8. Agent 协议

### 8.1 认证

- 每个客户端一个令牌。32 字节随机值，十六进制字符串。
- 服务端只保存 SHA-256 哈希。
- 创建或轮换时明文只显示一次。
- 请求头：`Authorization: Bearer <token>`。
- 令牌不放 URL、查询参数或日志。
- 客户端令牌文件权限 `0600`。
- 吊销后，该令牌立即返回 401。

### 8.2 轮询与检查

请求：

```http
POST /api/agent/v1/events
Authorization: Bearer <token>
Content-Type: text/plain
```

```text
PROTOCOL 1
POLL 25000
AGENT_VERSION 0.1.0
SOURCES claude-main codex-main
END
```

字段：

| 字段 | 必填 | 说明 |
| --- | --- | --- |
| `PROTOCOL` | 是 | 当前为 1 |
| `POLL` | 是 | 服务端最多持有的毫秒数。0 表示立即返回 |
| `AGENT_VERSION` | 否 | 客户端版本，用于展示和兼容 |
| `SOURCES` | 否 | 客户端当前可采集的来源 key，空格分隔 |

检查请求使用 `CHECK` 替代 `POLL`：

```text
PROTOCOL 1
CHECK
AGENT_VERSION 0.1.0
SOURCES claude-main codex-main
END
```

`CHECK` 只验证令牌、更新来源镜像、返回客户端状态。它不领取任务，不改变任务状态。

服务端处理 `POLL`：

1. 验证令牌，找到客户端。
2. 检查客户端状态。`disabled` 返回 403，`revoked` 返回 401。
3. 更新 `last_seen_ms`。同一客户端 5 秒内只写一次。
4. 按第 7.2 节更新来源镜像。
5. 检查是否有 `queued` 任务，或有可重投的 `delivered` 任务。
6. 有任务：
   - 用本次 `SOURCES` 过滤任务的 `requested_sources`。
   - 当前未上报的来源写入 `collect_job_items`，状态 `skipped`，错误码 `unavailable`。
   - 该 `unavailable` 项不是最终结果。任务重投后，来源变为可用时，新的 `ITEM` 会替换它。
   - 如果过滤后没有来源，任务标记 `failed`，错误码 `no_available_sources`，继续检查下一个任务。
   - 否则标记 `delivered`，返回 `COLLECT`。
7. 无任务：注册等待者，最多等待 `min(POLL, collect_poll_timeout_ms)`。
8. 等待期间有任务创建：立即返回 `COLLECT`。
9. 超时：返回 `IDLE`，不是 204 或 504。

同一客户端同时只允许一个等待者。第二个并发 poll 返回 `ERROR already_polling`。

响应，有任务：

```text
PROTOCOL 1
COLLECT 12 job_01J8Z3M9 54321 1795888015601
SOURCE claude-main 5000
SOURCE codex-main 5000
END
```

字段：

| 字段 | 说明 |
| --- | --- |
| 第一个数字 | `batch_id` |
| `job_01J8Z3M9` | `job_uid` |
| `54321` | `budget_ms`，本次采集总预算，客户端用它控制总耗时 |
| `1795888015601` | `deadline_ms`，服务端绝对截止时间，仅展示 |
| `SOURCE` | 每个来源一行，第二个值是单来源超时毫秒 |

响应，无任务：

```text
PROTOCOL 1
IDLE
END
```

响应，检查成功：

```text
PROTOCOL 1
OK cli_ab12 active
SOURCE claude-main available
SOURCE codex-main missing
END
```

响应，错误：

```text
PROTOCOL 1
ERROR <code>
END
```

错误码：`bad_request`、`unauthorized`、`disabled`、`protocol_unsupported`、`already_polling`、`internal`。

### 8.3 提交结果

请求：

```http
POST /api/agent/v1/send
Authorization: Bearer <token>
Content-Type: text/plain
```

```text
PROTOCOL 1
RESULT job_01J8Z3M9
ITEM claude-main OK
KEY	sk-ant-...
MODELS	claude-sonnet-4-5
ITEM codex-main ERROR not_found
END
```

规则：

- 任务在创建时保存 `requested_sources` 快照：每个元素包含 `source_key`、`ingest_source`、`models`、`timeout_ms`。
- `ITEM` 必须覆盖快照中的每个来源。
- 缺少的 `ITEM` 由服务端补写为 `skipped`，错误码 `missing_item`。
- 出现快照外的来源，整份结果拒绝，返回 `ERROR unexpected_source`。
- `ITEM` 后面的状态为 `OK` 或 `ERROR <code>`。
- `OK` 后必须跟一行 `KEY`，用制表符分隔 Key。
- `MODELS` 可选，但服务端不使用它做路由。它只写入 `reported_models` 并用于差异告警。
- 一个来源只能有一个 `KEY`。出现第二个返回 `multiple_keys`。
- Key 不能包含制表符、换行或控制字符。现有校验继续生效。
- 错误码：`not_found`、`permission_denied`、`timeout`、`too_large`、`bad_format`、`command_failed`、`unavailable`、`multiple_keys`、`missing_item`、`internal`。
- 错误消息不上报，只在客户端本地日志出现。服务端只记录错误码。

响应：

```text
PROTOCOL 1
OK
END
```

或：

```text
PROTOCOL 1
ERROR <code>
END
```

服务端按顺序检查：

1. 请求体不超过 128 KiB。
2. 令牌有效。
3. 任务存在，属于该客户端。
4. 任务状态是 `delivered`。
5. 当前时间不超过 `deadline + grace`。
6. 每个 `ITEM` 的 `source_key` 在任务快照中。
7. 每个来源只出现一次。
8. Key 和模型通过现有校验。
9. 用快照中的 `ingest_source` 和 `models` 调用 `Db::ingest_key`。
10. 写 `collect_job_items` 和 `collect_events`。

任一步失败，不写入 Key。失败原因写入任务项和事件。

### 8.4 任务状态机

```text
queued --poll 取走--> delivered
delivered --全部来源成功--> succeeded
delivered --部分来源成功--> partial
delivered --全部失败--> failed
queued/delivered --管理员取消--> canceled
queued/delivered --超过 deadline + grace--> expired
```

规则：

- `deadline` 到 `deadline + grace` 之间，任务保持 `delivered`，迟到结果仍可接受。管理台显示“已超时，等待迟到结果”。
- 超过 `deadline + grace` 后，后台扫描器把任务置为 `expired`。
- 重投只发生在 `deadline` 之前。超过 `deadline` 不再重投，只等待迟到结果。
- 已投递但超过 `collect_redeliver_after_secs` 且未到截止时间，可在下次 poll 重投。重投时 `attempt` 加 1。
- 结果提交按 `(job_id, source_key)` 唯一，重复提交不重复 ingest。
- 迟到结果在 `deadline + grace` 内接受，之后返回 `ERROR job_expired`。

### 8.5 批次状态机

```text
queued --第一个任务投递--> running
running --全部任务成功且没有跳过客户端--> success
running --部分成功，或存在跳过客户端--> partial
running --全部任务失败/过期--> failed
queued/running --管理员取消--> canceled
```

规则：

- disabled、revoked、没有启用来源、没有可用来源、已有活动任务的客户端，在创建批次时记为 `clients_skipped`，不创建任务。
- 如果没有任何任务创建成功，批次状态为 `failed`，错误码 `no_eligible_clients`。
- 只要有跳过客户端，即使其余任务全部成功，批次状态也是 `partial`。
- 批次状态在每次任务进入终态后重新计算。

### 8.6 协议版本

- 请求和响应都带 `PROTOCOL 1`。
- 版本不匹配返回 `ERROR protocol_unsupported`，HTTP 426。
- 同版本内只做字段追加，不改变已有字段含义。

### 8.7 限制

| 项目 | 限制 |
| --- | --- |
| poll 请求体 | 8 KiB |
| poll 响应体 | 64 KiB |
| 结果请求体 | 128 KiB |
| 单任务来源数 | 8 |
| 单来源输出 | 4 KiB |
| 单 Key 长度 | 4096 字符，沿用现有校验 |
| 单 Key 模型数 | 32，沿用现有校验 |
| 每客户端轮询 | 20 次/分钟 |
| 每客户端未完成任务 | 1 |
| 管理员批次创建 | 10 次/分钟 |

## 9. 客户端脚本

### 9.1 配置

```sh
# /etc/keyhub/agent.env
KEYHUB_URL=https://keyhub.example.com
KEYHUB_TOKEN_FILE=/etc/keyhub/agent.token
POLL_TIMEOUT_MS=25000
HTTP_TIMEOUT_SECS=35
SOURCE_TIMEOUT_SECS=5
MAX_SOURCES_PER_JOB=8
LOCK_DIR=${XDG_RUNTIME_DIR:-/tmp}/keyhub-agent-$(id -u).lock
SOURCES_DIR=/etc/keyhub/sources.d
ENV_SOURCES="ANTHROPIC_AUTH_TOKEN OPENAI_API_KEY"
```

- 普通用户运行时，锁目录默认放在 `XDG_RUNTIME_DIR` 或 `/tmp`，不要默认 `/run`。
- 作为 systemd 服务安装时，使用 `RuntimeDirectory=keyhub-agent`，并把 `LOCK_DIR` 设为 `/run/keyhub-agent/lock`。服务管理器负责创建和授权。

### 9.2 来源白名单

客户端只上报本地明确允许的来源：

1. `sources.d/<source_key>.sh` 存在且可执行；或
2. `source_key` 在 `ENV_SOURCES` 中。

其他来源不执行。服务端只能请求客户端上报过的来源。

### 9.3 来源脚本契约

- 文件名 `sources.d/<source_key>.sh`。
- 必须属于运行用户，权限 `0700`，组和其他用户不可写。
- 退出码 0 表示成功，非 0 表示失败。
- 标准输出第一行是 Key。
- 可选第二行是模型，逗号分隔。
- 不输出日志到标准输出。日志写标准错误，且不能包含 Key。
- 输出上限 4 KiB。
- 一个来源必须只输出一个 Key。多个候选时退出非 0。

错误码映射：

| 条件 | 错误码 |
| --- | --- |
| 退出 0，恰好一行非空输出 | `OK` |
| 退出 0，没有输出 | `not_found` |
| 退出 0，多于一行非空输出 | `multiple_keys` |
| 退出 1 | `command_failed` |
| 退出 2 | `bad_format` |
| 退出 124 | `timeout` |
| 退出 126 | `permission_denied` |
| 退出 127 | `not_found` |
| 输出超过 4 KiB | `too_large` |
| 脚本不存在 | `not_found` |
| 脚本不可执行 | `permission_denied` |
| 环境变量为空 | `not_found` |
| Key 含控制字符 | `bad_format` |
| 总预算耗尽，未执行 | `unavailable` |

示例：

```sh
#!/bin/sh
printenv ANTHROPIC_AUTH_TOKEN
```

复杂来源由客户端自己决定：

```sh
#!/bin/sh
jq -r '.OPENAI_API_KEY' "$HOME/.codex/auth.json"
```

`jq` 是客户端脚本的依赖，不是 agent 的依赖。

### 9.4 执行流程

```text
1. 加载 agent.env
2. mkdir 锁目录；失败则检查是否残留
3. 写 PID 文件，trap 清理
4. 上报允许的来源列表，发一次长轮询
5. 收到 IDLE -> 退出 0
6. 收到 COLLECT -> 按 budget_ms 和 SOURCE 列表执行
7. 每个来源加超时，捕获标准输出
8. 构造 RESULT 文本，POST /send
9. 发送失败重试 2 次，退避 1 秒、2 秒
10. 退出
```

锁残留处理：

1. 锁目录存在时，读取其中的 `pid` 文件。
2. 如果 PID 不存在或 `kill -0 <pid>` 失败，删除锁目录，重试一次。
3. 如果没有 `pid` 文件，且锁目录 mtime 超过 `RUN_BUDGET + 60 秒`，删除锁目录。
4. `trap` 覆盖 EXIT、INT、TERM。SIGKILL 和断电由上述残留检测处理。

### 9.5 超时

POSIX shell 没有标准 `timeout`。使用后台进程和看门狗：

```sh
run_with_timeout() {
    limit=$1
    shift
    "$@" &
    pid=$!
    ( sleep "$limit"; kill "$pid" 2>/dev/null ) &
    watchdog=$!
    wait "$pid"
    rc=$?
    kill "$watchdog" 2>/dev/null
    return "$rc"
}
```

如果系统有 `timeout` 或 `gtimeout`，优先使用。

### 9.6 检查命令

```sh
keyhub-collect.sh check
```

`check` 发送 `CHECK` 请求，打印：

- 客户端 slug 和状态
- 每个来源是否 available
- 令牌文件和来源脚本的本地检查结果

它不领取任务，不执行采集。退出码：0 成功，2 配置错误，3 认证失败，5 网络错误。

### 9.7 退出码

| 退出码 | 含义 |
| --- | --- |
| 0 | 成功，或无任务 |
| 2 | 配置错误 |
| 3 | 认证失败或客户端被吊销 |
| 4 | 部分来源失败 |
| 5 | 网络或服务端错误 |
| 6 | 已有实例在运行 |

### 9.8 调度示例

cron 最小粒度是 1 分钟。要 30 秒一次，使用两条：

```cron
* * * * * /usr/local/bin/keyhub-collect.sh
* * * * * sleep 30; /usr/local/bin/keyhub-collect.sh
```

更推荐 systemd timer：

```ini
# keyhub-collect.timer
[Timer]
OnBootSec=10s
OnUnitActiveSec=30s
AccuracySec=1s
```

launchd 使用 `StartInterval = 30`。

### 9.9 npx 可选形态

二期可以发布一个薄封装包：

```sh
npx --yes --prefer-offline keyhub-agent@0.1.0 run \
  --server "$KEYHUB_URL" \
  --token-file "$KEYHUB_TOKEN_FILE" \
  --config /etc/keyhub/agent.env
```

npx 包只复用同一协议和同一 `sources.d` 契约，不重写采集逻辑。

## 10. 管理台

### 10.1 导航

新增：

```text
概览 | API Keys | 推送规则 | 渠道授权 | 采集批次 | 采集客户端 | 调度 | 推送记录 | 设置
```

### 10.2 采集客户端页

列表列：

- 名称
- slug
- 状态（active / disabled / revoked）
- 在线状态（online / stale / offline）
- 最近 poll
- 轮询间隔
- 客户端版本
- 已启用来源数

操作：

- 新增客户端。创建后显示令牌一次。
- 轮换令牌。
- 禁用 / 启用。
- 吊销。
- 查看详情和来源。

### 10.3 客户端详情

显示：

- 来源列表：source_key、kind、available、enabled、ingest_source、models、reported_models。
- 每个来源的最近出现时间。
- 最近错误。
- 最近任务。

操作：

- 启用来源。启用前必须设置 `models`。
- 设置 `ingest_source`。默认 `<slug>/<source_key>`，可编辑但必须保留前缀。
- 设置模型列表。客户端上报的 `reported_models` 作为建议值显示，不自动覆盖。
- 查看连接状态。服务端不能主动测试客户端，因此不提供服务端“测试连接”按钮。页面提示：在客户端运行 `keyhub-collect.sh check`。

### 10.4 采集批次页

创建批次：

```text
选择客户端（多选）
可选：选择来源（默认全部启用且可用的来源）
批次备注
[立即采集]
```

列表列：

- 批次 ID
- 备注
- 状态
- 客户端总数 / 成功 / 失败 / 跳过
- 创建时间
- 完成时间
- 推送记录链接

### 10.5 批次详情

显示：

- 每个客户端一行：名称、状态、任务 ID、开始时间、完成时间、错误。
- 每个来源一行：source_key、状态、Key 指纹、错误码、耗时。
- 不显示完整 Key。完整 Key 在现有 Key 页查看。
- 失败客户端可“重试”。重试创建新批次，`parent_batch_id` 指向原批次。
- 批次成功后显示“推送 NewAPI”。

### 10.6 推送交接

采用“推送当前全部 active Key”。不按批次过滤。

- 推送前调用现有 `push_preview`，显示渠道、Key 数量、写入方式。
- 批次状态为 `success` 时，允许推送。
- 批次状态为 `partial` 时，必须提交 `confirm_partial=true`，并勾选确认。服务端强制检查，不能只靠 UI。
- 推送调用现有 `push::run`，触发类型为手动。
- 推送结果写入 `collect_batches.push_run_id`，并写审计事件。
- 不绕过渠道授权。未授权渠道仍然跳过。
- UI 明确提示：失败客户端的旧 Key 仍是 active，会继续参与本次推送。

原因：

- 复用现有推送路径，不修改 `push_preview`、`push::run` 或 `PlanSnapshot`。
- `replace` 使用当前全部 active Key，不会因为批次范围而误删其他 Key。
- `partial` 批次仍然需要管理员确认，避免静默推送不完整状态。

## 11. 与现有 push 的集成

- 采集只负责把 Key 写入 `api_keys`。
- 推送仍由规则、渠道授权、预览和现有 `push::run` 决定。
- 批次不直接写 NewAPI。
- 采用选项 A：批次推送使用当前全部 `active` Key。即使批次只覆盖部分客户端，推送的仍是当前最新已知状态。
- 如果批次部分成功，推送必须提交 `confirm_partial=true`。服务端在 API 层强制检查。
- 推送记录和批次通过 `push_run_id` 关联。

## 12. 时间参数

### 12.1 默认值

| 参数 | 值 | 说明 |
| --- | --- | --- |
| cron 间隔 `P` | 30 秒 | 客户端调度 |
| 服务端持有 `T_hold` | 25 秒 | 长轮询上限 |
| 客户端 curl 超时 | 35 秒 | 大于持有时间 |
| 单来源超时 `T_source` | 5 秒 | 服务端下发，客户端执行 |
| 总采集预算 `T_collect` | 60 秒 | 服务端下发 `budget_ms` |
| 上报超时 `T_send` | 15 秒 | 客户端 |
| 任务截止 `T_deadline` | 180 秒 | 服务端 |
| 迟到宽限 `T_grace` | 60 秒 | 服务端 |
| 任务过期 `T_expire` | 240 秒 | `T_deadline + T_grace` |
| 离线判定 `T_offline` | 180 秒 | 服务端 |
| 重投阈值 `T_redeliver` | 120 秒 | 服务端 |
| 陈旧提示 `T_stale` | 120 秒 | 管理台，任务进行中除外 |

### 12.2 关系

```text
取任务延迟 ≈ max(0, P - T_hold) = 5 秒

T_deadline > P + T_collect + T_send + 60 秒
180 > 30 + 60 + 15 + 60 = 165 秒

T_offline >= P + T_collect + T_send + 60 秒
180 >= 165 秒

T_redeliver > T_collect + T_send + 30 秒
120 > 105 秒

T_expire = T_deadline + T_grace = 240 秒
```

### 12.3 时间线

```text
t0          管理员创建批次和任务
t0+P        空闲客户端下一次 poll，最多持有 25 秒
t0+P+5s     客户端拿到任务
t0+...      客户端采集，最多 T_collect
t0+...      客户端上报结果
t0+180s     截止，任务仍是 delivered，等待迟到结果
t0+240s     仍未完成，任务 expired
```

### 12.4 采集期间不轮询

客户端采集时不发 poll。因此 `last_seen_ms` 可能看起来变旧。管理台按任务状态显示“采集中”，不要仅凭 `last_seen` 判离线。

离线判定必须覆盖采集时间，所以 `T_offline = 180 秒`，不是 `3P = 90 秒`。

### 12.5 锁与重叠

- 客户端用锁目录防止重叠。
- 上一个还在采集时，下一个 cron 运行退出 6。
- 采集完成后，下一次 cron 恢复轮询。
- 空闲时脚本存活约 25 秒，cron 间隔 30 秒，空档约 5 秒。

### 12.6 代理

- 长轮询要求反向代理读超时至少 35 秒。
- 服务端在 25 秒返回 `IDLE`，早于代理超时。
- 如果无法配置，客户端把 `POLL_TIMEOUT_MS=0`，退化为 A30。

## 13. 安全

### 13.1 威胁与机制

| 威胁 | 机制 |
| --- | --- |
| 客户端令牌泄漏 | 服务端只存哈希；令牌文件 `0600`；轮换；吊销；只放 Authorization 头 |
| 冒充客户端 | Bearer 令牌 + TLS；结果必须属于该客户端 |
| 恶意客户端 | 只能上报自己启用的来源；来源命名空间；Key 校验；审计 |
| 服务端被冒充 | 客户端使用系统根证书校验证书；只向配置的 URL 发请求 |
| 重放 | TLS；任务 `job_uid` 唯一；结果按 `(job_id, source_key)` 幂等；令牌吊销 |
| 命令注入 | 服务端只下发 source_key；命令和路径只在客户端本地配置 |
| Key 在途泄漏 | 强制 HTTPS；Key 只在结果请求体；不进 URL；日志和审计不含 Key |
| 服务端被攻破 | 最多请求客户端已允许的来源；不能执行任意命令；客户端白名单限制影响面 |
| DoS | 每客户端一个等待者；请求体上限；每客户端速率限制；等待不持有数据库锁 |
| 审计泄漏 | 只记录 Key 指纹、来源、错误码；不记录完整 Key 或令牌 |

### 13.2 客户端最小权限

- 以普通用户运行，不用 root。
- 只读所需文件。
- `sources.d` 脚本权限 `0700`。
- 不使用 shell 解释服务端数据。source_key 只用于查找本地脚本，不拼接到命令。
- 令牌文件 `0600`，启动时检查权限。
- 锁目录使用用户可写路径，或由 systemd `RuntimeDirectory` 管理。

### 13.3 日志

- 不记录 Key、令牌、请求体、完整响应。
- 错误消息脱敏并截断。
- 审计只存 Key 指纹，例如 SHA-256 前 8 个十六进制字符。

## 14. 失败处理与可观测性

### 14.1 失败表

| 情况 | 行为 | 可见性 |
| --- | --- | --- |
| 客户端离线 | 任务在 `deadline + grace` 后 `expired` | 批次页显示客户端离线 |
| 客户端取走任务后崩溃 | 超过 `T_redeliver` 且未到 deadline 时重投 | 任务 `attempt` 增加 |
| 结果上报失败 | 客户端重试 2 次 | 下次 poll 重投，客户端重新采集 |
| 单个来源失败 | 任务 `partial` | 逐来源错误码 |
| 结果缺少来源 | 服务端补写 `skipped` / `missing_item` | 任务 `partial` |
| 全部来源失败 | 任务 `failed` | 批次 `partial` 或 `failed` |
| 代理提前断开 | 客户端视为网络错误 | 下次 cron 重试 |
| 服务端重启 | `delivered` 任务标记 `failed`，错误 `server_restart`；`queued` 保留 | 批次页可见 |
| 协议不兼容 | 返回 426 / `protocol_unsupported` | 客户端退出 2 |
| 客户端时钟偏差 | 使用 `budget_ms` 相对预算 | 不影响执行 |
| 批次创建时客户端忙 | 该客户端标记 `skipped_busy` | 批次页显示 |
| 重复结果 | 按唯一约束忽略 | 审计记录重复次数 |

### 14.2 日志字段

```text
event
client_id
client_slug
batch_id
job_uid
source_key
status
error_code
duration_ms
key_fingerprint
```

### 14.3 指标

可选，管理台汇总即可：

- 在线客户端数
- 排队任务数
- 采集中任务数
- 24 小时失败任务数
- 平均取任务延迟
- 平均采集耗时

## 15. 迁移与发布

### 15.1 V4 迁移

- `SCHEMA_VERSION = 4`。
- 在一个事务中创建新表。
- 不修改现有表。
- 不写入业务数据。
- 迁移失败回滚，`user_version` 保持 3。

### 15.2 回滚

- 首选恢复升级前备份。备份包含数据库、WAL、SHM。
- 旧二进制会拒绝 `user_version = 4`，这是预期行为。
- 开发环境可以删除新表并把 `user_version` 改回 3，但会丢失采集历史。

### 15.3 功能开关

- `collect_enabled` 默认 `false`。
- 关闭时 `/api/agent/v1/*` 返回 404，采集调度停止。
- 现有 push 不受影响。

### 15.4 发布顺序

1. 备份数据库。
2. 发布服务端，执行 V4 迁移。
3. 在设置中启用 `collect_enabled`。
4. 创建一个客户端，保存令牌。
5. 在客户端安装脚本和 `agent.env`。
6. 在客户端运行 `keyhub-collect.sh check`。它发送 `CHECK`，不领取任务。
7. 管理台确认来源出现，启用来源，映射 `ingest_source` 和模型。
8. 对一个客户端执行手动采集。
9. 检查 Key 页和推送预览。
10. 再执行多客户端批次。

## 16. 测试计划

### 16.1 单元测试

- 行文本请求和响应解析。
- `POLL` 和 `CHECK` 分支。
- 令牌哈希和验证。
- 来源命名空间校验。
- 来源生命周期：首次出现、缺失、空 `SOURCES`、字段缺失。
- 任务状态机。
- 批次状态汇总，包括 skipped 客户端。
- 重投条件。
- 结果幂等和缺失项补写。
- 模型策略：服务端权威、客户端只作提示。
- 截止与宽限的时序。

### 16.2 集成测试

- 假客户端 poll，收到任务，提交结果。
- 长轮询等待者：无任务超时 `IDLE`；有任务立即唤醒。
- 两个 poll 并发，第二个返回 `already_polling`。
- `CHECK` 不领取任务。
- 客户端离线，任务在 `deadline + grace` 后过期。
- 迟到结果在宽限内接受。
- 客户端崩溃，任务重投。
- 批次部分成功，包含 skipped 客户端。
- 服务端重启恢复。

### 16.3 安全测试

- 无令牌、错误令牌、吊销令牌。
- 上报其他客户端的来源。
- 上报未启用来源。
- 上报快照外来源，整份结果拒绝。
- 重复 Key。
- 超大请求体。
- 日志不含 Key 和令牌。

### 16.4 迁移测试

- v3 到 v4。
- 迁移中途失败回滚。
- 旧二进制拒绝 v4。
- 备份恢复。

### 16.5 端到端验收

1. 创建客户端和令牌。
2. 客户端 `check` 成功。
3. 管理员创建批次。
4. 客户端在 5 秒左右收到任务。
5. Key 写入 `api_keys`，旧 Key 作废。
6. 批次页显示每个客户端和来源结果。
7. 推送预览显示新 Key。
8. 推送成功，批次关联推送记录。
9. 现有 push 客户端仍能上报。
10. 现有定时推送不受影响。

## 17. 工作量与阶段

| 阶段 | 内容 | 粗估 |
| --- | --- | --- |
| MVP | V4、客户端令牌、agent API、长轮询等待者、来源、任务、批次、ingest、批次 UI、shell 脚本、测试 | 25–30 人日 |
| 二期 | 定时采集、npx 薄封装、指标、重试优化 | 8–12 人日 |
| 三期 | 更多来源预设、告警、保留策略 | 按需 |

## 18. 最终实现契约

1. 传输只允许客户端发起。服务端不向客户端发请求。
2. 客户端每次 cron 运行只发一次长轮询。默认 cron 30 秒，服务端持有 25 秒，客户端 curl 超时 35 秒。
3. 客户端是 POSIX shell + curl。npx 不是 MVP 必需。
4. Agent 协议使用行文本 `PROTOCOL 1`。管理 API 使用 JSON。
5. 客户端默认来源是 env。复杂来源由 `sources.d/<source_key>.sh` 提供。服务端只下发 `source_key`。
6. 客户端不内置 SQLite、cc-switch、jq 或 Node 依赖。
7. 服务端拥有 `ingest_source` 和模型策略。`ingest_source` 必须是 `<client_slug>/<source_key>`。
8. `collect_sources.models` 是权威值。客户端 `MODELS` 只写入 `reported_models`，不能覆盖。来源启用前必须有模型。
9. 采集结果调用现有 `validate_ingest` 和 `Db::ingest_key`。不修改 `api_keys`。
10. 任务创建时快照 `requested_sources`，包含 `source_key`、`ingest_source`、`models`、`timeout_ms`。结果按快照处理。
11. 结果必须覆盖快照中的每个来源。缺失项补写 `skipped` / `missing_item`；快照外来源整份拒绝。
12. 每个客户端同时只有一个未完成任务。批次创建时忙的客户端标记 `skipped_busy`。
13. 批次存在 skipped 客户端时，即使其余任务都成功，状态也是 `partial`。
14. 推送复用现有流程。批次 `success` 允许推送；`partial` 必须在 API 层提交 `confirm_partial=true`。
15. 采用选项 A：推送当前全部 active Key，不按批次过滤。
16. 审计不记录完整 Key 或令牌，只记录指纹和错误码。
17. `collect_enabled` 默认关闭。关闭时 agent 端点返回 404。
18. V4 只新增表，不修改现有表。
19. 反向代理无法支持 35 秒读超时时，客户端设置 `POLL_TIMEOUT_MS=0`，退化为 A30。服务端和协议不变。
20. 任务在 `deadline + grace` 后才标记 `expired`。`deadline` 到 `deadline + grace` 之间接受迟到结果，但不重投。
21. 来源必须 `enabled = 1`、`available = 1`、命名空间合法、模型非空，才进入任务。
22. `CHECK` 只验证连接和来源，不领取任务。管理台不提供服务端主动测试。
23. 客户端锁目录默认用户可写；残留锁用 PID 和 mtime 检测。

## 19. 决策来源

### 19.1 用户决定

- 主动采集用于异常响应，不用于日常定时。
- KeyHub 不能主动请求客户端。
- 客户端不能安装常驻服务，只能 npx 或 shell。
- 客户端无法感知 Key 更新。
- 客户端有 curl 和 npx。
- 选择 B30。
- 批次部分成功时，推送当前全部 active Key；`partial` 批次必须在 API 层提交 `confirm_partial=true`。

### 19.2 设计者建议，待确认

- 客户端采用 POSIX shell + curl，npx 二期可选。
- Agent 协议采用行文本，避免 jq。
- 默认来源是 env，扩展来源用 `sources.d`。
- 引入采集批次。
- 服务端模型是权威值，客户端模型只作提示。
- 任务在 `deadline + grace` 后过期。
- 结果缺失项补写 `skipped` / `missing_item`。
- `CHECK` 不领取任务；管理台不提供服务端测试。
- 来源必须同时 enabled 且 available。
- 有 skipped 客户端的批次算 `partial`。
- 客户端锁目录默认用户可写，残留锁自动检测。
- 时间参数采用第 12 节默认值。
- 定时采集放到二期。

## 20. 留给构建者

- 管理台的具体布局和交互细节。
- 行文本协议的具体 Rust 解析结构和错误码映射。
- 长轮询等待者的并发实现细节。
- 批次页面的轮询刷新策略。
- 审计和任务数据的保留策略。
- npx 包的发布方式和版本策略。
- 反向代理的部署文档。
- systemd / launchd / cron 的安装脚本细节。

## 21. 2026-12-06 更新

本节覆盖前面的“定时采集放到二期”和“管理台没有采集开关”。

- 管理台全部可见文字改为中文。`slug` 显示为“客户端标识”，`job_uid` 显示为“任务编号”，`models` 显示为“模型”，`kind` 显示为“类型”。
- 设置页增加“主动采集”面板。可以开关功能，并设置默认的单来源超时、任务总预算和任务截止。
- 批次增加三个参数。参数保存到 `collect_batches`，任务保存 `budget_ms`。新建批次和重试批次使用保存后的值。
- 新增 `collect_batch_schedules` 表。模板保存客户端、来源筛选、三个参数、Cron 表达式和启用状态。
- 定时循环在 `src/collect/scheduler.rs` 中运行。到点创建 `trigger=schedule` 的批次。上一次批次在 `queued` 或 `running` 时跳过，并记录 `previous_batch_running`。启动和重启后从当前时间计算下一次，不补跑。
- 新增客户端可以预置来源。预置来源初始 `enabled=0`、`available=0`。首次 poll 后 `available=1`。
- 客户端详情返回令牌哈希前 8 位，作为令牌指纹。列表不返回指纹。
- 项目未上线。表结构直接扩展 `SCHEMA_V4`。不增加 V5，不保留旧数据回退路径。
