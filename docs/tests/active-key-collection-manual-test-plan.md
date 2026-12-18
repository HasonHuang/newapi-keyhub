# 主动采集功能手动测试计划

| 项目 | 值 |
| --- | --- |
| 分支 | `client` |
| 合并基线 | `main@447ae3d` + merge `9ea0e12` |
| 适用版本 | 0.13.0 |
| 文档日期 | 2026-12-13 |
| 测试类型 | 手动端到端测试 |

## 1. 目的

本计划指导测试人员逐步验证主动采集功能。测试覆盖以下路径：

- 管理 API 启用功能。
- 创建和吊销采集客户端。
- 客户端上报订阅，管理员启用订阅。
- 创建采集批次。
- 客户端长轮询领取任务。
- 客户端执行本地订阅脚本并上报结果。
- 结果写入 Key 库。
- 批次重试、取消和推送。
- 错误、安全、恢复和迁移行为。

测试使用本机临时目录和 Mock NewAPI。不要连接生产环境。

## 2. 范围

### 2.1 包含

- 客户端拉取式主动采集。
- 采集客户端、订阅、批次的管理台界面。
- JSON 协议 `protocol 2`。
- 批次推送与现有授权、预览、推送流程的衔接。
- 数据库 v3 到 v4 迁移后的基本检查。

### 2.2 不包含

- 真实 NewAPI 服务的兼容性。使用 Mock NewAPI。
- 多实例部署。服务只支持单实例。
- 反向代理、TLS 证书和 cron、systemd、launchd 的实际部署。
- 浏览器兼容性矩阵。
- 自动化测试的完整覆盖。自动化命令见附录 C。

## 3. 被测系统行为摘要

测试判定以本节为准。

| 项目 | 行为 |
| --- | --- |
| 传输方向 | 客户端向服务端发起请求。服务端不连接客户端。 |
| 协议 | JSON。请求和响应使用 `"protocol":2`。版本不符返回 HTTP 426。 |
| 长轮询 | 客户端发送 `{"protocol":2,"action":"poll","timeout_ms":<ms>}`。服务端最多等待 `poll_timeout_ms`。默认 25 秒。 |
| Agent 接口 | `POST /api/agent/v1/events`、`POST /api/agent/v1/send` 和 `POST /api/agent/v1/report`。 |
| 功能关闭 | Agent 接口返回 HTTP 404。 |
| 认证 | 错误或已吊销令牌返回 401。已停用客户端返回 403。 |
| 订阅 | 客户端上报后，订阅默认停用。启用订阅时必须设置 models。 |
| 订阅归属 | 入库订阅固定为 `<client_slug>/<subscription_name>`。 |
| 模型权威 | 服务端订阅 models 是权威值。客户端结果不携带 models。 |
| 批次跳过 | 跳过 disabled、revoked、busy、no_subscriptions、not_found 的客户端。 |
| Key 保留 | 同一订阅只保留一个 active Key。旧 Key 作废并保留历史。 |
| 结果幂等 | 重复提交同一结果不重复 ingest。 |
| 审计 | 事件和批次明细不保存完整 Key。任务项只保存 8 字符指纹。 |
| 推送 | 批次 `success` 可直接推送。`partial` 必须提交 `confirm_partial=true`。 |
| 推送范围 | 批次推送复用全局推送。推送当前全部 active Key，不按批次过滤。 |
| 限流 | 批次创建每分钟 10 次。轮询每分钟 20 次。直接上报每分钟 60 次。 |
| 请求体上限 | 轮询和上报 8 KiB。结果 128 KiB。超限返回 413。 |

## 4. 测试环境

### 4.1 主机要求

- macOS 或 Linux。
- `cargo` 和 Rust 工具链。
- `python3`。用于 Mock NewAPI 和解析 JSON。
- `curl`。
- `sh`。
- 可选：`sqlite3`。用于数据库检查。不能安装时用 `python3` 代替。

### 4.2 端口和地址

| 组件 | 地址 |
| --- | --- |
| KeyHub 服务 | `http://127.0.0.1:18080` |
| Mock NewAPI | `http://127.0.0.1:3900` |
| 浏览器 | `http://127.0.0.1:18080/` |

### 4.3 架构

```text
浏览器 ─────────────► KeyHub 服务 :18080 ─────────────► Mock NewAPI :3900
                           ▲
                           │ 客户端长轮询和结果上报
                           │
                 keyhub-collect.sh 客户端
```

客户端只发起出站请求。KeyHub 不连接客户端。

## 5. 测试数据

| 名称 | 值 |
| --- | --- |
| 管理员令牌 | 首次启动生成。从凭据文件读取。 |
| NewAPI Host | `http://127.0.0.1:3900` |
| NewAPI 令牌 | `local-test-credential` |
| 客户端 A slug | `anthropic` |
| 客户端 A 名称 | `Anthropic` |
| 客户端 A 订阅 | `anthropic/console`（本地简称 `console`） |
| 客户端 B slug | `cli_b` |
| 客户端 B 名称 | `Linux box` |
| 客户端 B 订阅 | `cli_b/console` |
| 订阅 Key 1 | `sk-live-1` |
| 订阅 Key 2 | `sk-live-2` |
| 服务端 models | `claude-sonnet-4-5` |
| NewAPI 渠道 | `1` |
| 批次标签 | `incident` |

所有令牌和 Key 都是测试值。不要使用真实凭据。

## 6. 准备步骤

以下命令在仓库根目录执行。准备阶段使用两个终端：

- 终端 1：运行 Mock NewAPI 和 KeyHub 服务。
- 终端 2：执行测试命令。

### P1. 创建工作目录并构建

```sh
export REPO_ROOT="$(git rev-parse --show-toplevel)"
export WORK="$REPO_ROOT/tests/manual-work"
rm -rf "$WORK"
mkdir -p "$WORK"
cargo build
```

预期结果：

- `cargo build` 成功。
- 二进制存在：`target/debug/newapi-keyhub`。
- 工作目录是 `tests/manual-work/`。该目录已加入 `.gitignore`。测试结束后删除。

### P2. 启动 Mock NewAPI

1. 把附录 A 的脚本保存为 `$WORK/mock_newapi.py`。
2. 启动脚本。

```sh
python3 "$WORK/mock_newapi.py" "$WORK/newapi-puts.log" >"$WORK/mock.log" 2>&1 &
echo $! > "$WORK/mock.pid"
```

3. 验证接口。

```sh
curl -s http://127.0.0.1:3900/api/channel/
```

预期结果：

- 返回 JSON。
- `success` 为 `true`。
- `data.items[0].id` 为 `1`。

### P3. 启动 KeyHub 服务

在终端 1 执行：

```sh
export REPO_ROOT="$(git rev-parse --show-toplevel)"
export WORK="$REPO_ROOT/tests/manual-work"
BIND_ADDR=127.0.0.1:18080 \
DATABASE_PATH="$WORK/keyhub.db" \
ADMIN_CREDENTIALS_PATH="$WORK/admin_initial_credentials.txt" \
RUST_LOG=info \
./target/debug/newapi-keyhub >"$WORK/keyhub.log" 2>&1 &
echo $! > "$WORK/keyhub.pid"
```

等待服务就绪：

```sh
for i in $(seq 1 30); do
  if curl -fsS http://127.0.0.1:18080/healthz >/dev/null; then
    echo "ready"
    break
  fi
  sleep 0.5
done
```

预期结果：

- 输出 `ready`。
- `$WORK/keyhub.db` 和 `$WORK/admin_initial_credentials.txt` 已创建。

### P4. 加载管理员令牌并配置 NewAPI

在终端 2 执行：

```sh
export REPO_ROOT="$(git rev-parse --show-toplevel)"
export WORK="$REPO_ROOT/tests/manual-work"
export BASE=http://127.0.0.1:18080
export ADMIN=$(sed -n 's/^admin_token=//p' "$WORK/admin_initial_credentials.txt")
test -n "$ADMIN" && echo "admin token loaded"
```

设置 NewAPI：

```sh
export NEWAPI_TEST_VALUE='local-test-credential'
curl -s -X PUT "$BASE/api/admin/settings" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d "{\"newapi_host\":\"http://127.0.0.1:3900\",\"newapi_token\":\"$NEWAPI_TEST_VALUE\"}"
```

预期结果：

