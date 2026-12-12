# ADR 0013：客户端拉取式主动采集

- 状态：已接受
- 日期：2026-12-03
- 适用版本：0.4.1
- 注：本文记录行协议（protocol 1）。协议 2 见 [ADR 0018](0018-json-protocol-and-direct-report.md)。

## 背景

现有上报流程是推送式。客户端调用 `POST /api/v1/keys`。服务端保存 Key，再按规则推送到 NewAPI。

异常情况下，多个客户端的 Key 会同时更新。管理员需要立即拿到最新 Key。旧流程不能从服务端发起一次采集。

主动采集有三个硬约束：

1. KeyHub 不能主动连接客户端。服务端不能向客户端发起请求。
2. 客户端不能安装常驻服务。客户端只能运行短命进程。
3. 客户端有 `sh` 和 `curl`。客户端不保证有 `jq`、`sqlite3` 或 Node.js。

## 决策

### 1. 传输方向

采用客户端反向长轮询。客户端向服务端发起请求。服务端在响应中下发任务。所有请求都由客户端发起。服务端不监听客户端端口，不连接客户端。

### 2. B30 单次长轮询

一次 cron 运行只发一次长轮询：

| 参数 | 值 |
| --- | --- |
| 客户端 `POLL_TIMEOUT_MS` | `25000` |
| 服务端持有时间 | 最多 25 秒 |
| 客户端 `HTTP_TIMEOUT_SECS` | `35` |
| 建议调度间隔 | 30 秒 |

请求率与 30 秒短轮询相同。服务端只增加挂起请求数。空闲客户端在约 5 秒内拿到任务。任务创建时，服务端唤醒等待者。

### 3. 行文本协议

Agent 接口使用行文本。管理接口仍然使用 JSON。

- 请求和响应都以 `PROTOCOL 1` 开头，以 `END` 结尾。
- 客户端只发两个请求：
  - `POST /api/agent/v1/events`：`POLL` 或 `CHECK`。
  - `POST /api/agent/v1/send`：提交 `RESULT`。
- 行文本不依赖 JSON 解析器。`sh` 可以直接读取。
- 版本不匹配返回 `ERROR protocol_unsupported` 和 HTTP 426。
- 同版本只追加字段。不改变已有字段的含义。

### 4. 订阅本地化

采集订阅由客户端决定：

- 订阅脚本放在客户端本地的 `subscriptions.d/<subscription_key>.sh`。
- 默认订阅是环境变量。变量名在 `ENV_SUBSCRIPTIONS` 白名单中。
- 客户端只执行白名单订阅。服务端不能下发命令、路径或参数。
- 订阅脚本的约定：第一行输出 Key。第二行可选输出模型。退出码 0 表示成功。
- 客户端不依赖 SQLite、cc-switch、`jq` 或 Node.js。复杂订阅由本地脚本处理。脚本可以使用自己的依赖。

服务端强制订阅归属：`<client_slug>/<subscription_key>`。客户端不能上报其他客户端的前缀。

### 5. 服务端模型权威

`collect_subscriptions.models` 是权威值。管理员在管理台设置它。

客户端结果中的 `MODELS` 行只作提示。服务端用它更新 `reported_models`。服务端不改变 ingest 使用的模型。客户端模型与服务端模型不一致时，服务端写一条 `models_mismatch` 警告事件。

### 6. 批次与推送

- 管理员手动创建采集批次。批次用于异常响应。
- 一个批次可以包含多个客户端。每个客户端一个任务。
- 创建批次时跳过这些客户端：
  - disabled 或 revoked 的客户端。
  - 没有启用订阅的客户端。
  - 已有活动任务的客户端。
- 跳过不影响其他客户端。有跳过客户端时，批次状态为 `partial`。
- 批次完成后，管理员可以推送。
- 推送复用现有规则、渠道授权和预览。主动采集不绕过授权。
- 采用选项 A：批次推送复用 `push::run`，推送当前全部 active Key，不按批次过滤。
- `partial` 批次推送必须提交 `confirm_partial=true`。默认不自动推送。

## 结果

### 正面

