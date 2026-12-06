# 主动采集功能测试结果

| 项目 | 值 |
| --- | --- |
| 分支 | `worktree-feat+active-key-collection` |
| 合并基线 | `main@447ae3d` + merge `9ea0e12` |
| 执行日期 | 2026-12-05 |
| 测试计划 | [active-key-collection-manual-test-plan.md](active-key-collection-manual-test-plan.md) |
| 执行环境 | macOS，Rust debug 构建，Chrome + Playwright |
| 结论 | 通过。未发现产品缺陷。 |

## 1. 环境说明

- 计划使用 `127.0.0.1:18080`。该端口已被本机其他 `python3 -m http.server` 占用。
- 本次执行使用 `127.0.0.1:18081`。其余步骤与计划一致。
- 工作目录：`tests/manual-work/`。该目录在 `.gitignore` 中。
- Mock NewAPI：`127.0.0.1:3900`。
- 数据库：`tests/manual-work/keyhub.db`。

## 2. 自动化测试

| 测试 | 结果 |
| --- | --- |
| `cargo test --all-targets` | 362 passed |
| `sh client/test/run.sh` | 74 passed, 0 failed |

## 3. 手动用例结果

| 用例 | 说明 | 结果 | 关键证据 |
| --- | --- | --- | --- |
| AC-01 | 功能默认关闭 | 通过 | 设置 `enabled=false`；Agent 接口返回 404，正文为空 |
| AC-02 | 启用与校验 | 通过 | 启用 200；非法 `poll_timeout_ms=25001` 返回 400；错误令牌返回 401 |
| AC-03 | 创建客户端 | 通过 | 令牌长度 64；重复 slug 409；非法 slug 400；列表无令牌字段 |
| AC-04 | 编辑、轮换、吊销 | 通过 | 名称和间隔更新；非法间隔 400；PATCH revoked 400；旧令牌 401，新令牌 200 |
| AC-05 | 客户端 check | 通过 | 输出 client/source/token/config；令牌权限 644 退出 2；远程 http 退出 2；未知子命令退出 2 |
| AC-06 | 来源启用与校验 | 通过 | 上报后 `enabled=false`；无 models 启用 400；models 去重和去空白；非法 ingest_source 400 |
| AC-07 | 创建批次 | 通过 | 批次 `queued`；1 个 job；`clients_total=1`，`clients_skipped=0` |
| AC-08 | 长轮询领取并上报 | 通过 | 客户端退出 0；批次 `success`；job `succeeded`；Key 指纹 8 字符；Key active |
| AC-09 | 空闲轮询 | 通过 | 等待约 5 秒；退出 0；不上报结果 |
| AC-10 | 批次跳过原因 | 通过 | `no_sources`、`not_found`、`disabled`、`busy` 均符合预期 |
| AC-11 | 批次创建限流 | 通过 | 第 1-10 次 200；第 11 次 429 `rate_limited` |
| AC-12 | check 不领取任务 | 通过 | check 后 job 仍为 `queued`，`attempt=0` |
| AC-13 | 结果幂等 | 通过 | 重放返回 200；Key 总数、active 数不变 |
| AC-14 | 来源失败码 | 通过 | 7 个子用例全部符合预期 |
| AC-15 | 模型不一致 | 通过 | Key models 为服务端值；`reported_models` 为客户端值；`models_mismatch` warning |
| AC-16 | 跨客户端结果拒绝 | 通过 | B 提交 A 的任务返回 400；不写入 Key；A 清理成功 |
| AC-17 | 推送成功路径 | 通过 | 预览匹配 1 个 Key；授权 200；推送 run 1 success；Mock 收到 PUT |
| AC-18 | 推送全部 active Key | 通过 | PUT 包含 `sk-direct` 和 `sk-live-1` |
| AC-19 | 部分成功确认 | 通过 | 无确认 409 `confirm_partial_required`；确认后 200 |
| AC-20 | 重试 | 通过 | 子批次 trigger=retry，parent 正确，仅含失败客户端；成功批次重试 409 `no_retryable_clients` |
| AC-21 | 取消 | 通过 | 批次和 job 均为 `canceled`；再次取消 409 `batch_not_cancelable` |
| AC-22 | 过期 | 通过 | job `expired`，批次 `failed`；终态结果幂等 200；强制 deadline 后返回 400 `job_expired` |
| AC-23 | 重启恢复 | 通过 | 重启前 `delivered`；重启后 `failed`，`error_code=server_restart` |
| AC-24 | 协议、鉴权、限流 | 通过 | a-k 全部符合预期；第 21 次轮询 429 |
| AC-25 | 审计脱敏 | 通过 | 事件、批次详情、客户端列表均无完整 Key 或令牌；指纹 8 字符 |
| AC-26 | 管理台界面 | 通过 | Playwright 30 项检查全部通过 |
| AC-27 | 数据库版本 | 通过 | `user_version=4`；7 张 collect 表存在；基础表存在 |
| AC-28 | 合并后回归 | 通过 | 直接 ingest、Key 编辑、批量规则、保留策略、立即清理均正常 |