- `data.newapi_host` 为 `http://127.0.0.1:3900`。
- `data.newapi_token_set` 为 `true`。

### P5. 准备客户端本地目录

```sh
mkdir -p "$WORK/client/scripts"
chmod 700 "$WORK/client" "$WORK/client/scripts"
cat > "$WORK/client/agent.env" <<EOF
KEYHUB_URL=http://127.0.0.1:18080
KEYHUB_TOKEN_FILE=$WORK/client/agent.token
POLL_TIMEOUT_MS=5000
HTTP_TIMEOUT_SECS=10
KEYHUB_SUBSCRIPTIONS='anthropic/console=$WORK/client/scripts/console.sh'
KEYHUB_HOME=$WORK/client/home
RUN_BUDGET_SECS=120
EOF
chmod 600 "$WORK/client/agent.env"
```

创建订阅脚本：

```sh
cat > "$WORK/client/scripts/console.sh" <<'EOF'
#!/bin/sh
set -eu
printf '%s\n' "sk-live-1"
EOF
chmod 700 "$WORK/client/scripts/console.sh"
```

说明：

- 脚本属于当前用户。
- 权限为 `0700`。
- 第一行输出 Key。客户端只读取第一行。
- models 由服务端订阅设置决定。客户端不上报 models。
- 订阅名必须是完整名称，前缀等于客户端 slug。

## 7. 测试用例

说明：

- 以下命令默认在终端 2 执行。
- 代码块共享同一个 shell。不要中途关闭终端。
- 如果重开终端，请重新执行 P4 的 `export` 命令，并重新加载 `CLIENT_TOKEN`、`CLIENT_ID`、`CLIENT_B_TOKEN`、`CLIENT_B_ID`、`BATCH_ID` 和 `SUCCESS_BATCH_ID`。
- 批次创建和轮询都有每分钟限流。连续执行批次或轮询用例时，如遇到 429，等待 60 秒后重试。

用例编号从 `AC-01` 开始。每个用例记录“通过”或“失败”。失败时记录证据。

### AC-01 功能默认关闭

目的：确认主动采集默认关闭。

步骤：

1. 查询设置。

```sh
curl -s "$BASE/api/admin/collect/settings" \
  -H "Authorization: Bearer $ADMIN"
```

2. 调用 Agent 接口。

```sh
curl -s -o "$WORK/ac01.body" -w '%{http_code}' \
  -X POST "$BASE/api/agent/v1/events" \
  -H "Authorization: Bearer any-token" \
  -H 'Content-Type: application/json' \
  -d '{"protocol":2,"action":"poll","timeout_ms":0}'
```

预期结果：

- 设置为 `enabled=false`。
- 其余字段等于文档默认值。
- Agent 接口返回 `404`。
- `$WORK/ac01.body` 为空。
- 管理台“设置”页没有主动采集开关。

### AC-02 启用功能并校验设置

目的：确认 API 启用功能和设置校验。

步骤：

1. 提交合法设置。

```sh
curl -s -X PUT "$BASE/api/admin/collect/settings" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{
    "enabled": true,
    "poll_timeout_ms": 25000,
    "subscription_timeout_ms": 5000,
    "budget_ms": 60000,
    "max_subscriptions_per_job": 8,
    "job_deadline_secs": 180,
    "offline_after_secs": 180,
    "redeliver_after_secs": 120,
    "result_grace_secs": 10
  }'
```

2. 查询设置。

3. 提交非法设置。

```sh
curl -s -w '\nHTTP %{http_code}\n' -X PUT "$BASE/api/admin/collect/settings" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"enabled":true,"poll_timeout_ms":25001,"subscription_timeout_ms":5000,"budget_ms":60000,"max_subscriptions_per_job":8,"job_deadline_secs":180,"offline_after_secs":180,"redeliver_after_secs":120,"result_grace_secs":10}'
```

4. 再次查询设置。

预期结果：

- 合法设置返回 200。`enabled=true`。
- 非法设置返回 400。错误字段为 `collect_poll_timeout_ms`。
- 非法请求不改变已保存的设置。
- Agent 接口现在对错误令牌返回 401，不再返回 404。

### AC-03 创建客户端与一次性令牌

目的：确认客户端创建、令牌显示和列表脱敏。

步骤：

1. 通过 API 创建客户端 A。

```sh
CLIENT_JSON=$(curl -s -X POST "$BASE/api/admin/collect/clients" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"slug":"anthropic","name":"Anthropic"}')
printf '%s\n' "$CLIENT_JSON" | python3 -m json.tool
export CLIENT_ID=$(printf '%s' "$CLIENT_JSON" | python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["client"]["id"])')
export CLIENT_TOKEN=$(printf '%s' "$CLIENT_JSON" | python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["token"])')
printf 'client_id=%s token_length=%s\n' "$CLIENT_ID" "${#CLIENT_TOKEN}"
```

2. 写入令牌文件。

```sh
printf '%s\n' "$CLIENT_TOKEN" > "$WORK/client/agent.token"
chmod 600 "$WORK/client/agent.token"
```

3. 查询客户端列表。

```sh
curl -s "$BASE/api/admin/collect/clients" \
  -H "Authorization: Bearer $ADMIN" > "$WORK/ac03-clients.json"
cat "$WORK/ac03-clients.json"
```

4. 创建重复 slug。

5. 创建非法 slug。

```sh
curl -s -w '\nHTTP %{http_code}\n' -X POST "$BASE/api/admin/collect/clients" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"slug":"Upper","name":"Bad"}'
```

预期结果：

- 创建成功返回 200。
- `data.token` 长度为 64。
- `data.notice` 提示令牌只显示一次。
- `data.client` 不含 `token_hash`。
- 列表响应不含 `token` 或 `token_hash`。
- 重复 slug 返回 409，错误码 `duplicate_record`。
- 非法 slug 返回 400。

### AC-04 客户端编辑、轮换和吊销

目的：确认客户端生命周期。

步骤：

1. 修改名称。

```sh
curl -s -X PATCH "$BASE/api/admin/collect/clients/$CLIENT_ID" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"name":"Anthropic A"}'
```

2. 用 PATCH 设置 revoked。

3. 轮换令牌。先保存旧令牌。

```sh
OLD_TOKEN="$CLIENT_TOKEN"
ROTATE_JSON=$(curl -s -X POST "$BASE/api/admin/collect/clients/$CLIENT_ID/rotate-token" \
  -H "Authorization: Bearer $ADMIN")
export CLIENT_TOKEN=$(printf '%s' "$ROTATE_JSON" | python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["token"])')
printf '%s\n' "$CLIENT_TOKEN" > "$WORK/client/agent.token"
```

4. 用旧令牌调用 `check`。

```sh
curl -s -w '\nHTTP %{http_code}\n' -X POST "$BASE/api/agent/v1/events" \
  -H "Authorization: Bearer $OLD_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"protocol":2,"action":"check"}'
```

5. 用新令牌调用 `check`。

预期结果：

- 修改返回 200。名称已更新。
- PATCH 设置 `revoked` 返回 400。提示使用吊销接口。
- 轮换返回新令牌。新令牌不同于旧令牌。
- 旧令牌返回 401 和 `{"protocol":2,"error":"unauthorized"}`。
- 新令牌返回 200 和 `{"protocol":2,"action":"check","client":{"slug":"anthropic","status":"active"},"subscriptions":[...]}`。

### AC-05 客户端本地检查

目的：确认客户端配置检查和订阅发现。

步骤：

1. 运行检查。

```sh
KEYHUB_AGENT_ENV="$WORK/client/agent.env" sh client/keyhub-collect.sh check
```

2. 把令牌文件权限改为 644，再运行检查。

```sh
chmod 644 "$WORK/client/agent.token"
KEYHUB_AGENT_ENV="$WORK/client/agent.env" sh client/keyhub-collect.sh check
echo "exit=$?"
chmod 600 "$WORK/client/agent.token"
```

3. 使用远程 `http://` 地址。

```sh
sed 's#^KEYHUB_URL=.*#KEYHUB_URL=http://example.com#' \
  "$WORK/client/agent.env" > "$WORK/client/agent-bad.env"
KEYHUB_AGENT_ENV="$WORK/client/agent-bad.env" sh client/keyhub-collect.sh check
echo "exit=$?"
```

4. 使用错误的子命令。