- 满足“管理员主动发起”的需求。服务端仍然不能连接客户端。
- 客户端零常驻进程。cron、launchd 或 systemd timer 负责调度。
- 行文本协议可以用 `sh` 和 `curl` 实现。客户端不需要 JSON 工具。
- 采集结果复用现有 ingest 语义。同一订阅只保留一个 active Key。
- 推送复用现有授权和预览。没有新增写入路径。
- 审计记录不含完整 Key 或令牌。任务项只保存 8 字符指纹。

### 负面

- 没有即时投递。任务延迟最多约一个轮询间隔。
- 客户端离线时，任务等待到截止时间。之后任务过期。
- 投递语义是至少一次。网络重试可能重复提交结果。结果幂等，重复提交不重复 ingest。
- 客户端需要自己的调度器和订阅脚本。运维必须管理 cron 或 systemd 单元。
- 反向代理的读超时必须大于 35 秒。否则长轮询会被代理提前断开。
- 需要 v4 数据库迁移。旧程序不能打开 v4 数据库。

### 迁移

- v3 数据库自动升级到 v4。v4 只新增表。
- 现有上报、推送、规则和授权不受影响。
- 主动采集默认关闭。启用后，agent 接口才响应。

## 验证

- Rust 集成测试覆盖完整流程：登记客户端、上报订阅、启用订阅、创建批次、长轮询领取、上报结果、批次成功、推送、现有 ingest。
- 安全测试覆盖：错误令牌、吊销令牌、disabled 客户端、跨客户端结果、未启用订阅、请求体上限、审计脱敏、`CHECK` 不领取任务、重启恢复。
- `sh client/test/run.sh` 覆盖客户端脚本的协议、超时、锁和退出码。
- `cargo test` 保留 v4 迁移失败回滚的单元测试。

## 2026-12-06 更新

- 管理台全部可见文字改为中文。API 枚举值保持英文。
- 采集设置可以在“设置 → 主动采集”中修改，不必只调用管理 API。
- 批次保存三个参数：单订阅超时、任务总预算、任务截止。重试批次继承父批次值。
- 新增定时批次模板。周期使用 Cron。到点创建新批次。上一次批次未完成时跳过本次。重启不补跑。
- 新增客户端可以预置订阅。预置订阅初始为停用且不可用。
- 客户端详情显示令牌哈希前 8 位作为指纹。
- 项目未上线。新列直接加入 V4 表定义。不保留旧数据回退路径。已有开发库需要删除后重建。

## 2026-12-09 更新：业务术语改为“订阅”

- 采集客户端代表大模型供应商。一个 Key 表示一个订阅。一个订阅可以包含多个模型。
- 全链路字段改名：`source` 改为 `subscription`，`collect_sources` 改为 `collect_subscriptions`，`source_key` 改为 `subscription_key`，`ingest_source` 改为 `ingest_subscription`。
- Agent 协议改为 `SUBSCRIPTIONS` 和 `SUBSCRIPTION`。客户端环境变量改为 `SUBSCRIPTIONS_DIR`、`ENV_SUBSCRIPTIONS`、`SUBSCRIPTION_TIMEOUT_SECS`、`MAX_SUBSCRIPTIONS_PER_JOB`。
- 数据库升级到 v6。v5 数据库自动改名并保留数据。
- 推送规则仍为“订阅 + 模型 → 渠道”。模型只匹配 Key。渠道模型由 NewAPI 管理。
- 详细记录见 [ADR 0014：业务术语改为订阅](0014-subscription-terminology-and-api-v6.md)。

## 2026-12-10 更新：订阅单一名称

订阅模型改为单一名称，脚本映射改为客户端显式配置。详见 [ADR 0016](0016-single-subscription-name.md)。

## 相关记录

- [设计规范](../superpowers/specs/2026-12-01-active-key-collection-design.md)
- [使用说明：主动采集](../usage.md#8-采集客户端)
- [客户端说明](../../client/README.md)
- [ADR 0014：业务术语改为订阅](0014-subscription-terminology-and-api-v6.md)
- [ADR 0005：认证、敏感信息与浏览器安全](0005-security-and-auth.md)
- [ADR 0006：数据库模式与迁移](0006-database-schema-and-migrations.md)
- [ADR 0007：测试策略与 Docker 验收](0007-testing-strategy.md)
- [ADR 0011：规则写入方式与渠道授权](0011-rule-key-mode-and-channel-authorization.md)
- [ADR 0012：推送历史保留与数据库清理](0012-push-history-retention.md)