## 4. 关键证据

### 4.1 推送内容

AC-17：

```json
{"id":1,"key":"sk-live-1","key_mode":"replace"}
```

AC-18：

```json
{"id":1,"key":"sk-direct\nsk-live-1","key_mode":"replace"}
```

### 4.2 重启恢复

服务端日志：

```text
WARN recovered interrupted collect jobs batches=1
```

批次详情：

```text
batch failed job failed error server_restart
```

### 4.3 过期与 job_expired

后台过期：

```text
batch failed job expired finished true
```

已过期 job 的结果提交：

```text
HTTP 200
PROTOCOL 1
OK
END
```

强制 deadline 后的结果提交：

```text
HTTP 400
PROTOCOL 1
ERROR job_expired
END
```

### 4.4 审计脱敏

```text
events key clean
events token clean
events tokenB clean
batch key clean
item claude status success fp f8dc9db1 fp_len 8
clients clean
```

### 4.5 数据库

```text
user_version 4
collect tables ['collect_batches', 'collect_clients', 'collect_events', 'collect_job_items', 'collect_jobs', 'collect_schedules', 'collect_sources']
base tables present True
```

## 5. 计划修正

执行中发现 3 处测试计划的预期需要修正。计划文档已更新。

1. **AC-20 重试**
   - 原预期：没有失败客户端时，重试原批次返回 409。
   - 实际：原部分成功批次的失败 job 仍是 `failed`。再次重试原批次会再创建子批次。
   - 修正：用全部成功的批次验证 409 `no_retryable_clients`。

2. **AC-22 过期结果**
   - 原预期：过期 job 的结果提交返回 400 `job_expired`。
   - 实际：后台已把 job 标为 `expired` 后，结果按终态幂等处理，返回 200，不写入 Key。
   - 修正：`job_expired` 只适用于 job 仍为 `delivered` 且超过 deadline+grace、但尚未被后台标记的窗口。计划新增数据库 deadline 置零的可选步骤。

3. **AC-28c 批量规则**
   - 原预期：请求内重复 model 计入 `skipped`。
   - 实际：重复 model 在验证阶段去重。`skipped` 只报告数据库中已存在的 model。
   - 修正：更新预期描述。

## 6. 其他说明

- 客户端名称必须唯一。重复名称返回 409 `duplicate_record`。UI 测试使用唯一名称。
- 批次创建和轮询限流按 60 秒窗口计算。连续执行相关用例时，需要等待窗口过期。
- `127.0.0.1:18080` 被本机其他服务占用。重跑时请先检查端口，或修改 `BIND_ADDR`。
- 服务端和 Mock NewAPI 已停止。
- 测试工作目录保留在 `tests/manual-work/`，便于复查日志和响应。该目录已被 `.gitignore` 忽略。