```sh
KEYHUB_AGENT_ENV="$WORK/client/agent.env" sh client/keyhub-collect.sh nope
echo "exit=$?"
```

预期结果：

- 第 1 步输出类似：

```text
client: anthropic active
subscription anthropic/console: available (local: script)
token: file
dependencies: ok
config: ok
```

- 第 2 步退出码为 `2`，提示令牌权限错误。
- 第 3 步退出码为 `2`。客户端不连接远程 `http://`。
- 第 4 步退出码为 `2`。
- `check` 不领取任务。

### AC-06 订阅上报与启用

目的：确认订阅上报、启用和 models 校验。

步骤：

1. 再次运行 `check`，让服务端记录订阅。

2. 查询订阅，并保存订阅 ID。

```sh
curl -s "$BASE/api/admin/collect/clients/$CLIENT_ID/subscriptions" \
  -H "Authorization: Bearer $ADMIN" | python3 -m json.tool
export SUB_ID=$(curl -s "$BASE/api/admin/collect/clients/$CLIENT_ID/subscriptions" \
  -H "Authorization: Bearer $ADMIN" | python3 -c 'import json,sys; print(next(s["id"] for s in json.load(sys.stdin)["data"] if s["name"]=="anthropic/console"))')
```

3. 启用订阅，不设置 models。

```sh
curl -s -w '\nHTTP %{http_code}\n' -X PUT \
  "$BASE/api/admin/collect/clients/$CLIENT_ID/subscriptions/$SUB_ID" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"enabled":true}'
```

4. 启用订阅并设置 models。

```sh
curl -s -X PUT "$BASE/api/admin/collect/clients/$CLIENT_ID/subscriptions/$SUB_ID" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"enabled":true,"models":[" claude-sonnet-4-5 ","claude-sonnet-4-5"]}'
```

5. 再次查询订阅。

预期结果：

- 订阅存在。`name=anthropic/console`。`enabled=false`。`available=true`。
- 不设置 models 的启用返回 400。订阅仍为停用。
- 合法启用返回 200。models 为 `["claude-sonnet-4-5"]`。重复值被去除，空白被去除。

### AC-07 创建批次成功

目的：确认正常批次创建。

步骤：

1. 创建批次。

```sh
BATCH_JSON=$(curl -s -X POST "$BASE/api/admin/collect/batches" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"label":"incident","client_ids":['"$CLIENT_ID"']}')
printf '%s\n' "$BATCH_JSON" | python3 -m json.tool
export BATCH_ID=$(printf '%s' "$BATCH_JSON" | python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["batch"]["id"])')
export SUCCESS_BATCH_ID="$BATCH_ID"
```

2. 查询批次列表和详情。

```sh
curl -s "$BASE/api/admin/collect/batches?limit=50&offset=0" \
  -H "Authorization: Bearer $ADMIN"
curl -s "$BASE/api/admin/collect/batches/$BATCH_ID" \
  -H "Authorization: Bearer $ADMIN" | python3 -m json.tool
```

预期结果：

- 批次状态为 `queued`。
- 创建一个 job。job 状态为 `queued`。
- `clients_total=1`。`clients_skipped=0`。
- 标签为 `incident`。
- 详情中的 job 有 `job_uid` 和 `deadline_at_ms`。
- 权限和审计事件正常。

### AC-08 长轮询领取任务

目的：确认客户端通过长轮询拿到任务并上报结果。

前置：

- 客户端 A 有启用的订阅 `anthropic/console`。
- 客户端 A 有一个 `queued` 批次。

步骤：

1. 执行客户端一次。

```sh
KEYHUB_AGENT_ENV="$WORK/client/agent.env" sh client/keyhub-collect.sh run
echo "exit=$?"
```

2. 查看批次详情。

```sh
curl -s "$BASE/api/admin/collect/batches/$BATCH_ID" \
  -H "Authorization: Bearer $ADMIN" | python3 -m json.tool
```

3. 查看 Key 列表。

```sh
curl -s "$BASE/api/admin/keys?limit=20" \
  -H "Authorization: Bearer $ADMIN" | python3 -m json.tool
```

预期结果：

- 客户端退出码为 `0`。
- 批次状态为 `success`。
- job 状态为 `succeeded`。`attempt=1`。`delivered_at_ms` 和 `finished_at_ms` 不为空。
- 结果项状态为 `success`。
- 结果项的 `key_fingerprint` 长度为 8。它不等于完整 Key。
- Key 列表有 `sk-live-1`。
- Key 的 `subscription` 为 `anthropic/console`。
- Key 的 `models` 为 `["claude-sonnet-4-5"]`。
- Key 状态为 `active`。

### AC-09 无任务时返回 IDLE

目的：确认空闲轮询。

步骤：

```sh
KEYHUB_AGENT_ENV="$WORK/client/agent.env" sh client/keyhub-collect.sh run
echo "exit=$?"
```

预期结果：

- 客户端最多等待 `POLL_TIMEOUT_MS`。
- 退出码为 `0`。
- 不上报结果。
- 服务端日志显示空闲轮询。

### AC-10 批次跳过原因

目的：确认跳过规则。

准备：

1. 创建客户端 B，并保存令牌。

```sh
CLIENT_B_JSON=$(curl -s -X POST "$BASE/api/admin/collect/clients" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"slug":"cli_b","name":"Linux box"}')
export CLIENT_B_ID=$(printf '%s' "$CLIENT_B_JSON" | python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["client"]["id"])')
export CLIENT_B_TOKEN=$(printf '%s' "$CLIENT_B_JSON" | python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["token"])')
```

2. 让客户端 B 上报订阅。不要启用订阅。

```sh
curl -s -X POST "$BASE/api/agent/v1/events" \
  -H "Authorization: Bearer $CLIENT_B_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"protocol":2,"action":"poll","timeout_ms":0,"subscriptions":["cli_b/console"]}'
```

步骤：

1. 创建多客户端批次。

```sh
curl -s -X POST "$BASE/api/admin/collect/batches" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"label":"skip-check","client_ids":['"$CLIENT_ID"','"$CLIENT_B_ID"',999]}' | python3 -m json.tool
```

2. 运行客户端 A，完成第 1 步创建的 job。让客户端 A 空闲。

```sh
KEYHUB_AGENT_ENV="$WORK/client/agent.env" sh client/keyhub-collect.sh run
```

3. 只用客户端 B 创建批次。

4. 停用客户端 B，再次创建批次。

5. 重新启用客户端 B。

```sh
curl -s -X PATCH "$BASE/api/admin/collect/clients/$CLIENT_B_ID" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"status":"active"}'
```

6. 对客户端 A 连续创建两个批次，不执行客户端。

7. 运行客户端，完成第 6 步创建的批次。避免留下活动任务。

```sh
KEYHUB_AGENT_ENV="$WORK/client/agent.env" sh client/keyhub-collect.sh run
```

预期结果：

- 第 1 步创建一个 job。客户端为 A。客户端 B 的跳过原因是 `no_subscriptions`。不存在 ID 的跳过原因是 `not_found`。
- 第 2 步后，客户端 A 的 job 状态为 `succeeded`。批次状态为 `partial`，因为有跳过的客户端。
- 第 3 步没有 job。批次状态为 `failed`。备注为 `no_eligible_clients`。
- 第 4 步跳过原因为 `disabled`。批次状态为 `failed`。
- 第 5 步返回 200。客户端 B 状态恢复为 `active`。
- 第 6 步第一个批次创建 job。第二个批次跳过原因为 `busy`。
- 第 7 步后，第 6 步的第一个批次状态为 `success`。

### AC-11 批次创建限流

目的：确认每分钟 10 次的限制。

步骤：

1. 如 60 秒内创建过批次，先等待 60 秒。

```sh
python3 -c 'import time; time.sleep(60)'
```

2. 连续创建 11 个批次。

```sh
for i in $(seq 1 11); do
  code=$(curl -s -o "$WORK/ac11-$i.json" -w '%{http_code}' \
    -X POST "$BASE/api/admin/collect/batches" \
    -H "Authorization: Bearer $ADMIN" \
    -H 'Content-Type: application/json' \
    -d '{"label":"rate","client_ids":['"$CLIENT_ID"']}')
  echo "$i $code"
done
```

2. 运行客户端，完成第 1 个批次。避免留下活动任务。

