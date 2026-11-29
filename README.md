# Key Buddy

API Key 收集与分发服务。Rust 编写。Web 管理台使用原生 HTML、CSS 和 JavaScript。

管理员操作手册见 [docs/usage.md](docs/usage.md)。

## 功能

- 上报接口：接收 API Key、来源、模型。
- 同一来源只保留最新 Key。旧 Key 自动作废，并保留历史。
- 推送规则：来源 + 模型 → NewAPI 渠道 ID。支持通配符 `*`。
- 定时推送：支持多个 `HH:MM:SS` 或 cron。
- 渠道首次写入确认：防止 `replace` 意外覆盖生产渠道。
- 管理台：概览、Key、规则、调度、推送记录、设置。
- 单一可执行文件。前端资源嵌入二进制。数据库为本地 SQLite 文件。
- 深色/浅色主题、响应式布局、键盘可达。

## 快速开始

### 1. 启动服务

```bash
cargo build --release
./target/release/key-buddy
```

首次启动会生成管理员令牌，并写入可执行文件同级目录的 `admin_initial_credentials.txt`。如果该目录不可写，文件回退到当前工作目录。也可以用 `ADMIN_CREDENTIALS_PATH` 指定路径。文件权限为 `0600`，内容不写日志。启动日志会打印凭据文件路径，但不打印令牌。

直接运行 release 二进制时，文件位于 `target/release/admin_initial_credentials.txt`：

```bash
cat target/release/admin_initial_credentials.txt
```

如果把二进制复制到当前目录并运行 `./key-buddy`，文件为 `./admin_initial_credentials.txt`。

打开 `http://localhost:8080/`，输入文件中的管理员令牌。

登录后进入“设置”，填写 NewAPI Host 与推送令牌。保存后立即生效，不需要重启。上报令牌也在设置页查看或轮换。

### 2. Docker 运行

```bash
docker compose up -d --build
docker compose exec key-buddy cat /data/admin_initial_credentials.txt
```

管理台地址：`http://localhost:8080/`。

镜像使用构建机的 CPU 架构。Apple Silicon 生成 `linux/arm64`，x86 主机生成 `linux/amd64`。已有旧架构容器时，执行 `docker compose up -d --force-recreate` 替换。

容器内使用 `/data/admin_initial_credentials.txt`，由命名卷持久化。Compose 不使用 `.env` 作为应用配置，也没有引用 `.env` 变量。项目中的 `.env` 只用于本地真实 NewAPI 测试脚本。

容器内的 `localhost` 指向容器自身。设置页中的 NewAPI Host 应使用 `http://host.docker.internal:3000`。Compose 已配置 `extra_hosts`。

### 3. 修改管理员令牌

在设置页修改。也可以运行：

```bash
./key-buddy passwd
```

命令会提示输入新令牌。脚本方式：

```bash
printf '%s\n' "$NEW_ADMIN_TOKEN" | ./key-buddy passwd
```

修改后旧令牌立即失效，初始凭据文件会被删除。Docker 中运行：

```bash
docker compose exec -it key-buddy key-buddy passwd
```

## 打包构建产物

产物是单个可执行文件。前端资源已嵌入二进制。数据库在首次启动时创建。

`Cargo.toml` 的 `[profile.release]` 已配置 `lto = true`、`codegen-units = 1`、`strip = true` 和 `panic = "abort"`。

### 本机构建

运行以下命令：

```bash
cargo build --release --locked
```

产物路径为 `target/release/key-buddy`，大小约 5.3 MB。直接运行该文件。

### macOS arm64

本机已安装 `aarch64-apple-darwin` target。运行以下命令：

```bash
cargo build --release --locked --target aarch64-apple-darwin
mkdir -p dist
cp target/aarch64-apple-darwin/release/key-buddy dist/key-buddy-macos-arm64
```

### Linux arm64

本机没有 musl 交叉链接器。使用 Docker 构建并提取产物：

```bash
docker buildx build --platform linux/arm64 -t key-buddy:arm64 --load .
id=$(docker create --platform linux/arm64 key-buddy:arm64)
docker cp "$id:/usr/local/bin/key-buddy" dist/key-buddy-linux-arm64
docker rm "$id"
```

产物是静态链接的 ELF 文件。把 `linux/arm64` 替换为 `linux/amd64`，可得 x86_64 产物。

### Docker 镜像

运行以下命令：

