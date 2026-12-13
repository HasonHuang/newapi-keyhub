# NewAPI KeyHub

[![Docker Pulls](https://img.shields.io/docker/pulls/hason666/newapi-keyhub?logo=docker&logoColor=white)](https://hub.docker.com/r/hason666/newapi-keyhub)
[![Docker Image Version](https://img.shields.io/docker/v/hason666/newapi-keyhub?sort=semver&logo=docker&logoColor=white)](https://hub.docker.com/r/hason666/newapi-keyhub)
[![Platforms](https://img.shields.io/badge/platforms-linux%2Famd64%20%7C%20linux%2Farm64-informational)](https://hub.docker.com/r/hason666/newapi-keyhub)

API Key 收集与分发服务。Rust 编写。Web 管理台使用原生 HTML、CSS 和 JavaScript。

管理员操作手册见 [docs/usage.md](docs/usage.md)。

## 功能

- 上报接口：接收 API Key、订阅、模型。
- 采集客户端：登记客户端，人工或定时创建批次。客户端用长轮询领取任务，执行本地订阅脚本并上报结果。客户端也可以用 `report` 直接上报订阅 Key。结果复用现有上报流程。批次可以单独设置订阅超时、总预算和截止时间。
- 同一订阅只保留最新 Key。旧 Key 自动作废，并保留历史。
- 推送规则：订阅 + 模型 → NewAPI 渠道 ID。支持通配符 `*`。
- 每条规则必选写入方式：覆盖（`replace`）或追加（`append`）。
- 按渠道汇总规则：先计算覆盖 Key 集合 R 和追加 Key 集合 A，再每渠道写入一次。界面显示“覆盖命中 + 追加命中 → 写入”结果账本。
- 推送前核对：概览和规则页提供只读预览。汇总可推送、待授权、需重新授权、不可推送渠道，并列出未匹配 Key。
- 渠道授权页：按 NewAPI Host + 渠道授权。支持撤销、重新授权和无匹配 Key 提前授权。
- NewAPI 连接测试：可手动检查当前 Host 与令牌。测试不影响保存。令牌留空保持不变，输入新令牌则替换。
- 定时推送：支持多个 `HH:MM:SS` 或 cron。
- 推送历史保留：默认保留 90 天和 2000 条，双上限取先到者。设置页可修改，支持立即清理。删除后按需压缩数据库。
- 管理台：概览、Key、规则、渠道授权、调度、推送记录、设置。
- 列表页刷新按钮：保留搜索、筛选和页码。刷新失败时保留旧数据。
- 静态页头、深色/浅色主题、响应式布局、键盘可达。
- 单一可执行文件。前端资源嵌入二进制。数据库为本地 SQLite 文件。

## 采集客户端

采集客户端有两种工作方式。第一种是客户端拉取模式：KeyHub 不能连接客户端。在“设置 → 采集客户端”中打开开关，并设置默认的单订阅执行时限、采集总时长和结果等待时限。然后在“采集客户端”登记客户端，保存一次性令牌。新增客户端时可以预置订阅。创建批次时可以选择订阅，也可以单独修改三个时间参数。批次页支持保存定时采集模板，按 Cron 周期自动创建批次。客户端运行 `client/keyhub-collect.sh`。它是一条命令：执行一轮、领任务、跑脚本、上报、退出。可以用 cron、systemd、Kubernetes CronJob、Compose `loop` 或 CI 触发。配置优先用环境变量，也可以用文件。不需要 `/etc`、systemd 或持久磁盘。客户端按映射执行本地脚本并上报结果。结果进入现有上报流程。采集完成后，管理员在批次页确认并推送。推送仍需要预览和渠道授权。第二种是直接上报模式：客户端运行 `report` 命令，按映射逐个上报订阅 Key。它不领取批次，适合每 4 到 8 小时上报一次的容器或 CI。完整步骤见 [docs/usage.md](docs/usage.md) 的“采集客户端”一章。

## 快速开始

### 1. 启动服务

```bash
cargo build --release
./target/release/newapi-keyhub
```

首次启动可以设置 `ADMIN_TOKEN` 指定管理员令牌。至少 6 个字符，不能含空白。设置后不生成凭据文件。示例：

```bash
ADMIN_TOKEN='your-admin-token' ./target/release/newapi-keyhub
```

不设置 `ADMIN_TOKEN` 时，首次启动会生成管理员令牌，并写入可执行文件同级目录的 `admin_initial_credentials.txt`。如果该目录不可写，文件回退到当前工作目录。也可以用 `ADMIN_CREDENTIALS_PATH` 指定路径。文件权限为 `0600`，内容不写日志。启动日志会打印凭据文件路径，但不打印令牌。

不设置 `ADMIN_TOKEN` 时，直接运行 release 二进制，文件位于 `target/release/admin_initial_credentials.txt`：

```bash
cat target/release/admin_initial_credentials.txt
```

如果把二进制复制到当前目录并运行 `./newapi-keyhub`，文件为 `./admin_initial_credentials.txt`。

打开 `http://localhost:8080/`，输入 `ADMIN_TOKEN` 或文件中的管理员令牌。

登录后进入“设置”，填写 NewAPI Host 与推送令牌。保存后立即生效，不需要重启。上报令牌也在设置页查看或轮换。然后到“渠道授权”页预览并授权目标渠道。授权不会立即推送。推送前可在概览或规则页点击“预览推送”核对 Key 和渠道结果。

### 2. Docker 运行

#### 从 Docker Hub 拉取

发布镜像：`hason666/newapi-keyhub`，Docker Hub 页面见 [hub.docker.com/r/hason666/newapi-keyhub](https://hub.docker.com/r/hason666/newapi-keyhub)。

```bash
docker pull hason666/newapi-keyhub:latest
docker run -d --name newapi-keyhub \
  -p 8080:8080 \
  -v newapi-keyhub-data:/data \
  -e ADMIN_TOKEN='your-admin-token' \
  -e TZ=Asia/Shanghai \
  --restart unless-stopped \
  hason666/newapi-keyhub:latest
```

`ADMIN_TOKEN` 只在数据库还没有管理员令牌时使用。不设置时，首次启动生成 `/data/admin_initial_credentials.txt`。查看命令：`docker exec newapi-keyhub cat /data/admin_initial_credentials.txt`。

管理台地址：`http://localhost:8080/`。

镜像标签：

| 标签 | 说明 |
| --- | --- |
| `latest` | 最新发布版本 |
| `0.4.1`、`v0.4.1` | 固定版本 |
| `0.4` | 该次版本的最新补丁 |

镜像支持 `linux/amd64` 和 `linux/arm64`。拉取时 Docker 自动选择匹配的架构。

要在 `docker-compose.yml` 中使用发布镜像，删除 `build: .`，并把 `image` 改为 `hason666/newapi-keyhub:latest`，然后运行 `docker compose up -d`。

#### 本地构建镜像

```bash
ADMIN_TOKEN='your-admin-token' docker compose up -d --build
```

Compose 使用 `ADMIN_TOKEN` 初始化管理员令牌。未设置时，服务端在 `/data/admin_initial_credentials.txt` 生成令牌。数据库已有管理员令牌时忽略该变量。

镜像使用构建机的 CPU 架构。Apple Silicon 生成 `linux/arm64`，x86 主机生成 `linux/amd64`。已有旧架构容器时，执行 `docker compose up -d --force-recreate` 替换。

数据库位于命名卷 `/data` 中。Compose 从 shell 或 `.env` 读取 `${ADMIN_TOKEN}`。空值不生效。其他 `.env` 变量不传给应用。

容器内的 `localhost` 指向容器自身。设置页中的 NewAPI Host 应使用 `http://host.docker.internal:3000`。Compose 已配置 `extra_hosts`。

### 3. 修改管理员令牌

在设置页修改。也可以运行：

```bash
./newapi-keyhub passwd
```

命令会提示输入新令牌。脚本方式：

```bash
printf '%s\n' "$NEW_ADMIN_TOKEN" | ./newapi-keyhub passwd
```

修改后旧令牌立即失效，初始凭据文件会被删除。Docker 中运行：

```bash
docker compose exec -it newapi-keyhub newapi-keyhub passwd
```

## 打包构建产物

产物是单个可执行文件。前端资源已嵌入二进制。数据库在首次启动时创建。

`Cargo.toml` 的 `[profile.release]` 已配置 `lto = true`、`codegen-units = 1`、`strip = true` 和 `panic = "abort"`。

### 本机构建

运行以下命令：

```bash
cargo build --release --locked
```

产物路径为 `target/release/newapi-keyhub`，大小约 5.3 MB。直接运行该文件。

### macOS arm64

本机已安装 `aarch64-apple-darwin` target。运行以下命令：

```bash
cargo build --release --locked --target aarch64-apple-darwin
mkdir -p dist
cp target/aarch64-apple-darwin/release/newapi-keyhub dist/newapi-keyhub-macos-arm64
```

### Linux arm64

本机没有 musl 交叉链接器。使用 Docker 构建并提取产物：

```bash
docker buildx build --platform linux/arm64 -t newapi-keyhub:arm64 --load .
id=$(docker create --platform linux/arm64 newapi-keyhub:arm64)
docker cp "$id:/usr/local/bin/newapi-keyhub" dist/newapi-keyhub-linux-arm64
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
docker build -t newapi-keyhub:local .
```

镜像架构跟随构建机。要指定架构，加 `--platform` 参数。

### 注意事项

- `dist/` 和 `target/` 已在 `.gitignore` 中。产物不进版本库。
- 运行时配置全部来自环境变量：`BIND_ADDR`、`BASE_PATH`、`DATABASE_PATH`、`ADMIN_TOKEN`、`ADMIN_CREDENTIALS_PATH`、`TZ`。详见[配置](#配置)。子路径部署见[反向代理与子路径](#反向代理与子路径)。
- 不设置 `ADMIN_TOKEN` 时，首次启动在可执行文件同级目录生成 `admin_initial_credentials.txt`。分发产物时不要复制此文件。
- Docker 镜像和本地 Docker 构建的 Linux 产物使用 musl，静态链接。目标机器不需要安装 glibc 或 OpenSSL。
- GitHub Release 的 `x86_64-unknown-linux-gnu` 资产使用 glibc，在 Ubuntu 上动态链接。目标机器需要兼容的 glibc。需要静态产物时，使用 Docker 构建。

## 从旧版本升级

### 0.9.2：服务端管理订阅

- 创建批次不再要求客户端先上报订阅。订阅已启用且已填写模型时，批次立即进入队列。
- 客户端下次轮询时，服务端按客户端上报的映射列表执行可执行的订阅。映射缺少订阅时，任务项跳过。
- 任务因映射缺少订阅而等待时，保持“排队中”，不写入跳过项。客户端之后上报订阅时，任务直接送达。
- 客户端列表新增 `configured_subscription_count`。手动批次的客户端选择器用它判断是否可选；定时采集会保留这类客户端。
- 手动批次不能勾选没有已启用订阅的客户端，并显示“没有已启用的订阅”。
- 所选订阅没有匹配项时，跳过原因显示“所选订阅没有可执行项”。
- 任务部分成功时，批次标记为“部分完成”，可以推送已采集的 Key。
- 单任务订阅数超过上限时，优先保留客户端已上报的订阅。
- 重试批次沿用父批次的订阅范围。
- 定时采集保留没有已启用订阅的客户端。运行时跳过；如果批次没有可执行任务，列表显示原因。
- 订阅卡片状态改为“客户端已上报”和“客户端未上报”。上报状态仅供参考，不阻止创建批次。
- 失败批次的原因文案改为“没有已启用的订阅”。

数据库仍为 v8。

### 0.9.1：批次失败原因与保存滚动

- 失败批次在列表中显示原因，例如“没有可用订阅”。
- 手动批次只有一个统一跳过原因时，将原因写入批次备注。
- 保存客户端、订阅后保持当前滚动位置。
- 字段错误提示附带服务端详情。
- 引导检查未启用订阅或未填写模型。

数据库仍为 v8。

### 0.9.0：订阅单一名称与显式脚本映射（破坏性）

数据库自动升级到 v8。升级后：

- 每个订阅只保留完整订阅名。删除 `subscription_key` 和 `ingest_subscription` 两个名称。订阅名是 Key 的身份，也是规则的匹配值。
- 删除客户端上报模型、`reported_models` 和 `models_mismatch` 警告。模型只由服务端维护。
- 客户端详情支持新增订阅、删除订阅和删除客户端。
- 客户端配置改为 `KEYHUB_SUBSCRIPTIONS_FILE` 映射文件。订阅名与脚本文件名没有关系。
- 管理台时间参数改名为“单订阅执行时限”“采集总时长”“结果等待时限”，说明改为含义和原因。
- 管理 API 的集合字段 `subscription_names` 现在存放完整订阅名。旧字段 `subscription_keys` 会按新格式校验，不再静默忽略。
- 定时采集模板里的旧订阅标识自动展开为完整订阅名。
- 订阅更新接口改用订阅 ID：`PUT /api/admin/collect/clients/{id}/subscriptions/{subscription_id}`。
- 新增接口：`POST /api/admin/collect/clients/{id}/subscriptions`、`DELETE /api/admin/collect/clients/{id}/subscriptions/{subscription_id}`、`DELETE /api/admin/collect/clients/{id}`。

升级客户端：

1. 安装 0.9.0 的 `keyhub-collect.sh`。
2. 创建订阅映射文件。每行写 `完整订阅名`、`完整订阅名=脚本路径` 或 `完整订阅名=env:变量名`。
3. 从旧脚本中删除输出模型的行。脚本只输出 Key。
4. 用 `KEYHUB_AGENT_ENV` 指定配置文件。在文件中设置 `KEYHUB_SUBSCRIPTIONS_FILE`。

详细格式见 [客户端说明](client/README.md)。

### 0.8.0：推送后启用全部密钥

数据库自动升级到 v7。升级后：

- 覆盖授权默认开启 `enable_all_after_push`。下一次覆盖推送会调用一次 NewAPI 的“启用全部密钥”，修复按位置继承的禁用状态。
- 追加授权默认关闭。行为不变。
- 授权 API 新增可选字段 `enable_all_after_push`。
- 运行详情新增启用全部结果。
- 管理台说明文字改为 `?` 帮助图标。

如果你不想让服务修改 Key 状态，可在渠道授权的“查看授权”中关闭“推送后启用全部密钥”。

详见 [ADR 0015](docs/adr/0015-enable-all-keys-after-push.md)。

### 0.7.0：订阅改名（破坏性）

0.7.0 把“来源”改为“订阅”。数据库自动升级到 v6。迁移保留数据，并重命名表、列、索引和设置键。

必须同步升级：

- 上报 API 字段 `source` 改为 `subscription`。
- 管理 API 字段 `source` 改为 `subscription`。采集接口的 `source_key` 改为 `subscription_key`，`ingest_source` 改为 `ingest_subscription`，`source_keys` 改为 `subscription_keys`，`source_timeout_ms` 改为 `subscription_timeout_ms`。
- 统计字段 `sources` 改为 `subscriptions`。
- 客户端协议 `SOURCES` 改为 `SUBSCRIPTIONS`，`SOURCE` 改为 `SUBSCRIPTION`。

详见 [ADR 0014](docs/adr/0014-subscription-terminology-and-api-v6.md)。

旧版本从 `.env` 读取令牌。新版本不再读取 `.env`。升级步骤：

1. 启动新版本。数据库自动迁移到当前版本。
2. 读取新的管理员令牌：
   - 启动时设置了 `ADMIN_TOKEN`：使用该值。
   - 本机：可执行文件目录或 `ADMIN_CREDENTIALS_PATH` 的 `admin_initial_credentials.txt`。
   - Docker：`docker compose exec newapi-keyhub cat /data/admin_initial_credentials.txt`。
3. 登录设置页，重新填写 NewAPI Host 和推送令牌。
4. 在设置页查看新的上报令牌，并更新上报客户端。
5. 确认旧环境变量已从部署配置中删除。
6. 进入“渠道授权”页检查渠道状态。需要追加的渠道请修改规则写入方式。

迁移保留已有 Key、规则、推送记录和渠道授权。旧规则和旧授权默认使用覆盖（`replace`）。修改 Host 后授权清空，规则和写入方式保留。

旧 `.env` 中的 `INGEST_TOKEN`、`NEWAPI_HOST`、`NEWAPI_TOKEN` 和 `NEWAPI_CHANNEL_ID` 不再生效。`ADMIN_TOKEN` 不再作为运行时令牌。新版本的 `ADMIN_TOKEN` 只用于首次初始化。

### 破坏性变更

本次版本有三项破坏性 API 变更：

- `POST /api/admin/push` 不再接受非空 `confirm_channels`。非空数组返回 400 `confirm_channels_removed`。缺省和空数组仍接受。推送不再自动授权。
- 规则创建和更新必须携带 `key_mode`。值为 `replace` 或 `append`。缺失、空值或非法值返回 400。
- `PUT /api/admin/channels/{id}/approval` 必须携带 `expected_host` 和 `expected_key_mode`。缺失或非法值返回 400。Host 或模式变化返回 409。

旧 `GET /api/admin/channels/approvals` 已移除。请使用 `GET /api/admin/channels/authorizations`。

迁移步骤：先调用渠道授权接口，再调用推送接口。旧客户端如果发送 `confirm_channels`，必须删除该字段。

## 配置

应用不读取 `.env` 文件。以下环境变量是启动参数。`ADMIN_TOKEN` 是秘密，只在首次初始化时使用。

| 变量 | 必填 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `BIND_ADDR` | 否 | `0.0.0.0:8080` | HTTP 监听地址。 |
| `BASE_PATH` | 否 | 空 | 所有路由的 URL 前缀。例如 `/keyhub`。可写为 `keyhub`、`keyhub/`、`/keyhub` 或 `/keyhub/`，服务统一为 `/keyhub`。只允许 ASCII 字母、数字、`-`、`_`、`.`、`~`。空值或 `/` 表示根路径。 |
| `DATABASE_PATH` | 否 | `data/newapi-keyhub.db` | SQLite 文件路径。 |
| `ADMIN_TOKEN` | 否 | 无 | 首次启动的管理员令牌。至少 6 个字符，不能含空白。数据库已有管理员令牌时忽略。 |
| `ADMIN_CREDENTIALS_PATH` | 否 | 可执行文件目录 | 首次管理员凭据文件路径。只在未设置 `ADMIN_TOKEN` 时使用。 |
| `PUSH_SCHEDULES` | 否 | `00:00:00` | 仅首次初始化数据库时使用。之后以管理台配置为准。 |
| `NEWAPI_TIMEOUT_SECS` | 否 | `15` | 单次 NewAPI 请求超时。 |
| `PUSH_MAX_ATTEMPTS` | 否 | `3` | 总尝试次数。3 表示 1 次初始 + 2 次重试。 |
| `PUSH_RETRY_DELAY_MS` | 否 | `300` | 首次重试间隔。之后按指数增加。 |
| `TZ` | 否 | 系统时区 | 调度使用的时区。Docker 镜像包含 tzdata。 |

NewAPI Host、NewAPI 推送令牌、管理员令牌和上报令牌保存在数据库，由管理台管理。`ADMIN_TOKEN` 只在数据库还没有管理员令牌时读取一次。

配置错误时服务拒绝启动。这包括：非法监听地址、非法调度表达式、非法 `BASE_PATH`（例如空段、`.`、`..` 或不允许的字符）。

## 反向代理与子路径

默认服务在根路径运行。要把服务发布到 `https://example.com/keyhub`，请设置 `BASE_PATH=/keyhub`。服务会在该前缀下提供管理台、静态文件、上报 API 和采集 API。

反向代理必须原样转发前缀。不要删除 `/keyhub`。Nginx 示例：

```nginx
location = /keyhub {
    return 308 /keyhub/;
}

location /keyhub/ {
    proxy_pass http://127.0.0.1:8080;
    proxy_http_version 1.1;
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header X-Forwarded-Proto $scheme;
    # 采集客户端使用最长 25 秒的轮询。
    proxy_read_timeout 60s;
}
```

`proxy_pass` 的末尾不能加 `/`。末尾有 `/` 时，Nginx 会删除前缀。

访问 `/keyhub` 会返回 308 到 `/keyhub/`。不要再把 `/` 转发到本服务。

配置前缀后，本文档中的 API 路径都相对于 `BASE_PATH`。例如上报地址为 `https://example.com/keyhub/api/v1/keys`，健康检查为 `https://example.com/keyhub/healthz`。采集客户端的 `KEYHUB_URL` 设为 `https://example.com/keyhub`，不要加末尾斜杠。

## 上报 API

```bash
curl -X POST http://localhost:8080/api/v1/keys \
  -H 'Authorization: Bearer <INGEST_TOKEN>' \
  -H 'Content-Type: application/json' \
  -d '{"key":"sk-...","subscription":"anthropic/console","model":["claude-sonnet-4-5","claude-opus-4-5"]}'
```

字段：

| 字段 | 必填 | 说明 |
| --- | --- | --- |
| `key` | 是 | API Key。去除首尾空白。不能包含换行或控制字符。最长 4096 字符。 |
| `subscription` | 是 | 完整订阅名。格式：供应商标识/订阅标识。区分大小写。同一订阅只保留一个有效 Key。 |
| `model` | 是 | 字符串或字符串数组。最多 32 个模型。用于匹配推送规则。 |

`model` 数组会去除首尾空白、去重并保留顺序。空数组、空字符串或控制字符会被拒绝。

成功响应只包含元数据，不包含任何 Key：

```json
{
  "ok": true,
  "data": {
    "record": {
      "id": 12,
      "subscription": "anthropic/console",
      "model": "claude-sonnet-4-5",
      "models": ["claude-sonnet-4-5", "claude-opus-4-5"],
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

- 相同订阅上报新 Key：旧记录变为 `invalidated`，新记录变为 `active`。
- 相同订阅重复上报相同 Key：刷新上报时间，不创建新记录。
- 相同 Key 更换模型列表：刷新记录。`models_changed` 返回旧列表，旧主模型变化时 `model_changed` 也返回旧值。
- 模型列表按集合比较。顺序变化不算变化。
- `subscription` 大小写敏感。`anthropic/console` 与 `anthropic/Console` 是两个订阅。
- 一个订阅同一时间只能有一个有效 Key。一个 Key 可以关联多个模型。

错误响应：

```json
{"ok":false,"error":{"code":"bad_request","message":"...","field":"key"}}
```

## 推送规则、写入方式与渠道授权

### 规则字段

| 字段 | 必填 | 说明 |
| --- | --- | --- |
| `subscription` | 是 | 订阅模式。匹配完整订阅名。支持 `*`。区分大小写。 |
| `model` | 是 | 模型模式。支持 `*`。Key 的任意一个模型匹配即可。 |
| `channel_id` | 是 | NewAPI 渠道 ID。 |
| `key_mode` | 是 | `replace`（覆盖）或 `append`（追加）。新建表单默认选中 `replace`，但必须提交。 |
| `enabled` | 否 | 默认 `true`。停用规则不参与推送。 |

`POST /api/admin/rules/batch` 使用 `models`（字符串数组）代替 `model`。该接口在一个事务中为每个模型创建一条规则。相同 `subscription`、`model` 和 `channel_id` 的已有规则会被跳过，并在 `skipped` 中返回。管理台的多模型输入使用该接口。每条规则仍只包含一个模型模式。`models` 最多 32 项，按去重前的数组长度计；逐项去除首尾空白并去重。

`PUT /api/admin/rules/{id}/batch` 把一条规则更新为一组模型。当前规则改为 `models` 的第一项；其余模型在同一事务中创建。已有相同组合的规则会被跳过。如果第一项已被其他规则使用，返回 409 `duplicate_record`，`field` 为 `models`。管理台编辑规则时使用该接口。

`*` 匹配零个或多个字符，可以与文本组合：

| 规则 | 匹配 |
| --- | --- |
| `*` | 任意值。 |
| `claude*` | `claude`、`claude-sonnet-4-5`、`claude-opus-4-5`。 |
| `*-4-5` | `claude-sonnet-4-5`、`claude-opus-4-5`。 |
| `anthropic/*` / `claude-*` | 订阅和模型都匹配。 |

规则模型匹配 Key 的任意一个模型。例如 Key 的模型是 `["claude-sonnet-4-5", "qwen-max"]`，规则 `claude-*` 会匹配。

规则编辑器中的渠道列表通过 NewAPI API 实时读取，不使用写死的渠道 ID。没有默认渠道。

**通配规则不是兜底规则**。它会与具体规则同时生效。一个 Key 可以进入多个渠道。

### 按渠道汇总

推送先汇总全部启用规则，再按渠道写入一次。不按规则逐条写入。

每个渠道的计算：

```text
R = 所有覆盖规则匹配的 Key 的并集
A = 所有追加规则匹配的 Key 的并集
final = R ∪ A

如果 R 非空：
    写入方式 = replace
    写入 final
否则如果 A 非空：
    写入方式 = append
    写入 A
否则：
    不推送该渠道
```

- 一个渠道一次推送只发一个 `PUT /api/channel/`。多个规则不会产生多次写入。
- 有覆盖命中时，整渠道按覆盖写入。R 非空时，渠道使用覆盖。追加规则的 Key 也并入 final，一起替换。
- 同一 Key 同时命中覆盖规则和追加规则时，只出现一次，并按覆盖处理。
- R 为空、A 非空时，渠道使用追加。旧 Key 保留。
- 覆盖规则没有匹配 Key 时，不触发覆盖。不能只靠追加 Key 去替换渠道。
- 没有匹配 Key 的渠道不进入推送计划。

界面显示渠道结果账本：

```text
覆盖命中 3 + 追加命中 2 → 写入 5（去重 0）
方式：覆盖。名单外的旧 Key 将删除。
```

“覆盖命中”是 R 的 Key 数。“追加命中”是 A 的 Key 数。“写入”是 final 的 Key 数。去重数是 `R + A - final`。

规则编辑器显示当前渠道结果。它也会提示同渠道其他规则的方式。保存不会阻止混合方式。推送预览显示最终方式、结果账本和最终 Key 列表。

### 覆盖和追加

- 覆盖（`replace`）：重置触发器。本渠道任一启用覆盖规则命中 Key 时，整渠道替换。未被本服务管理的 Key 会丢失。
- 追加（`append`）：仅当本渠道无覆盖命中时保留旧 Key。有覆盖命中时，旧 Key 仍会丢失。
- 追加只添加 Key。不删除旧 Key。已作废的 Key、旧 Key 和人工添加的 Key 都会保留。
- 服务发送的 Key 列表内部去重。NewAPI 多 Key 渠道也会去重。
- 需要清理追加留下的旧 Key 时，请让本渠道出现覆盖命中，或在 NewAPI 中手动处理。

### 渠道授权

授权是渠道级长期许可，不是每次推送确认。授权单位是 `NewAPI Host + 渠道 ID`。一个渠道授权一次，所有指向它的规则共用。授权不会立即推送。

没有匹配 Key 时也可以提前授权。渠道页显示“等待匹配 Key”和“提前授权”。预授权方式取启用规则的最强方式：有启用覆盖规则时用覆盖，否则用追加。提前授权不会立即推送。

授权页状态：

| 状态 | 含义 |
| --- | --- |
| 待授权 | 有启用规则和匹配 Key，可以预览并授权。 |
| 等待匹配 Key | 有启用规则，但没有匹配 Key。可以提前授权。 |
| 规则已停用 | 渠道只有停用规则，没有推送计划。 |
| 已授权 | 授权覆盖当前写入方式。 |
| 已授权 · 等待 Key | 授权仍有效，但当前没有匹配 Key。新 Key 到达后自动参与推送。 |
| 已授权 · 无推送计划 | 授权仍有效，但当前没有启用规则。 |
| 需要重新授权 | 当前计划使用覆盖，但原授权是追加。推送会跳过该渠道。 |

授权弹窗显示 Host、渠道、启用规则、结果账本、写入 Key 和当前写入方式。没有匹配 Key 时显示预授权方式，并允许提前授权。授权请求提交 `expected_host` 和 `expected_key_mode`。服务重新计算计划。值不一致时返回 409。前端提示重新预览。

授权模式单调不降级：

- 覆盖授权可用于覆盖和追加。
- 追加授权只能用于追加。
- 当前覆盖、授权追加时，状态为“需要重新授权”。
- 重新授权时，已有覆盖授权不会降级为追加。

### 不可推送的渠道

推送预检按渠道模式检查：

| 写入方式 | 渠道模式 | Key 数 | 结果 |
| --- | --- | --- | --- |
| replace | 多 Key | 任意 | 允许 |
| replace | 单 Key | 1 | 允许 |
| replace | 单 Key | > 1 | 拒绝 |
| replace | 模式未知 | 1 | 允许 |
| replace | 模式未知 | > 1 | 拒绝 |
| append | 多 Key | 任意 | 允许 |
| append | 单 Key | 任意 | 拒绝 |
| append | 模式未知 | 任意 | 拒绝 |

单 Key 渠道不支持追加。模式未知时，服务不能确认渠道能力，也不支持追加。规则编辑器禁用追加选项。推送预检最终拒绝。授权页显示原因和“查看规则”。

### 推荐流程

1. 在 NewAPI 创建**专用**渠道。需要追加时，启用多 Key 模式。
2. 在设置页保存 NewAPI Host 和令牌。
3. 在“推送规则”创建规则，选择覆盖或追加。渠道从 NewAPI 列表选择，或输入 ID。
4. 让客户端上报 Key，或在管理台添加 Key。
5. 打开“渠道授权”，预览匹配 Key，然后授权。
6. 点击“立即推送”或等待定时推送。
7. 检查 NewAPI 渠道和推送记录。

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

- 推送只处理已授权渠道。未授权渠道不发送请求。
- 当前方式为覆盖、授权方式为追加时，渠道需要重新授权。推送不写入该渠道，并记录一条失败 attempt。该 attempt 的 `attempts=0`。
- 每个渠道的 Key 去重。Key 按上报时间倒序排列，用 `\n` 连接。
- 一个渠道一次推送只发一个 `PUT /api/channel/`。请求体只有 `id`、`key`、`key_mode`。`key_mode` 为 `replace` 或 `append`。NewAPI 其它字段保持不变。
- 成功判定：HTTP 2xx、JSON、`success === true`。如果响应含 `data.id`，必须等于目标渠道 ID。
- 网络错误、HTTP 408、429、5xx 重试。其它 4xx 不重试。3xx 不跟随。
- `Retry-After` 不超过 30 秒时遵守。更长的等待放弃，留给下一次调度。
- 每个渠道独立记录结果。一个渠道失败不影响其它渠道。
- `keys_pushed` 只统计成功写入的 Key。
- NewAPI 响应片段会先替换本次发送的 Key，再截断存储。

运行状态：

| 条件 | 状态 |
| --- | --- |
| 无启用规则，或计划为空 | `skipped` |
| 计划中的渠道全部未授权，且没有需要重新授权的渠道 | `skipped` |
| 没有可写渠道（S 为空）且存在需要重新授权的渠道（R 非空） | `failed` |
| 可写渠道全部成功，且无失败、无重新授权、无未授权 | `success` |
| 有成功，同时有失败、重新授权或未授权 | `partial` |
| 可写渠道全部失败 | `failed` |

- 没有可写渠道（S 为空）且存在需要重新授权的渠道（R 非空）时，run 为 `failed`，即使同时存在未授权渠道（U）。

- 需要重新授权的渠道计入 `channels_total` 和 `channels_failed`。
- 未授权渠道计入 `channels_total`，但不计入失败。只有未授权渠道时，run 为 `skipped`。
- 推送不会授权。`confirm_channels` 已移除。

已知 NewAPI 行为：

- `replace` 只更新 Key 和 `channel_info.multi_key_size`，不会清空类型、模型、分组等字段。
- `append` 保留现有 Key。重复 Key 不增加数量。
- NewAPI 不会自动开启多 Key 模式。
- `multi_key_status_list` 按下标保留。替换后，新 Key 可能继承旧下标的禁用状态。本服务按渠道授权调用“启用全部密钥”，见下文。
- 单 Key 渠道的追加在推送预检被拒绝。规则编辑器也禁用追加。

启用全部密钥：

- 每个渠道授权保存 `enable_all_after_push`。默认值：覆盖开启，追加关闭。
- 写入成功后，服务按以下条件调用一次 `POST /api/channel/multi_key/manage`，action 为 `enable_all_keys`：
  - 授权开启了 `enable_all_after_push`。
  - 渠道是多 Key 渠道。
  - 预检发现禁用 Key，或 NewAPI 没有返回状态表。
- 追加模式默认不调用。追加的新 Key 默认启用；旧 Key 的禁用状态保留。
- 追加模式开启后，会恢复渠道内所有 Key，包括本服务未管理的 Key。
- 调用失败时，该渠道记为失败。错误写明“Key 已写入，但启用全部密钥失败”。
- 运行详情分开显示 Key 写入结果和启用全部结果。`enable_all_count` 是清除的禁用状态数量。

## 管理 API 摘要

所有管理接口需要 `Authorization: Bearer <管理员令牌>`。下表中的路径相对于 `BASE_PATH`。

| 方法与路径 | 说明 |
| --- | --- |
| `GET /api/admin/me` | 验证令牌。 |
| `GET /api/admin/stats` | 概览、配置、渠道授权汇总、下次推送。 |
| `GET/PUT /api/admin/settings` | 读取或保存 NewAPI Host 与令牌。GET 同时返回上报令牌。空 `newapi_token` 保留已保存令牌；非空值替换令牌。`clear_newapi_token: true` 仍可用于 API 清除。设置 `newapi_token` 和 `clear_newapi_token: true` 不能同时提交；同时提交返回 400。Host 变更后，原 Host 的渠道授权失效；改回原 Host 时恢复（期间未在新 Host 上授权）。清除令牌保留授权。 |
| `POST /api/admin/newapi/test` | 测试 NewAPI 连接。body 可带 `newapi_host` 和 `newapi_token`；缺省值使用已保存设置。返回渠道数，不保存设置。连接失败返回 502。 |
| `POST /api/admin/admin-token` | 修改管理员令牌。body `{"new_token":"..."}`。 |
| `POST /api/admin/ingest-token/rotate` | 轮换上报令牌。旧令牌立即失效。 |
| `GET /api/admin/keys?status=active&q=&limit=50&offset=0` | Key 列表。 |
| `POST /api/admin/keys` | 管理台添加 Key。 |
| `POST /api/admin/keys/{id}/invalidate` | 手动作废。 |
| `PUT /api/admin/keys/{id}` | 修改 active Key 的 Key 值。只读取 `{"key":"..."}`；其他字段忽略。订阅、模型、状态与上报时间不变。已作废记录返回 409。 |
| `GET/POST /api/admin/rules` | 规则列表/创建。创建和修改必须携带 `key_mode`。 |
| `POST /api/admin/rules/batch` | 批量创建规则。body 使用 `models` 数组；为每个模型创建一条规则，跳过已存在的组合。 |
| `PUT /api/admin/rules/{id}/batch` | 批量更新规则。当前规则改为 `models` 第一项；其余模型创建为新规则。 |
| `PUT/DELETE /api/admin/rules/{id}` | 修改/删除规则。 |
| `GET /api/admin/newapi/channels` | NewAPI 渠道列表。含 `is_multi_key`、`multi_key_size`、`multi_key_mode`、`disabled_key_count`。 |
| `GET/PUT /api/admin/schedules` | 读取/保存调度。 |
| `GET /api/admin/runs` | 推送记录。 |
| `GET /api/admin/runs/{id}` | 推送详情与渠道结果。渠道结果含 `enable_all_attempted`、`enable_all_success`、`enable_all_http_status`、`enable_all_count`、`enable_all_attempts`、`enable_all_error`。 |
| `GET /api/admin/push/preview` | 推送预览。含授权状态、当前写入方式、`enable_all_after_push`、`replace_key_count`、`append_key_count`、`matching_key_count`、重新授权标记。 |
| `POST /api/admin/push` | 推送。body 为空或 `{"confirm_channels":[]}`。非空 `confirm_channels` 返回 400 `confirm_channels_removed`。 |
| `GET /api/admin/channels/authorizations` | 渠道授权列表与互斥状态汇总。含 `enable_all_after_push`、`replace_key_count`、`append_key_count`、`matching_key_count`、`preauthorize_key_mode`。 |
| `PUT /api/admin/channels/{id}/approval` | 授权指定渠道。body `{"expected_host":"...","expected_key_mode":"replace","enable_all_after_push":true}`。前两个字段必填。`enable_all_after_push` 可选；缺省时覆盖为 `true`，追加为 `false`。没有匹配 Key 时也可提前授权；方式由启用规则推导。 |
| `DELETE /api/admin/channels/{id}/approval` | 撤销授权。 |

授权接口错误码：

- 400 `invalid_expected_key_mode`：`expected_key_mode` 缺失、空值或非法。
- 400 `bad_request`：`enable_all_after_push` 不是布尔值。响应 `field` 为 `enable_all_after_push`。
- 409 `host_changed`：Host 已变化。
- 409 `key_mode_changed`：当前写入方式已变化。响应包含当前模式。
- 409 `channel_not_in_plan`：渠道没有启用规则。

规则 `key_mode` 缺失或非法时返回 400。推送不再自动授权。

`GET /healthz` 无需认证。配置 `BASE_PATH` 后，路径为 `<BASE_PATH>/healthz`。

## 发布

- 推送 `v*` 标签（例如 `v0.4.1`）会触发 `.github/workflows/release.yml`。
- 工作流先校验标签与 `Cargo.toml` 版本，再执行格式检查、Clippy 和测试。通过后，发布构建与 Docker 镜像构建并行执行。
- 工作流把 `x86_64-unknown-linux-gnu`（glibc）二进制归档和 `SHA256SUMS` 发布到 GitHub Release。Docker 镜像和本地 Docker 构建的 Linux 产物是 musl。
- 工作流在原生 amd64 和 arm64 runner 上并行构建镜像，合并两个架构的 digest 后推送 Docker Hub 的 `hason666/newapi-keyhub`。标签为 `latest`、`<version>`、`<major>.<minor>` 和 `v<version>`（例如 `0.4.1`、`0.4`、`v0.4.1`）。需要在仓库 secrets 中配置 `DOCKERHUB_USERNAME` 和 `DOCKERHUB_TOKEN`。令牌需要读写权限。
- 打标签前，只更新 `Cargo.toml` 的版本，再运行 `cargo check` 更新 `Cargo.lock`。页面版本由服务端从 `CARGO_PKG_VERSION` 注入，不需要修改 `src/assets/index.html`。

## 安全

- 首次启动使用 `ADMIN_TOKEN` 或自动生成管理员令牌。不设置 `ADMIN_TOKEN` 时，令牌写入 `admin_initial_credentials.txt`，权限 `0600`。服务不把令牌写入日志。
- 管理员令牌只保存 SHA-256 哈希，比较使用常量时间。修改后旧令牌立即失效。
- 上报令牌保存在数据库，设置页可以查看和轮换。轮换后旧令牌立即失效。
- NewAPI 推送令牌保存在数据库，设置页不回显。令牌留空表示保留；输入新令牌表示替换。
- 设置页提供 NewAPI 连接测试。测试只检查连通性，不会保存设置，也不阻止保存。
- 渠道授权按 `Host + 渠道` 保存。授权是长期许可，不是每次推送确认。
- 授权前必须预览匹配 Key。没有匹配 Key 时可以提前授权，使用启用规则推导的预授权方式。
- 覆盖授权可用于覆盖和追加。追加授权不能用于覆盖。当前覆盖、授权追加时，推送跳过并记录失败。
- 推送不能授权。`confirm_channels` 已移除。
- 修改 NewAPI Host 后，现有渠道授权只对原 Host 有效，防止把授权用到另一个 NewAPI 实例。改回原 Host 时授权恢复（期间未在新 Host 上授权）。规则和写入方式保留。
- 清除 NewAPI 令牌（API）保留渠道授权。重新保存同一 Host 的令牌后继续使用。
- 追加不删除旧 Key。有覆盖命中时，追加规则不能保护旧 Key。
- 上报响应不返回 Key。管理 API 返回完整 Key，仅限已认证管理员。
- 所有 API 响应 `Cache-Control: no-store`。
- 严格 CSP，禁止内联脚本、内联样式和外部资源。
- 前端对外部数据做 HTML 转义。
- 请求体上限 64 KiB。
- SQLite 数据库、WAL、SHM 文件权限为 `0600`。
- 默认监听 `0.0.0.0:8080`。生产环境必须使用防火墙、专用网络或 TLS 反向代理。明文 HTTP 不适合不可信网络。
- 数据库包含明文 NewAPI 令牌、上报令牌和 API Key。备份必须加密并限制访问。恢复旧备份会恢复旧凭据，恢复后应轮换全部令牌。
- 自定义管理员令牌至少 6 个字符；建议使用 32 个以上随机字符。短口令或重复字符会降低离线攻击成本。

## 测试

```bash
cargo test
```

测试覆盖：

- 上报、覆盖、失效、并发、响应脱敏。
- 单模型和多模型上报、模型列表刷新。
- schema v1→v3、v2→v3、V3 失败回滚、已有授权保留。
- 规则精确匹配、`*` 与文本组合、任意模型匹配、去重、分组。
- 规则 `key_mode` 必填、非法值拒绝、单 Key 和未知模式保留追加。
- 计划快照并发、R/A 聚合、同一 Key 同时命中两种规则、R∪A 去重、Key 顺序。
- 渠道授权、撤销、重新授权、Host 和模式变化 409、模式不降级、无匹配 Key 提前授权。
- 管理员令牌修改、上报令牌轮换、首次凭据文件。
- 调度解析与下一次执行时间。
- NewAPI 请求契约、分页、严格成功、重试分类、重定向拒绝、追加请求体。
- 推送编排、预检、重新授权矩阵、部分失败、skipped 限频。
- HTTP 认证、CRUD、设置更新、连接测试、预览、授权、推送。

真实 NewAPI 验收使用 Docker 和临时渠道。验收不修改现有渠道。`.env` 只由测试脚本读取，应用不读取。详见 `docs/adr/0007-testing-strategy.md`。

## 验收记录

2026-12-01：

- `cargo fmt --check`、`cargo test`、`cargo clippy --all-targets -- -D warnings`、`node --check src/assets/app.js`：全部通过。`cargo test` 147 个测试通过。
- 后续修复：保存连接与测试解耦；登录前显示启动态，避免登录页闪现；无匹配 Key 的渠道支持提前授权。
- UI headless Chrome 实测：临时 Rust 服务、临时 mock NewAPI、7 个 Key、2 条混合规则。只读预览显示“有效 Key 7、未匹配 1、涉及渠道 1、将写入 Key 6”，合计为“覆盖命中 6 + 追加命中 1 → 写入 6（去重 1）”。可展开其余 Key，可展开未匹配 Key。手动推送仍显示“推送已授权渠道”。无控制台错误。
- UI headless Chrome 提前授权实测：初始登录页隐藏，启动态可见；两个无 Key 渠道显示“预授权 覆盖”和“预授权 追加”。点击“提前授权”后状态变为“已授权 · 等待 Key”。

2026-11-30：

- `cargo fmt --check`、`cargo test`、`cargo clippy --all-targets -- -D warnings`、`node --check src/assets/app.js`：全部通过。`cargo test` 141 个测试通过。
- 真实 NewAPI v1.0.0-rc.52 临时渠道验收：
  - 读取 #29（单 Key）、#2（多 Key，2 个 Key）、#1（多 Key，1 个 Key）元数据。模式与预期一致。
  - 临时多 Key 渠道：追加保留初始 Key。重复追加不增加重复 Key。覆盖写入 R ∪ A，最终 4 个 Key。
  - 混合规则：同一 Key 同时匹配覆盖和追加规则时只出现一次。渠道方式为覆盖。一个渠道一次推送只有 1 个 PUT。
  - 重新授权：授权追加后改计划为覆盖。预览显示“需要重新授权”。推送不写入该渠道，run 为 `failed`，attempt 的 `attempts=0`。重新授权覆盖后推送成功。
  - 临时单 Key 渠道：追加在预检被拒绝，没有写入，渠道 Key 哈希不变。无匹配 Key 时授权返回 409。
  - 渠道 #2 的 Key SHA-256 与可见字段在测试前后一致。临时渠道全部删除。
- UI headless Chrome 实测：真实 Rust 服务和真实 NewAPI 下 39 项检查通过。覆盖渠道授权页、规则编辑器写入方式、单 Key 追加禁用、推送预览分组、令牌更新、刷新、静态页头、390px 布局。无控制台错误。
- Docker 实测：`docker compose build` 成功。临时容器使用 18080 端口和临时卷启动。`/healthz` 正常。容器以 uid 10001 运行。`/data` 权限为 `700`，凭据文件和数据库权限为 `600`。测试后删除临时容器和卷。现有 `newapi-keyhub` 容器未重建。

## 架构

```text
POST /api/v1/keys
        |
        v
   SQLite api_keys  --->  管理台 / 管理 API
        |
        v
  计划快照（active keys + rules + approvals）
        |
        v
  按渠道聚合 R/A，计算最终 key_mode
        |
        v
  渠道授权检查（Host + 当前模式）
        |
        v
  GET /api/channel/{id}（预检：多 Key / 单 Key / 未知）
        |
        v
  PUT /api/channel/（每渠道一次，key_mode=replace|append）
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
- [ADR 0011：规则写入方式与渠道授权](docs/adr/0011-rule-key-mode-and-channel-authorization.md)
- [ADR 0012：推送历史保留与数据库清理](docs/adr/0012-push-history-retention.md)
- [ADR 0013：客户端拉取式主动采集](docs/adr/0013-client-pull-collection.md)
- [ADR 0014：业务术语改为订阅与 API v6](docs/adr/0014-subscription-terminology-and-api-v6.md)
- [ADR 0015：推送后启用全部密钥](docs/adr/0015-enable-all-keys-after-push.md)
- [ADR 0016：订阅单一名称与显式脚本映射](docs/adr/0016-single-subscription-name.md)
- [ADR 0017：临时容器与单命令客户端](docs/adr/0017-ephemeral-client.md)
- [ADR 0018：JSON 协议与客户端直接上报](docs/adr/0018-json-protocol-and-direct-report.md)

## 已知限制

- 单实例。不要多个进程共享同一 SQLite 文件。
- 不支持多用户、角色或 per-subscription Token。
- 推送历史有自动保留策略。默认保留 90 天和 2000 条，可在设置页修改。Key 历史仍无自动清理。
- 追加不删除旧 Key、已作废 Key 或人工添加的 Key。需要清理时，请改用覆盖，或在 NewAPI 中手动处理。
- 有覆盖命中时，整渠道按覆盖写入。追加规则不能保护旧 Key 或未由本服务管理的 Key。
- 单 Key 渠道不支持追加。模式未知的渠道不支持追加。单 Key 渠道不能写入多个 Key。
- 当前方式从追加变为覆盖时，必须重新授权。正在运行的推送继续使用开始时的计划。
- 作废 Key 不会立即从 NewAPI 移除。下一次覆盖推送会移除它；如果没有任何有效 Key，需要在 NewAPI 侧处理残留。
- 通配规则与具体规则叠加。配置时请检查预览。
- 管理员令牌使用 SHA-256 存储，不是内存困难哈希。请使用随机高熵令牌。
- 修改 NewAPI Host 后，原 Host 的授权不再生效；改回原 Host 时恢复（期间未在新 Host 上授权）。正在运行的推送继续使用旧配置，下一次操作使用新配置。
- 管理台界面用逗号分隔多个模型，模型名本身含逗号时请直接调用 API 使用字符串或单元素数组。