```sh
KEYHUB_AGENT_ENV="$WORK/client/agent.env" sh client/keyhub-collect.sh run
```

预期结果：

- 第 1 到 10 次返回 200。
- 第 11 次返回 429。
- 第 11 次响应错误码为 `rate_limited`。
- 第 1 个批次有 job。第 2 到 10 个批次因 `busy` 跳过。
- 第 2 步后，第 1 个批次状态为 `success`。

### AC-12 `check` 不领取任务

目的：确认 `check` 只查询状态。

前置：AC-11 刚结束。先等待 60 秒，让批次创建限流过期。

```sh
python3 -c 'import time; time.sleep(60)'
```

步骤：

1. 创建一个新批次。

```sh
BATCH_JSON=$(curl -s -X POST "$BASE/api/admin/collect/batches" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"label":"check-no-claim","client_ids":['"$CLIENT_ID"']}')
export BATCH_ID=$(printf '%s' "$BATCH_JSON" | python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["batch"]["id"])')
```

2. 运行 `check`。

```sh
KEYHUB_AGENT_ENV="$WORK/client/agent.env" sh client/keyhub-collect.sh check
```

3. 查询批次详情。

```sh
curl -s "$BASE/api/admin/collect/batches/$BATCH_ID" \
  -H "Authorization: Bearer $ADMIN" | python3 -m json.tool
```

4. 运行客户端，完成该批次。避免留下活动任务。

```sh
KEYHUB_AGENT_ENV="$WORK/client/agent.env" sh client/keyhub-collect.sh run
```

预期结果：

- `check` 退出码为 `0`。
- job 状态仍为 `queued`。
- job 的 `attempt` 仍为 0。
- 第 4 步后批次状态为 `success`。

### AC-13 结果幂等

目的：确认重复提交不重复写入 Key 历史。

前置：

- 已有一个成功的 job。可从批次详情读取 `job_uid`。

步骤：

1. 构造结果请求。

```sh
export JOB_UID=$(curl -s "$BASE/api/admin/collect/batches/$BATCH_ID" \
  -H "Authorization: Bearer $ADMIN" | python3 -c 'import json,sys; d=json.load(sys.stdin)["data"]; print(d["jobs"][0]["job"]["job_uid"])')
printf '{"protocol":2,"job_uid":"%s","items":[{"subscription":"anthropic/console","status":"ok","key":"%s"}]}' "$JOB_UID" "sk-live-1" > "$WORK/result.body"
```

2. 再次提交同一结果。

```sh
curl -s -w '\nHTTP %{http_code}\n' -X POST "$BASE/api/agent/v1/send" \
  -H "Authorization: Bearer $CLIENT_TOKEN" \
  -H 'Content-Type: application/json' \
  --data-binary @"$WORK/result.body"
```

3. 查询 Key 历史和 Key 数量。

预期结果：

- 返回 200 或等价的成功响应。
- 不新增 active Key。
- 不新增重复的历史记录。
- Key 仍为 `active`。

### AC-14 订阅失败码

目的：确认客户端上报订阅错误。

准备：为每个子用例创建一个订阅脚本，并在 `agent.env` 的 `KEYHUB_SUBSCRIPTIONS` 中添加 `anthropic/<订阅名>=<脚本路径>`。脚本权限为 `0700`。

| 子用例 | 脚本行为 | 期望结果项 |
| --- | --- | --- |
| 命令失败 | `exit 1` | `command_failed` |
| 格式错误 | 输出 3 行非空内容 | `multiple_keys` |
| 格式错误 | `exit 2` | `bad_format` |
| 超时 | `sleep 10` | `timeout` |
| 无权限 | 权限 `0755` | `permission_denied` |
| 命令不存在 | `exit 127` | `not_found` |
| 输出过大 | 输出超过 4 KiB | `too_large` |

步骤：

1. 启用对应订阅，并设置 models。
2. 创建批次。
3. 运行客户端。
4. 查看批次详情和结果项。
5. 停用该订阅。只保留 `anthropic/console` 为启用状态。

```sh
curl -s -X PUT "$BASE/api/admin/collect/clients/$CLIENT_ID/subscriptions/<subscription_id>" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"enabled":false}'
```

预期结果：

- 客户端退出码为 `4`。
- 结果项状态为 `failed`。
- `error_code` 等于表中值。
- 批次状态为 `failed` 或 `partial`。
- 服务端不写入失败订阅的 Key。

### AC-15 客户端不再上报 models

目的：确认服务端模型权威。

说明：当前客户端结果只包含订阅名、状态和 Key，不上报 models。服务端订阅的 models 决定 Key 的模型。AC-08 已检查 Key 的 models 等于服务端值。此用例不再单独执行。

### AC-16 跨客户端结果被拒绝

目的：确认客户端不能提交其他客户端的结果。

前置：

- 客户端 B 已创建，令牌在 `$CLIENT_B_TOKEN`。准备步骤见 AC-10。
- 客户端 B 处于 `active`，订阅未启用。
- 客户端 A 没有活动的 job。

步骤：

1. 创建一个批次，用客户端 A 领取 job。

```sh
AC16_BATCH=$(curl -s -X POST "$BASE/api/admin/collect/batches" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"label":"cross-client","client_ids":['"$CLIENT_ID"']}')
export AC16_BATCH_ID=$(printf '%s' "$AC16_BATCH" | python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["batch"]["id"])')
curl -s -X POST "$BASE/api/agent/v1/events" \
  -H "Authorization: Bearer $CLIENT_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"protocol":2,"action":"poll","timeout_ms":0,"subscriptions":["anthropic/console"]}' > "$WORK/ac16-poll.txt"
cat "$WORK/ac16-poll.txt"
```

2. 从响应中取 `job_uid`。

3. 用客户端 B 的令牌提交该结果。

```sh
export JOB_UID_B=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["job_uid"])' "$WORK/ac16-poll.txt")
printf '{"protocol":2,"job_uid":"%s","items":[{"subscription":"anthropic/console","status":"ok","key":"sk-live-2"}]}' "$JOB_UID_B" > "$WORK/ac16-result.body"
curl -s -w '\nHTTP %{http_code}\n' -X POST "$BASE/api/agent/v1/send" \
  -H "Authorization: Bearer $CLIENT_B_TOKEN" \
  -H 'Content-Type: application/json' \
  --data-binary @"$WORK/ac16-result.body"
```

预期结果：

- 第 1 步返回 `COLLECT`。
- 第 3 步返回 400。
- 错误码为 `bad_request`。
- 不写入 `sk-live-2`。
- 客户端 A 的 job 保持 `delivered`。

4. 用客户端 A 的令牌提交合法结果，让该 job 完成。Key 仍为 `sk-live-1`。

```sh
printf '{"protocol":2,"job_uid":"%s","items":[{"subscription":"anthropic/console","status":"ok","key":"%s"}]}' "$JOB_UID_B" "sk-live-1" > "$WORK/ac16-cleanup.body"
curl -s -w '\nHTTP %{http_code}\n' -X POST "$BASE/api/agent/v1/send" \
  -H "Authorization: Bearer $CLIENT_TOKEN" \
  -H 'Content-Type: application/json' \
  --data-binary @"$WORK/ac16-cleanup.body"
```

预期结果补充：

- 第 4 步返回 200。
- 客户端 A 的 job 状态变为 `succeeded`。
- active Key 仍为 `sk-live-1`。

### AC-17 推送成功路径

目的：确认批次推送复用授权和预览。

前置：

- 已有成功的批次。
- 已采集 `sk-live-1`。
- `sk-live-1` 的模型为 `claude-sonnet-4-5`。

步骤：

1. 创建规则。

```sh
curl -s -X POST "$BASE/api/admin/rules" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"subscription":"anthropic/console","model":"claude-sonnet-4-5","channel_id":1,"key_mode":"replace"}'
```

2. 查看预览。

```sh
curl -s "$BASE/api/admin/push/preview" \
  -H "Authorization: Bearer $ADMIN" | python3 -m json.tool
```

3. 授权渠道。

```sh
curl -s -X PUT "$BASE/api/admin/channels/1/approval" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"expected_host":"http://127.0.0.1:3900","expected_key_mode":"replace"}'
```

4. 推送批次。

```sh
curl -s -X POST "$BASE/api/admin/collect/batches/$BATCH_ID/push" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"confirm_partial":false}' | python3 -m json.tool
```

