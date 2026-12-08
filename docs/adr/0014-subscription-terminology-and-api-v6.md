# ADR 0014：业务术语改为订阅与 API v6

- 状态：已接受
- 日期：2026-12-09
- 适用版本：0.7.0

## 背景

“来源”（source）同时表示四种东西：

- 客户端本地脚本名。
- 服务端保存的完整名称。
- Key 的身份字段。
- 推送规则的匹配模式。

采集客户端代表大模型供应商。一个 Key 表示一个订阅。一个订阅可以包含多个模型。不同订阅可以包含不同模型。旧的“来源”不能表达这个业务关系。

## 决策

### 1. 业务概念

| 概念 | 含义 | 例子 |
| --- | --- | --- |
| 供应商 | 运行采集客户端的主体 | `anthropic` |
| 订阅 | 一个 Key 的获取位置。一个订阅对应一个脚本、一个当前 Key | `console` |
| 订阅标识 | 客户端上的脚本名。只在供应商内唯一 | `console` |
| 完整订阅名 | `<供应商标识>/<订阅标识>`。Key 的身份 | `anthropic/console` |
| 模型 | 订阅包含的模型。服务端写入 Key | `claude-sonnet-4-5` |
| 客户端上报模型 | 客户端报告的模型。仅供参考 | `claude-sonnet-4-5` |

规则：一个订阅对应一个脚本、一个当前 Key。Key 轮换后，订阅不变。模型属于订阅。

### 2. 全链路改名

| 层 | 旧 | 新 |
| --- | --- | --- |
| Key / 规则 / 上报 API | `source` | `subscription` |
| 统计 | `sources` | `subscriptions` |
| `api_keys` | `source` | `subscription` |
| `channel_rules` | `source` | `subscription` |
| 表 | `collect_sources` | `collect_subscriptions` |
| 订阅标识 | `source_key` | `subscription_key` |
| 完整订阅名 | `ingest_source` | `ingest_subscription` |
| 超时 | `source_timeout_ms` | `subscription_timeout_ms` |
| Agent 协议 | `SOURCES` / `SOURCE` | `SUBSCRIPTIONS` / `SUBSCRIPTION` |
| 客户端环境变量 | `SOURCES_DIR` / `ENV_SOURCES` / `SOURCE_TIMEOUT_SECS` / `MAX_SOURCES_PER_JOB` | `SUBSCRIPTIONS_DIR` / `ENV_SUBSCRIPTIONS` / `SUBSCRIPTION_TIMEOUT_SECS` / `MAX_SUBSCRIPTIONS_PER_JOB` |

### 3. 数据库迁移

Schema 版本从 5 升到 6。迁移执行以下操作：

- 重命名表 `collect_sources` 为 `collect_subscriptions`。
- 重命名旧列。
- 重建包含旧列名的索引。
- 重命名设置键。
- 重写 `collect_jobs.requested_sources` 中的 JSON 键。
- 更新旧审计事件的 `kind` 和 `detail` 文本。

迁移幂等。新数据库直接使用新名称。

### 4. 推送规则

规则保持 `subscription`、`model`、`channel_id`。语义不变：

- `subscription` 匹配 Key 的完整订阅名。
- `model` 匹配 Key 的任意一个模型。
- `channel_id` 明确指定目标渠道。
- 模型只用于选择 Key。渠道模型由 NewAPI 管理。

系统不校验规则模型与 NewAPI 渠道模型是否同名。管理员负责选择正确渠道。原因：

- 订阅模型可以是层级名，例如 `max`。NewAPI 渠道模型可以是 `qwen-max`。
- 规则模型不参与 NewAPI 路由。NewAPI 按渠道自己的 `models` 路由。
- 强制同名会阻断合法的别名映射。

## 结果

### 正面

- 业务概念清楚：供应商 → 订阅 → Key → 模型。
- API、数据库、Agent 协议和客户端使用同一个词。
- v5 数据自动迁移，不丢失。

### 负面

- 这是破坏性 API 改名。旧上报脚本、旧客户端和旧管理 API 调用必须同步升级。
- 项目未上线，所以不保留旧字段别名。任务 JSON 的旧键由迁移处理，并保留 serde 别名作兜底。
- 多 Key 渠道中，不同订阅的 Key 可能混用。NewAPI 可能用不支持某模型的 Key 服务该模型。这是渠道配置风险，不是规则逻辑错误。

## 验证

- `cargo test`：单元测试和集成测试。
- `sh client/test/run.sh`：客户端协议、环境变量和退出码。
- 容器测试：构建镜像，导入 v5 数据库，启动服务，验证迁移和接口。
- NewAPI 实测：创建采集客户端、上报订阅、创建规则、推送 Key 到对应渠道。

## 相关记录

- [ADR 0002：Key 身份与作废](0002-key-identity-and-invalidation.md)
- [ADR 0003：推送规则与分组](0003-push-rules-and-grouping.md)
- [ADR 0006：数据库模式与迁移](0006-database-schema-and-migrations.md)
- [ADR 0013：客户端拉取式主动采集](0013-client-pull-collection.md)
- [使用说明](../usage.md)
