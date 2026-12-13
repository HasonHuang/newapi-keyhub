# ADR 0016：订阅单一名称与显式脚本映射

- 状态：已接受（自动新增订阅的行为被 [ADR 0019](0019-waiting-collect-jobs-and-new-subscriptions.md) 取代）
- 日期：2026-12-10
- 适用版本：0.9.0

## 背景

0.8.0 中，一个采集订阅有两个名称：

- `subscription_key`：客户端本地标识。
- `ingest_subscription`：Key 的身份，也是规则匹配值。

这带来三个问题：

1. 订阅标识与脚本文件名隐式绑定。
2. 管理员界面同时显示两个名称，职责不清。
3. 客户端上报模型与服务端模型并存。两处数据可能不一致。

## 决策

### 1. 一个订阅只有一个名称

删除 `subscription_key` 和 `ingest_subscription`。订阅只有 `name`，格式为 `<客户端标识>/<订阅标识>`。

- 名称是 Key 的身份。ingest 使用这个名称。
- 推送规则匹配这个名称。
- 名称创建后不可修改。改名等于删除后新增。
- `<客户端标识>` 必须是该客户端的 slug。服务端拒绝其他前缀。

### 2. 客户端显式映射脚本

客户端使用订阅映射文件或 `KEYHUB_SUBSCRIPTIONS` 环境变量。每行一个映射：

```text
anthropic/console=/app/scripts/get-anthropic.sh
openai/main=env:OPENAI_API_KEY
```

- 订阅名与脚本文件名没有关系。
- 服务端只接收订阅名，不接收路径，也不下发命令。
- 客户端上报映射表中的订阅名。服务端为未知名称自动新增订阅。
- 管理员新增的订阅在客户端上报前 `available = false`。这只表示客户端未上报，不阻止启用和创建批次。

### 3. 模型只由服务端维护

删除协议中的 `MODELS` 行、`reported_models` 列和 `models_mismatch` 事件。

- 订阅脚本只输出 Key。
- 模型由管理员在订阅卡片中设置。
- 服务端模型写入 Key，并用于规则匹配。
- 旧客户端发送 `MODELS` 行时，服务端忽略，不报错。

### 4. 管理操作

- 新增订阅：`POST /api/admin/collect/clients/{id}/subscriptions`。
- 更新订阅：`PUT /api/admin/collect/clients/{id}/subscriptions/{subscription_id}`。
- 删除订阅：`DELETE /api/admin/collect/clients/{id}/subscriptions/{subscription_id}`。
- 删除客户端：`DELETE /api/admin/collect/clients/{id}`。有进行中的任务时返回 409。

删除订阅后，如果客户端仍上报这个名称，下一次轮询会重新新增。删除确认框说明这一点。

### 5. 时间参数名称

界面名称改为：

| 旧名称 | 新名称 | 含义 |
| --- | --- | --- |
| 单订阅超时 | 单订阅执行时限 | 一个订阅脚本最多执行多久。 |
| 任务总预算 | 采集总时长 | 一次任务中所有订阅共用的总时间。 |
| 任务截止 | 结果等待时限 | 服务端从创建任务起等待结果的总时限。 |

API 字段 `subscription_timeout_ms`、`budget_ms`、`job_deadline_secs` 保持兼容。

## 数据库

升级到 v8：

- 重建 `collect_subscriptions`，列 `name` 取旧 `ingest_subscription`。
- 重建 `collect_job_items`，列 `name` 优先取旧 `ingest_subscription`。
- `collect_jobs.requested_subscriptions` 的 JSON 元素改为 `{name, models, timeout_ms}`。
- `collect_batch_schedules.subscription_keys` 改名为 `subscription_names`。

## 结果

### 正面

- 界面只有一个订阅名，心智负担更低。
- 脚本组织方式自由。脚本文件名不再影响订阅身份。
- 模型只有一个权威来源，不再产生差异警告。
- 客户端配置显式可检查。

### 负面

- 破坏性升级。客户端必须改用映射文件。
- 旧脚本的第二行模型输出会被视为多个 Key。
- 订阅改名需要删除后新增。

## 相关记录

- [ADR 0013：客户端拉取式主动采集](0013-client-pull-collection.md)
- [ADR 0014：业务术语改为订阅](0014-subscription-terminology-and-api-v6.md)
- [ADR 0017：临时容器与单命令客户端](0017-ephemeral-client.md)
- [客户端说明](../client/README.md)
- [使用说明：采集客户端](../usage.md)