5. 查看 Mock NewAPI 收到的 PUT。

```sh
cat "$WORK/newapi-puts.log"
```

6. 查询批次详情。

预期结果：

- 预览包含渠道 1。
- 渠道 1 的 `matching_key_count` 大于 0。
- 授权返回 200。
- 推送返回 200。`run.status` 为成功或等价成功状态。
- Mock 日志包含一条 PUT。
- PUT 正文包含 `sk-live-1`。
- PUT 正文的 `key_mode` 为 `replace`。
- 批次详情的 `push_run_id` 不为空。
- 审计事件包含 `batch_pushed`。

### AC-18 推送全部 active Key

目的：确认选项 A：批次推送不按批次过滤 Key。

准备：

- 已有一条规则：订阅 `anthropic/console` → 渠道 1。
- 新订阅 `direct` 也有规则 → 渠道 1。
- 新订阅的 Key 不在任何采集批次中。

步骤：

1. 增加规则。

```sh
curl -s -X POST "$BASE/api/admin/rules" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"subscription":"direct","model":"gpt-4o","channel_id":1,"key_mode":"append"}'
```

2. 通过现有 ingest 接口写入直接 Key。

```sh
INGEST_TOKEN=$(curl -s "$BASE/api/admin/settings" \
  -H "Authorization: Bearer $ADMIN" | python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["ingest_token"])')
curl -s -X POST "$BASE/api/v1/keys" \
  -H "Authorization: Bearer $INGEST_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"key":"sk-direct","subscription":"direct","model":["gpt-4o"]}'
```

3. 清空 Mock 日志。

```sh
: > "$WORK/newapi-puts.log"
```

4. 再次推送成功批次。

```sh
curl -s -X POST "$BASE/api/admin/collect/batches/$SUCCESS_BATCH_ID/push" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"confirm_partial":false}' | python3 -m json.tool
```

5. 查看 Mock PUT 日志。

```sh
cat "$WORK/newapi-puts.log"
```

预期结果：

- 推送正文同时包含 `sk-live-1` 和 `sk-direct`。
- 批次只采集了 `sk-live-1`，但推送仍包含全部 active Key。

### AC-19 部分成功批次需要确认

目的：确认部分成功批次的确认门槛。

准备：

1. 为客户端 B 创建独立配置目录。订阅脚本返回失败。

```sh
mkdir -p "$WORK/client-b/scripts"
chmod 700 "$WORK/client-b" "$WORK/client-b/scripts"
cat > "$WORK/client-b/agent.env" <<EOF
KEYHUB_URL=http://127.0.0.1:18080
KEYHUB_TOKEN_FILE=$WORK/client-b/agent.token
POLL_TIMEOUT_MS=5000
HTTP_TIMEOUT_SECS=10
KEYHUB_SUBSCRIPTIONS='cli_b/console=$WORK/client-b/scripts/console.sh'
KEYHUB_HOME=$WORK/client-b/home
RUN_BUDGET_SECS=120
EOF
printf '%s\n' "$CLIENT_B_TOKEN" > "$WORK/client-b/agent.token"
chmod 600 "$WORK/client-b/agent.env" "$WORK/client-b/agent.token"
cat > "$WORK/client-b/scripts/console.sh" <<'EOF'
#!/bin/sh
exit 1
EOF
chmod 700 "$WORK/client-b/scripts/console.sh"
```

2. 让客户端 B 上报订阅，并启用订阅。

```sh
KEYHUB_AGENT_ENV="$WORK/client-b/agent.env" sh client/keyhub-collect.sh check
export CLIENT_B_SUB_ID=$(curl -s "$BASE/api/admin/collect/clients/$CLIENT_B_ID/subscriptions" \
  -H "Authorization: Bearer $ADMIN" | python3 -c 'import json,sys; print(next(s["id"] for s in json.load(sys.stdin)["data"] if s["name"]=="cli_b/console"))')
curl -s -X PUT "$BASE/api/admin/collect/clients/$CLIENT_B_ID/subscriptions/$CLIENT_B_SUB_ID" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"enabled":true,"models":["claude-sonnet-4-5"]}'
```

3. 创建包含 A 和 B 的批次，并更新 `BATCH_ID`。

```sh
BATCH_JSON=$(curl -s -X POST "$BASE/api/admin/collect/batches" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"label":"partial","client_ids":['"$CLIENT_ID"','"$CLIENT_B_ID"']}')
export BATCH_ID=$(printf '%s' "$BATCH_JSON" | python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["batch"]["id"])')
printf '%s\n' "$BATCH_JSON" | python3 -m json.tool
```

4. 运行两个客户端。

```sh
KEYHUB_AGENT_ENV="$WORK/client/agent.env" sh client/keyhub-collect.sh run
echo "A exit=$?"
KEYHUB_AGENT_ENV="$WORK/client-b/agent.env" sh client/keyhub-collect.sh run
echo "B exit=$?"
```

步骤：

1. 查询批次详情。确认状态为 `partial`。

2. 直接推送，不带确认。

```sh
curl -s -w '\nHTTP %{http_code}\n' -X POST \
  "$BASE/api/admin/collect/batches/$BATCH_ID/push" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{}'
```

3. 带确认推送。

```sh
curl -s -X POST "$BASE/api/admin/collect/batches/$BATCH_ID/push" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"confirm_partial":true}' | python3 -m json.tool
```

4. 在界面上重复步骤 2 和 3。

预期结果：

- 客户端 A 退出码为 `0`。
- 客户端 B 退出码为 `4`。
- 批次状态为 `partial`。
- 步骤 2 返回 409。错误码为 `confirm_partial_required`。
- 步骤 2 不创建推送记录。`push_run_id` 仍为空。
- 步骤 3 返回 200。
- 界面显示确认复选框。复选框未选中时“确认推送”按钮不可用。
- 选中后才能推送。

### AC-20 重试失败客户端

目的：确认重试批次。

前置：

- 存在 `partial` 批次。使用 AC-19 的批次。
- 批次至少有一个 `failed` job。

步骤：

1. 重试。

```sh
RETRY_JSON=$(curl -s -X POST "$BASE/api/admin/collect/batches/$BATCH_ID/retry" \
  -H "Authorization: Bearer $ADMIN")
printf '%s\n' "$RETRY_JSON" | python3 -m json.tool
export CHILD_BATCH_ID=$(printf '%s' "$RETRY_JSON" | python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["batch"]["id"])')
```

2. 查询子批次。

```sh
curl -s "$BASE/api/admin/collect/batches/$CHILD_BATCH_ID" \
  -H "Authorization: Bearer $ADMIN" | python3 -m json.tool
```

3. 把客户端 B 的订阅脚本改为成功。运行客户端 B，完成子批次。

```sh
cat > "$WORK/client-b/scripts/console.sh" <<'EOF'
#!/bin/sh
set -eu
printf '%s\n' "sk-live-2"
EOF
chmod 700 "$WORK/client-b/scripts/console.sh"
KEYHUB_AGENT_ENV="$WORK/client-b/agent.env" sh client/keyhub-collect.sh run
echo "B exit=$?"
```

预期结果：

- 返回 200。
- 子批次的 `trigger` 为 `retry`。
- 子批次的 `parent_batch_id` 等于原批次 ID。
- 子批次只包含失败的客户端 B。
- 子批次 job 状态为 `queued`。
- 运行客户端 B 后，子批次状态为 `success`。
- 审计事件包含 `batch_retried`。

4. 对一个全部成功的批次发起重试，验证没有可重试客户端。

```sh
curl -s -w '\nHTTP %{http_code}\n' -X POST \
  "$BASE/api/admin/collect/batches/$SUCCESS_BATCH_ID/retry" \
  -H "Authorization: Bearer $ADMIN"
```

预期结果补充：

- 第 4 步返回 409。错误码为 `no_retryable_clients`。
- 说明：原部分成功批次的失败 job 仍是 `failed`。再次重试原批次会再创建一个子批次。验证 409 必须使用全部成功的批次。

### AC-21 取消批次

目的：确认取消。

步骤：

1. 创建一个批次，不运行客户端。

```sh
BATCH_JSON=$(curl -s -X POST "$BASE/api/admin/collect/batches" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"label":"cancel-me","client_ids":['"$CLIENT_ID"']}')
export BATCH_ID=$(printf '%s' "$BATCH_JSON" | python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["batch"]["id"])')
```