```bash
docker compose up -d --build
```

或运行：

```bash
docker build -t key-buddy:local .
```

镜像架构跟随构建机。要指定架构，加 `--platform` 参数。

### 注意事项

- `dist/` 和 `target/` 已在 `.gitignore` 中。产物不进版本库。
- 运行时配置全部来自环境变量：`BIND_ADDR`、`DATABASE_PATH`、`ADMIN_CREDENTIALS_PATH`、`TZ`。详见[配置](#配置)。
- 首次启动在可执行文件同级目录生成 `admin_initial_credentials.txt`。分发产物时不要复制此文件。
- Linux 产物使用 musl。目标机器不需要安装 glibc 或 OpenSSL。

## 从旧版本升级

旧版本从 `.env` 读取令牌。新版本不再读取 `.env`。升级步骤：

1. 启动新版本。数据库自动迁移到版本 2。
2. 读取新的管理员令牌：
   - 本机：可执行文件目录或 `ADMIN_CREDENTIALS_PATH` 的 `admin_initial_credentials.txt`。
   - Docker：`docker compose exec key-buddy cat /data/admin_initial_credentials.txt`。
3. 登录设置页，重新填写 NewAPI Host 和推送令牌。
4. 在设置页查看新的上报令牌，并更新上报客户端。
5. 确认旧环境变量已从部署配置中删除。

旧 `.env` 中的 `ADMIN_TOKEN`、`INGEST_TOKEN`、`NEWAPI_HOST`、`NEWAPI_TOKEN` 和 `NEWAPI_CHANNEL_ID` 不再生效。

## 配置

应用不读取 `.env` 文件。以下环境变量只包含非秘密启动参数：

| 变量 | 必填 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `BIND_ADDR` | 否 | `0.0.0.0:8080` | HTTP 监听地址。 |
| `DATABASE_PATH` | 否 | `data/keybuddy.db` | SQLite 文件路径。 |
| `ADMIN_CREDENTIALS_PATH` | 否 | 可执行文件目录 | 首次管理员凭据文件路径。 |
| `PUSH_SCHEDULES` | 否 | `00:00:00` | 仅首次初始化数据库时使用。之后以管理台配置为准。 |
| `NEWAPI_TIMEOUT_SECS` | 否 | `15` | 单次 NewAPI 请求超时。 |
| `PUSH_MAX_ATTEMPTS` | 否 | `3` | 总尝试次数。3 表示 1 次初始 + 2 次重试。 |
| `PUSH_RETRY_DELAY_MS` | 否 | `300` | 首次重试间隔。之后按指数增加。 |
| `TZ` | 否 | 系统时区 | 调度使用的时区。Docker 镜像包含 tzdata。 |

NewAPI Host、NewAPI 推送令牌、管理员令牌和上报令牌保存在数据库，由管理台管理。

配置错误时服务拒绝启动。这包括：非法监听地址、非法调度表达式。

## 上报 API

```bash
curl -X POST http://localhost:8080/api/v1/keys \
  -H 'Authorization: Bearer <INGEST_TOKEN>' \
  -H 'Content-Type: application/json' \
  -d '{"key":"sk-...","source":"my-source","model":["gpt-4o","gpt-4o-mini"]}'
```

字段：

| 字段 | 必填 | 说明 |
| --- | --- | --- |
| `key` | 是 | API Key。去除首尾空白。不能包含换行或控制字符。最长 4096 字符。 |
| `source` | 是 | 来源。区分大小写。同一来源只保留一个有效 Key。 |
| `model` | 是 | 字符串或字符串数组。最多 32 个模型。用于匹配推送规则。 |

`model` 数组会去除首尾空白、去重并保留顺序。空数组、空字符串或控制字符会被拒绝。

成功响应只包含元数据，不包含任何 Key：

```json
{
  "ok": true,
  "data": {
    "record": {
      "id": 12,
      "source": "my-source",
      "model": "gpt-4o",
      "models": ["gpt-4o", "gpt-4o-mini"],
      "status": "active",
      "reported_at_ms": 1795887895601,
      "invalidated_at_ms": null,
      "replaced_by_id": null
    },
    "replaced": null,
    "refreshed": false,
    "model_changed": null,
    "models_changed": null
  }
}
```

`model` 是首个模型的兼容字段。新客户端应读取 `models`。

规则：

- 相同来源上报新 Key：旧记录变为 `invalidated`，新记录变为 `active`。
- 相同来源重复上报相同 Key：刷新上报时间，不创建新记录。
- 相同 Key 更换模型列表：刷新记录。`models_changed` 返回旧列表，旧主模型变化时 `model_changed` 也返回旧值。
- 模型列表按集合比较。顺序变化不算变化。
- `source` 大小写敏感。`GitHub` 与 `github` 是两个来源。
- 一个来源同一时间只能有一个有效 Key。一个 Key 可以关联多个模型。

错误响应：

```json
{"ok":false,"error":{"code":"bad_request","message":"...","field":"key"}}
```

## 推送规则与渠道确认

规则字段：来源、模型、渠道 ID、启用状态。`*` 匹配零个或多个字符，可以与文本组合：

| 规则 | 匹配 |
| --- | --- |
| `*` | 任意值。 |
| `gpt*` | `gpt`、`gpt-4o`、`gpt-4o-mini`。 |
| `*-mini` | `gpt-4o-mini`。 |
| `repo-*` / `gpt-4o` | 来源和模型都匹配。 |

规则模型匹配 Key 的任意一个模型。例如 Key 的模型是 `["claude", "gpt-4o"]`，规则 `gpt*` 会匹配。

规则编辑器中的渠道列表通过 NewAPI API 实时读取，不使用写死的渠道 ID。没有默认渠道。

一个重要行为：**通配规则不是兜底规则**。它会与具体规则同时生效。一个 Key 可以进入多个渠道。

“未确认”是渠道状态，不是规则状态。新建规则后，如果目标渠道还没确认，规则行会显示“未确认”。确认一次后，所有指向该渠道的规则都可以推送。确认单位是 `NewAPI Host + 渠道 ID`。修改 Host 会清空全部渠道确认。

`key_mode=replace` 会整体覆盖渠道的 Key 列表。因此：

1. 服务不自动创建规则。
2. 新数据库没有任何规则。推送会记录 `skipped`。
3. 每个渠道第一次接收推送前，必须由管理员在“推送预览”中确认。
4. 未确认渠道不接收定时推送。
5. 确认可以撤销。撤销只影响后续推送，不删除远端 Key。
6. 服务绝不自动发送空 Key 列表。
7. 目标渠道必须是 NewAPI 多 Key 渠道。推送前服务会预检，多个 Key 写入单 Key 渠道会被拒绝。

推荐流程：

1. 在 NewAPI 创建**专用**渠道，并启用多 Key 模式。
2. 在设置页保存 NewAPI Host 和令牌。
3. 在管理台“推送规则”创建规则。渠道从 NewAPI 列表选择，或输入 ID。
4. 规则行显示“未确认”时，点击行内“确认渠道”或顶部“预览并确认”。确认需要至少一个匹配的 Key。
5. 确认渠道和 Key 数量后点击“确认推送”。
6. 检查 NewAPI 渠道和推送记录。

如果规则迁移或最后一个 Key 作废，旧渠道可能保留旧 Key。NewAPI 管理 API 无法把多 Key 渠道清空到 0 个 Key：空 Key 会被忽略，删除最后一个 Key 会被拒绝。需要清理时，请在 NewAPI 中删除并重建渠道，或人工处理。

## 调度

支持两种表达式：

- 每日时间：`00:00:00`、`23:30:00`。
- Cron：5、6 或 7 字段。6 字段第一位是秒。

示例：

| 表达式 | 含义 |
| --- | --- |
| `00:00:00` | 每天本地时间午夜。 |
| `0 0 */6 * * *` | 每 6 小时。 |
| `0 0 9 * * 1-5` | 工作日 09:00。 |
| `*/10 * * * * *` | 每 10 秒。用于测试。 |

行为：

- 调度器每秒检查。
- 同一秒多个表达式到期时只推送一次。
- 推送互斥。已有任务运行时，新的定时触发跳过。
- 服务不补执行停机期间错过的任务。
- 无内容时记录 `skipped`。相同原因 5 分钟内只记录一次。
- 管理台修改调度后 1 秒内生效。

## 推送行为

- 每个渠道的 Key 去重。
- Key 按上报时间倒序排列，用 `\n` 连接。
- 请求体只有 `id`、`key`、`key_mode`。NewAPI 其它字段保持不变。
- 成功判定：HTTP 2xx、JSON、`success === true`。如果响应含 `data.id`，必须等于目标渠道 ID。
- 网络错误、HTTP 408、429、5xx 重试。其它 4xx 不重试。3xx 不跟随。
- `Retry-After` 不超过 30 秒时遵守。更长的等待放弃，留给下一次调度。
- 每个渠道独立记录结果。一个渠道失败不影响其它渠道。
- 未确认渠道计入本次 run 的总数。存在未确认渠道时，run 标记为 `partial`，错误信息说明原因。
- `keys_pushed` 只统计成功写入的 Key。
- NewAPI 响应片段会先替换本次发送的 Key，再截断存储。

已知 NewAPI 行为：

- `replace` 只更新 Key 和 `channel_info.multi_key_size`，不会清空类型、模型、分组等字段。
- NewAPI 不会自动开启多 Key 模式。
- `multi_key_status_list` 按下标保留。替换后，新 Key 可能继承旧下标的禁用状态。排障时请检查。

## 管理 API 摘要

所有管理接口需要 `Authorization: Bearer <管理员令牌>`。

| 方法与路径 | 说明 |
| --- | --- |
| `GET /api/admin/me` | 验证令牌。 |
| `GET /api/admin/stats` | 概览、配置、确认状态、下次推送。 |
| `GET/PUT /api/admin/settings` | 读取或保存 NewAPI Host 与令牌。GET 同时返回上报令牌。 |
| `POST /api/admin/admin-token` | 修改管理员令牌。body `{"new_token":"..."}`。 |
| `POST /api/admin/ingest-token/rotate` | 轮换上报令牌。旧令牌立即失效。 |
| `GET /api/admin/keys?status=active&q=&limit=50&offset=0` | Key 列表。 |
| `POST /api/admin/keys` | 管理台添加 Key。 |
| `POST /api/admin/keys/{id}/invalidate` | 手动作废。 |
| `GET/POST /api/admin/rules` | 规则列表/创建。 |
| `PUT/DELETE /api/admin/rules/{id}` | 修改/删除规则。 |
| `GET /api/admin/newapi/channels` | NewAPI 渠道列表。来自当前设置，不使用写死 ID。 |
| `GET/PUT /api/admin/schedules` | 读取/保存调度。 |
| `GET /api/admin/runs` | 推送记录。 |
| `GET /api/admin/runs/{id}` | 推送详情与渠道结果。 |
| `GET /api/admin/push/preview` | 推送预览。 |
| `POST /api/admin/push` | 推送。body 可含 `{"confirm_channels":[2]}`。 |
| `GET /api/admin/channels/approvals` | 渠道确认列表。 |
| `PUT /api/admin/channels/{id}/approval` | 确认指定渠道。要求当前有匹配 Key。 |
| `DELETE /api/admin/channels/{id}/approval` | 撤销确认。 |

`GET /healthz` 无需认证。

## 安全

- 首次启动自动生成管理员令牌和上报令牌。管理员令牌写入 `admin_initial_credentials.txt`，权限 `0600`。服务不把令牌写入日志。
- 管理员令牌只保存 SHA-256 哈希，比较使用常量时间。修改后旧令牌立即失效。
- 上报令牌保存在数据库，设置页可以查看和轮换。轮换后旧令牌立即失效。
- NewAPI 推送令牌保存在数据库，设置页不回显。留空保存表示保持原值，清除令牌需要勾选“清除”。
- 修改 NewAPI Host 会清空全部渠道确认，防止把确认状态用到另一个 NewAPI 实例。
- 上报响应不返回 Key。管理 API 返回完整 Key，仅限已认证管理员。
- 所有 API 响应 `Cache-Control: no-store`。
- 严格 CSP，禁止内联脚本、内联样式和外部资源。
- 前端对外部数据做 HTML 转义。
- 请求体上限 64 KiB。
- SQLite 数据库、WAL、SHM 文件权限为 `0600`。
- 默认监听 `0.0.0.0:8080`。生产环境必须使用防火墙、专用网络或 TLS 反向代理。明文 HTTP 不适合不可信网络。
- 数据库包含明文 NewAPI 令牌、上报令牌和 API Key。备份必须加密并限制访问。恢复旧备份会恢复旧凭据，恢复后应轮换全部令牌。
- 自定义管理员令牌请使用 32 个以上随机字符。短口令或重复字符会降低离线攻击成本。

## 测试

```bash
cargo test
```

测试覆盖：

- 上报、覆盖、失效、并发、响应脱敏。
- 单模型和多模型上报、模型列表刷新、v1 数据库迁移。
- 规则精确匹配、`*` 与文本组合、任意模型匹配、去重、分组。
- 渠道确认、撤销、未确认跳过、Host 变更清除确认。
- 管理员令牌修改、上报令牌轮换、首次凭据文件。
- 调度解析与下一次执行时间。
- NewAPI 请求契约、分页、严格成功、重试分类、重定向拒绝。
- 推送编排、预检、部分失败、skipped 限频。
- HTTP 认证、CRUD、设置、预览、确认推送。

真实 NewAPI 验收使用 Docker 和临时渠道。验收不修改现有渠道。`.env` 只由测试脚本读取，应用不读取。详见 `docs/adr/0007-testing-strategy.md`。

## 验收记录

2026-11-29：

- `cargo test`：112 个测试通过。
- `cargo clippy --all-targets`：无告警。
- Chrome headless：桌面 1440px 与移动 390px 下，各视图正常渲染，无横向溢出。
- UI 实测：设置页保存 NewAPI、规则渠道列表来自 NewAPI、多模型 Key 展示、预览 → 确认推送 → NewAPI 写入，无控制台错误。
- `key-buddy passwd` 实测：旧管理员令牌 401，新令牌 200，初始凭据文件删除。
- 启动日志实测：首次启动和后续启动都打印凭据文件路径，不打印令牌。
- Docker 实测：原生 linux/arm64 镜像对真实 NewAPI v1.0.0-rc.52 执行 25 项断言，全部通过。无 QEMU 模拟。
  - 验证首启凭据、设置页接口、多模型上报、`gpt*` 规则、未确认渠道跳过、确认后写入、定时 cron 推送、渠道字段不变、渠道 2 哈希不变。
  - 使用自动创建的临时渠道。测试结束后已删除临时渠道。
  - Compose 重建容器后无平台不匹配警告。`/healthz` 返回正常，凭据文件和数据库权限为 `0600`。

## 架构

```text
POST /api/v1/keys
        |
        v
   SQLite api_keys  --->  管理台 / 管理 API
        |
        v
  规则匹配 + 渠道确认
        |
        v
  设置页读取 NewAPI 配置（SQLite settings）
        |
        v
  GET /api/channel/{id}（预检）
        |
        v
  PUT /api/channel/（key_mode=replace）
        |
        v
   push_runs + push_attempts
```

## 决策记录

- [ADR 0001：技术栈与单一可执行文件](docs/adr/0001-tech-stack-and-single-binary.md)
- [ADR 0002：Key 身份与失效](docs/adr/0002-key-identity-and-invalidation.md)
- [ADR 0003：推送规则、渠道确认与 NewAPI 写入](docs/adr/0003-push-rules-and-grouping.md)
- [ADR 0004：推送调度](docs/adr/0004-scheduling.md)
- [ADR 0005：认证、敏感信息与浏览器安全](docs/adr/0005-security-and-auth.md)
- [ADR 0006：数据库模式与迁移](docs/adr/0006-database-schema-and-migrations.md)
- [ADR 0007：测试策略与 Docker 验收](docs/adr/0007-testing-strategy.md)
- [ADR 0008：渠道首次写入确认与残留 Key 处理](docs/adr/0008-channel-confirmation-and-residual-keys.md)
- [ADR 0009：运行时设置与凭据引导](docs/adr/0009-runtime-settings-and-credentials.md)
- [ADR 0010：多模型上报与通配符规则](docs/adr/0010-multi-model-and-wildcards.md)

## 已知限制

- 单实例。不要多个进程共享同一 SQLite 文件。
- 不支持多用户、角色或 per-source Token。
- 无自动数据保留策略。推送记录和 Key 历史会持续增长。
- 作废 Key 不会立即从 NewAPI 移除。下一次推送会覆盖；如果没有任何有效 Key，需要在 NewAPI 侧处理残留。
- 通配规则与具体规则叠加。配置时请检查预览。
- 管理员令牌使用 SHA-256 存储，不是内存困难哈希。请使用随机高熵令牌。
- 修改 NewAPI Host 后必须重新确认渠道。正在运行的推送继续使用旧配置，下一次操作使用新配置。
- 管理台界面用逗号分隔多个模型，模型名本身含逗号时请直接调用 API 使用字符串或单元素数组。