2. 取消批次。

```sh
curl -s -X POST "$BASE/api/admin/collect/batches/$BATCH_ID/cancel" \
  -H "Authorization: Bearer $ADMIN" | python3 -m json.tool
```

3. 运行客户端。

4. 对已完成的批次再次取消。

预期结果：

- 取消返回 200。
- 批次状态为 `canceled`。
- job 状态为 `canceled`。
- 后续客户端轮询返回 `IDLE`。
- 已完成批次再次取消返回 409。错误码为 `batch_not_cancelable`。

### AC-22 任务过期

目的：确认截止时间和宽限期。

前置：

- 不运行客户端。

步骤：

1. 把设置改为较短的截止时间。最小值是 60 秒。

```sh
curl -s -X PUT "$BASE/api/admin/collect/settings" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"enabled":true,"poll_timeout_ms":25000,"subscription_timeout_ms":5000,"budget_ms":60000,"max_subscriptions_per_job":8,"job_deadline_secs":60,"offline_after_secs":180,"redeliver_after_secs":120,"result_grace_secs":0}'
```

2. 创建批次，并更新 `BATCH_ID`。

```sh
BATCH_JSON=$(curl -s -X POST "$BASE/api/admin/collect/batches" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"label":"expiry","client_ids":['"$CLIENT_ID"']}')
export BATCH_ID=$(printf '%s' "$BATCH_JSON" | python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["batch"]["id"])')
```

3. 等待超过 60 秒。后台进程每 1 秒检查一次。

4. 查询批次详情。

5. 用过期 job 提交结果（可选）。

预期结果：

- job 状态变为 `expired`。
- 批次状态为 `failed`。
- `finished_at_ms` 不为空。
- 过期后的结果提交返回 200。服务端按幂等处理终态任务。
- 不写入 Key。

说明：`job_expired` 返回 400 只发生在 job 仍为 `delivered`、已超过 deadline 和 grace、但后台尚未标记 `expired` 的短窗口。自动化测试覆盖该路径。

手动验证 `job_expired`（可选）：

1. 创建一个批次，用 curl 领取任务，得到 `JOB_UID`。
2. 直接把截止时间改为过去。

```sh
python3 - "$WORK/keyhub.db" "$JOB_UID" <<'PY'
import sqlite3, sys
db = sqlite3.connect(sys.argv[1])
db.execute("UPDATE collect_jobs SET deadline_at_ms = 0 WHERE job_uid = ?", (sys.argv[2],))
db.commit()
print("updated", db.total_changes)
PY
```

3. 立即用客户端令牌提交结果。

预期结果：

- 返回 400。错误码为 `job_expired`。
- 不写入 Key。

测试后恢复默认设置：`job_deadline_secs=180`，`result_grace_secs=10`。

### AC-23 服务重启恢复

目的：确认已投递但未完成的任务在重启后失败。

准备：

1. 创建批次，并更新 `BATCH_ID`。

```sh
BATCH_JSON=$(curl -s -X POST "$BASE/api/admin/collect/batches" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"label":"restart","client_ids":['"$CLIENT_ID"']}')
export BATCH_ID=$(printf '%s' "$BATCH_JSON" | python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["batch"]["id"])')
```

2. 用 curl 领取任务，但不提交结果。

步骤：

1. 领取任务。

```sh
curl -s -X POST "$BASE/api/agent/v1/events" \
  -H "Authorization: Bearer $CLIENT_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"protocol":2,"action":"poll","timeout_ms":0,"subscriptions":["anthropic/console"]}' > "$WORK/ac23-poll.txt"
cat "$WORK/ac23-poll.txt"
```

2. 停止服务。

```sh
kill "$(cat "$WORK/keyhub.pid")"
sleep 1
```

3. 用同一数据库启动服务。重复 P3 的启动命令。

4. 查询批次详情。

预期结果：

- job 在重启前为 `delivered`。
- 重启后 job 状态为 `failed`。
- `error_code` 为 `server_restart`。
- 批次状态按剩余 job 重新计算。

### AC-24 协议、鉴权和限流错误

目的：确认 Agent 接口的错误处理。

按顺序执行。每条命令记录 HTTP 状态和响应正文。

| 编号 | 请求 | 期望 |
| --- | --- | --- |
| AC-24a | 无令牌 `POST /api/agent/v1/events` | 401，JSON 错误码 `unauthorized` |
| AC-24b | 错误令牌 | 401，JSON 错误码 `unauthorized` |
| AC-24c | 已吊销客户端令牌 | 401，JSON 错误码 `unauthorized` |
| AC-24d | 已停用客户端令牌 | 403，JSON 错误码 `disabled` |
| AC-24e | 请求使用 `protocol:1` | 426，JSON 错误码 `protocol_unsupported` |
| AC-24f | 请求体为 `nope` | 400，JSON 错误码 `bad_request` |
| AC-24g | 轮询请求体超过 8 KiB | 413，JSON 错误码 `bad_request` |
| AC-24h | 结果请求体超过 128 KiB | 413，JSON 错误码 `bad_request` |
| AC-24i | 同一客户端同时两个轮询 | 第二个返回 409，JSON 错误码 `already_polling` |
| AC-24j | 一分钟内第 21 次轮询 | 429，JSON 错误码 `bad_request` |
| AC-24k | 提交未知订阅的结果 | 400，JSON 错误码 `unexpected_subscription` |
| AC-24l | 一分钟内第 61 次直接上报 | 429，JSON 错误码 `bad_request` |

命令示例：

```sh
curl -s -w '\nHTTP %{http_code}\n' -X POST "$BASE/api/agent/v1/events" \
  -H "Authorization: Bearer $CLIENT_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"protocol":1,"action":"poll","timeout_ms":0}'
```

并发轮询示例：

```sh
curl -s -X POST "$BASE/api/agent/v1/events" \
  -H "Authorization: Bearer $CLIENT_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"protocol":2,"action":"poll","timeout_ms":5000}' > "$WORK/poll-a.out" &
POLL_PID=$!
sleep 0.5
curl -s -w '\nHTTP %{http_code}\n' -X POST "$BASE/api/agent/v1/events" \
  -H "Authorization: Bearer $CLIENT_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"protocol":2,"action":"poll","timeout_ms":5000}'
wait "$POLL_PID"
```

吊销和停用示例：

```sh
# AC-24c：吊销客户端 B，然后用 B 的令牌请求。
curl -s -X POST "$BASE/api/admin/collect/clients/$CLIENT_B_ID/revoke" \
  -H "Authorization: Bearer $ADMIN"
curl -s -w '\nHTTP %{http_code}\n' -X POST "$BASE/api/agent/v1/events" \
  -H "Authorization: Bearer $CLIENT_B_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"protocol":2,"action":"poll","timeout_ms":0}'

# AC-24d：停用客户端 A，然后用 A 的令牌请求。完成后重新启用。
curl -s -X PATCH "$BASE/api/admin/collect/clients/$CLIENT_ID" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"status":"disabled"}'
curl -s -w '\nHTTP %{http_code}\n' -X POST "$BASE/api/agent/v1/events" \
  -H "Authorization: Bearer $CLIENT_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"protocol":2,"action":"poll","timeout_ms":0}'
curl -s -X PATCH "$BASE/api/admin/collect/clients/$CLIENT_ID" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"status":"active"}'
```

请求体上限示例：

```sh
# AC-24g：轮询体超过 8 KiB。
python3 - "$WORK/ac24-poll.body" <<'PY'
import sys
path = sys.argv[1]
with open(path, "w", encoding="utf-8") as handle:
    handle.write('{"protocol":2,"action":"poll","timeout_ms":0,"subscriptions":["')
    handle.write("x" * 9000)
    handle.write('"]}')
PY
curl -s -w '\nHTTP %{http_code}\n' -X POST "$BASE/api/agent/v1/events" \
  -H "Authorization: Bearer $CLIENT_TOKEN" \
  -H 'Content-Type: application/json' \
  --data-binary @"$WORK/ac24-poll.body"

# AC-24h：结果体超过 128 KiB。
python3 - "$WORK/ac24-send.body" <<'PY'
import sys
path = sys.argv[1]
with open(path, "w", encoding="utf-8") as handle:
    handle.write("x" * 140000)
PY
curl -s -w '\nHTTP %{http_code}\n' -X POST "$BASE/api/agent/v1/send" \
  -H "Authorization: Bearer $CLIENT_TOKEN" \
  -H 'Content-Type: application/json' \
  --data-binary @"$WORK/ac24-send.body"
```

未知订阅示例：

```sh
# 先创建一个批次，并用 curl 领取任务。
UNKNOWN_BATCH=$(curl -s -X POST "$BASE/api/admin/collect/batches" \
  -H "Authorization: Bearer $ADMIN" \
  -H 'Content-Type: application/json' \
  -d '{"client_ids":['"$CLIENT_ID"']}')
UNKNOWN_BATCH_ID=$(printf '%s' "$UNKNOWN_BATCH" | python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["batch"]["id"])')
curl -s -X POST "$BASE/api/agent/v1/events" \
  -H "Authorization: Bearer $CLIENT_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"protocol":2,"action":"poll","timeout_ms":0,"subscriptions":["anthropic/console"]}' > "$WORK/ac24k-poll.txt"
UNKNOWN_UID=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["job_uid"])' "$WORK/ac24k-poll.txt")
printf '{"protocol":2,"job_uid":"%s","items":[{"subscription":"anthropic/ghost","status":"ok","key":"sk-ghost"}]}' "$UNKNOWN_UID" > "$WORK/ac24k.body"
curl -s -w '\nHTTP %{http_code}\n' -X POST "$BASE/api/agent/v1/send" \
  -H "Authorization: Bearer $CLIENT_TOKEN" \
  -H 'Content-Type: application/json' \
  --data-binary @"$WORK/ac24k.body"

# 用合法订阅完成该 job，避免留下已投递任务。
printf '{"protocol":2,"job_uid":"%s","items":[{"subscription":"anthropic/console","status":"ok","key":"%s"}]}' "$UNKNOWN_UID" "sk-live-1" > "$WORK/ac24k-ok.body"
curl -s -w '\nHTTP %{http_code}\n' -X POST "$BASE/api/agent/v1/send" \
  -H "Authorization: Bearer $CLIENT_TOKEN" \
  -H 'Content-Type: application/json' \
  --data-binary @"$WORK/ac24k-ok.body"
```

轮询限流示例：

```sh
# 先等待 60 秒，让此前的轮询计数过期。
sleep 60
# AC-24j：前 20 次成功，第 21 次返回 429。
for i in $(seq 1 21); do
  code=$(curl -s -o "$WORK/ac24j-$i.out" -w '%{http_code}' \
    -X POST "$BASE/api/agent/v1/events" \
    -H "Authorization: Bearer $CLIENT_TOKEN" \
    -H 'Content-Type: application/json' \
    -d '{"protocol":2,"action":"poll","timeout_ms":0}')
  echo "$i $code"
done
```

直接上报限流示例：

```sh
# AC-24l：前 60 次成功，第 61 次返回 429。
for i in $(seq 1 61); do
  code=$(curl -s -o "$WORK/ac24l-$i.out" -w '%{http_code}' \
    -X POST "$BASE/api/agent/v1/report" \
    -H "Authorization: Bearer $CLIENT_TOKEN" \
    -H 'Content-Type: application/json' \
    -d '{"protocol":2,"subscription":"anthropic/console","key":"sk-live-1"}')
  echo "$i $code"
done
```

说明：轮询限流在内存中。等待 60 秒或重启服务后重置。

预期结果：

- 所有状态码和错误码与表中一致。
- 协议错误不改变客户端状态。
- 限流请求不改变客户端状态。
- 被吊销客户端不能恢复。被停用客户端应重新启用。

### AC-25 审计脱敏

目的：确认完整 Key 和令牌不进入审计。

步骤：

1. 查询事件。

```sh
curl -s "$BASE/api/admin/collect/events?limit=200" \
  -H "Authorization: Bearer $ADMIN" > "$WORK/ac25-events.json"
```

2. 在事件、批次详情和客户端列表中搜索完整 Key 和令牌。

```sh
grep -F "sk-live-1" "$WORK/ac25-events.json" && echo "LEAK" || echo "events clean"
grep -F "$CLIENT_TOKEN" "$WORK/ac25-events.json" && echo "LEAK" || echo "token clean"
curl -s "$BASE/api/admin/collect/batches/$SUCCESS_BATCH_ID" \
  -H "Authorization: Bearer $ADMIN" > "$WORK/ac25-batch.json"
grep -F "sk-live-1" "$WORK/ac25-batch.json" && echo "LEAK" || echo "batch clean"
curl -s "$BASE/api/admin/collect/clients" \
  -H "Authorization: Bearer $ADMIN" > "$WORK/ac25-clients.json"
grep -E "token|token_hash" "$WORK/ac25-clients.json" && echo "LEAK" || echo "clients clean"
```

预期结果：

- 事件中没有完整 Key。
- 事件中没有客户端令牌。
- 批次详情中没有完整 Key。
- 任务项只有 8 字符指纹。
- 客户端列表中没有令牌或哈希。

### AC-26 管理台界面

目的：确认新界面可用，且状态和操作正确。

步骤：

1. 打开 `http://127.0.0.1:18080/`，用管理员令牌登录。
2. 打开“采集客户端”。
3. 点击“新增客户端”。
4. 填写 slug `cli_ui` 和名称 `UI client`。
5. 点击“创建”。
6. 立即关闭创建弹窗。
7. 检查令牌弹窗。
8. 刷新页面，再打开客户端列表。
9. 打开客户端详情。
10. 打开“采集批次”。
11. 创建批次，选择一个客户端。
12. 打开批次详情。
13. 检查“推送”按钮状态。

预期结果：

- 设置页有“采集客户端”开关和三个默认值。
- 采集设置区显示“采集最长等待时间”公式。默认显示 191 秒。
- 点击“为什么范围是这样？”显示三个参数范围的原因。
- 结果等待时限输入 59 并保存时，该字段显示错误并获得焦点。
- 三个时间字段同时清空并保存时，三个字段都显示错误，焦点落在第一个字段。输入有效值后错误清除。
- 新增批次和定时采集表单显示最长等待行。修改结果等待时限时，数字随之更新。
- 客户端列表显示名称、slug、状态、版本、最近上报。
- 创建后弹出一次性令牌对话框。
- 关闭创建弹窗后，令牌对话框仍出现。
- 令牌不能再次查看。
- 客户端详情显示信息、编辑表单、订阅表格。
- 订阅表格显示完整订阅名、客户端上报状态、可用、启用和 models。
- 已吊销客户端没有“轮换令牌”和“吊销”按钮。状态选择不可用。
- 批次页有“新增批次”面板。客户端复选框按状态禁用。
- 批次创建后显示任务数和跳过数。
- 批次列表显示批次号、标签、触发方式、状态、计数、创建时间、开始时间、完成时间和推送记录号。
- 批次列表每页显示 20 个批次。有批次但少于 20 个时，表尾显示“第 1 / 1 页”，两个翻页按钮不可用。
- 定时采集行以“立即运行”为主要操作。“新增定时采集”使用次要按钮样式。
- 批次详情在 `queued` 或 `running` 时每 3 秒自动刷新。
- 批次详情按状态显示“重试失败客户端”（`failed`、`expired` 或 `partial`）、“取消批次”“推送到 NewAPI”。
- 推送前显示预览。`partial` 批次显示确认复选框。

### AC-27 数据库版本

目的：确认 v4 迁移。

步骤：

```sh
python3 - "$WORK/keyhub.db" <<'PY'
import sqlite3, sys
db = sqlite3.connect(sys.argv[1])
print(db.execute("PRAGMA user_version").fetchone()[0])
for row in db.execute("SELECT name FROM sqlite_master WHERE type='table' AND name LIKE 'collect_%' ORDER BY name"):
    print(row[0])
PY
```

预期结果：

- 版本为 `4`。
- 存在以下表：`collect_clients`、`collect_subscriptions`、`collect_batches`、`collect_jobs`、`collect_job_items`、`collect_events`、`collect_schedules`、`collect_batch_schedules`。
- 旧数据表仍存在：`api_keys`、`channel_rules`、`push_runs`。

### AC-28 合并后回归

目的：确认合并 main 后既有功能正常。

| 编号 | 检查 | 期望 |
| --- | --- | --- |
| AC-28a | 直接 ingest：`POST /api/v1/keys` | 200。Key 可见。 |
| AC-28b | Key 就地编辑：`PUT /api/admin/keys/{id}` | 200。Key 值更新。 |
| AC-28c | 批量规则：`POST /api/admin/rules/batch` | 每个 model 一条规则。请求内的重复 model 自动去重。`skipped` 只报告数据库中已存在的 model。 |
| AC-28d | 推送历史保留：设置页“推送历史保留” | 可保存。显示当前条数和数据库大小。 |
| AC-28e | 立即清理：`POST /api/admin/runs/prune` | 返回清理结果。 |
| AC-28f | 管理台深色和浅色主题 | 可切换。主要页面可读。 |

## 8. 通过标准

满足以下条件时，本次测试通过：

- 所有 `AC-01` 到 `AC-27` 用例通过。
- `AC-28` 中至少 5 项通过。
- 推送路径在 Mock NewAPI 中收到正确的 Key。
- 审计中无完整 Key 和令牌。
- 无阻断级缺陷。

缺陷等级：

| 等级 | 定义 | 例子 |
| --- | --- | --- |
| 阻断 | 主流程无法完成 | 客户端无法领取任务；结果无法入库；推送失败 |
| 严重 | 数据错误或安全问题 | 跨客户端写入；审计泄露 Key；批次状态错误 |
| 一般 | 部分功能异常 | 跳过原因错误；重试范围错误；界面操作失败 |
| 轻微 | 显示或文案问题 | 文案错误；布局错位 |

## 9. 结果记录表

复制下表到测试记录。每个用例填写一行。

| 用例 | 说明 | 结果 | 证据 | 备注 |
| --- | --- | --- | --- | --- |
| AC-01 | 功能默认关闭 | 未执行 | | |
| AC-02 | 启用与校验 | 未执行 | | |
| AC-03 | 创建客户端 | 未执行 | | |
| AC-04 | 编辑、轮换、吊销 | 未执行 | | |
| AC-05 | 客户端 check | 未执行 | | |
| AC-06 | 订阅启用与校验 | 未执行 | | |
| AC-07 | 创建批次 | 未执行 | | |
| AC-08 | 领取并上报 | 未执行 | | |
| AC-09 | 空闲轮询 | 未执行 | | |
| AC-10 | 跳过原因 | 未执行 | | |
| AC-11 | 批次限流 | 未执行 | | |
| AC-12 | check 不领取 | 未执行 | | |
| AC-13 | 结果幂等 | 未执行 | | |
| AC-14 | 订阅失败码 | 未执行 | | |
| AC-15 | 模型不一致 | 未执行 | | |
| AC-16 | 跨客户端拒绝 | 未执行 | | |
| AC-17 | 推送成功 | 未执行 | | |
| AC-18 | 推送全部 Key | 未执行 | | |
| AC-19 | 部分成功确认 | 未执行 | | |
| AC-20 | 重试 | 未执行 | | |
| AC-21 | 取消 | 未执行 | | |
| AC-22 | 过期 | 未执行 | | |
| AC-23 | 重启恢复 | 未执行 | | |
| AC-24 | 协议与限流 | 未执行 | | |
| AC-25 | 审计脱敏 | 未执行 | | |
| AC-26 | 管理台界面 | 未执行 | | |
| AC-27 | 数据库版本 | 未执行 | | |
| AC-28 | 合并后回归 | 未执行 | | |

## 10. 清理

测试结束后执行：

```sh
kill "$(cat "$WORK/keyhub.pid")" 2>/dev/null || true
kill "$(cat "$WORK/mock.pid")" 2>/dev/null || true
rm -rf "$WORK"
```

如果还要复查日志，先复制 `$WORK/keyhub.log` 和 `$WORK/newapi-puts.log` 到其他目录。

## 附录 A：Mock NewAPI 脚本

保存为 `$WORK/mock_newapi.py`。

```python
#!/usr/bin/env python3
"""Minimal NewAPI mock for the manual test plan."""

import json
import pathlib
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

LOG_PATH = pathlib.Path(sys.argv[1])
CHANNEL = {
    "id": 1,
    "name": "Mock Channel",
    "type": 1,
    "status": 1,
    "channel_info": {
        "is_multi_key": True,
        "multi_key_size": 0,
        "multi_key_mode": "polling",
    },
}


class Handler(BaseHTTPRequestHandler):
    def send_json(self, payload, status=200):
        body = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        path = self.path.split("?", 1)[0]
        if path == "/api/channel/":
            self.send_json(
                {"success": True, "data": {"items": [CHANNEL], "total": 1}}
            )
        elif path == "/api/channel/1":
            self.send_json({"success": True, "data": CHANNEL})
        else:
            self.send_json({"success": False, "message": "not found"}, 404)

    def do_PUT(self):
        length = int(self.headers.get("Content-Length", "0"))
        raw = self.rfile.read(length)
        with LOG_PATH.open("a", encoding="utf-8") as handle:
            handle.write(raw.decode("utf-8", "replace") + "\n")
        try:
            payload = json.loads(raw or b"{}")
        except json.JSONDecodeError:
            payload = {}
        self.send_json({"success": True, "data": payload})

    def log_message(self, *args):
        pass


ThreadingHTTPServer(("127.0.0.1", 3900), Handler).serve_forever()
```

## 附录 B：常用命令

直接轮询：

```sh
curl -s -X POST "$BASE/api/agent/v1/events" \
  -H "Authorization: Bearer $CLIENT_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"protocol":2,"action":"poll","timeout_ms":0,"subscriptions":["anthropic/console"]}'
```

查看批次：

```sh
curl -s "$BASE/api/admin/collect/batches?limit=50&offset=0" \
  -H "Authorization: Bearer $ADMIN" | python3 -m json.tool
```

查看事件：

```sh
curl -s "$BASE/api/admin/collect/events?limit=50" \
  -H "Authorization: Bearer $ADMIN" | python3 -m json.tool
```

查看服务日志：

```sh
tail -n 100 "$WORK/keyhub.log"
```

查看 Mock 收到的 PUT：

```sh
cat "$WORK/newapi-puts.log"
```

## 新增功能验收（2026-12-06）

### AC-29 设置页主动采集开关

1. 打开“设置 → 主动采集”。
2. 打开开关，保存。
3. 关闭开关，保存。
4. 用客户端令牌请求 `/api/agent/v1/events`。

预期：关闭后返回 404。三个默认值可以保存，范围错误返回 400。

### AC-30 批次参数

1. 新增批次，修改单订阅超时、任务总预算、任务截止。
2. 创建批次，查看详情。
3. 客户端轮询，查看 `COLLECT` 行。
4. 重试失败客户端。

预期：详情显示新值。批次表单的最长等待行随结果等待时限更新。`COLLECT` 行的预算和订阅超时匹配。重试批次继承父批次值。

### AC-31 定时采集

1. 在“采集批次 → 定时采集”新增模板。周期填 `* * * * * *`。
2. 等待到点。
3. 让上一次批次保持运行，等待下一次。
4. 停用模板。
5. 删除模板。

预期：到点创建 `trigger=schedule` 的批次。重叠时显示“上次定时批次仍在运行”。停用后不再创建。删除后列表为空。

### AC-32 预置订阅和令牌指纹

1. 新增客户端，预置 `newcli/a` 和 `newcli/b`。
2. 查看订阅。确认停用且未上报。
3. 启用订阅并填写模型。确认无需客户端上报即可创建批次。
4. 按第 8 章为 `newcli` 安装令牌和映射，再执行 `check`。刷新订阅。确认显示“客户端已上报”。
5. 查看客户端详情。

预期：预置订阅出现。启用后立即可用于批次。客户端上报后标记为已上报。详情显示 8 位令牌指纹。列表不显示指纹。

## 附录 C：自动化测试

先运行自动化测试，再做手动测试。

```sh
cargo test --test collect_flow
cargo test --test collect_assets
cargo test --test client_script
sh client/test/run.sh
```

完整测试：

```sh
cargo test --all-targets
```

预期结果：

- Rust 测试全部通过。
- 客户端脚本测试全部通过。
- `cargo fmt --check` 通过。

自动化测试覆盖协议、安全、限流、迁移和客户端退出码。手动测试补充真实界面、真实 shell 配置和端到端操作。
