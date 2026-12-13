# KeyHub 采集客户端

`keyhub-collect.sh` 有两种上报方式。`run` 从 KeyHub 服务端领取采集任务，在本机运行订阅脚本，然后上报结果。`report` 直接上报映射中的 Key，不领取任务。脚本只使用 POSIX `sh`。它不需要 SQLite、`jq` 或 Node.js。

`run` 每次只做一轮：长轮询、执行订阅、上报结果。`report` 对每个订阅发送一次上报请求。它们都不留常驻进程。

客户端与服务端使用 JSON（protocol 2）。请求和响应都走 `/api/agent/v1`。

客户端不需要 `/etc`、systemd 或持久磁盘。临时容器和普通主机使用同一套逻辑。

在管理台的“设置 → 采集客户端”中启用功能。步骤见 [docs/usage.md](../docs/usage.md) 的“采集客户端”一章。

## 文件

| 文件 | 作用 |
| --- | --- |
| `keyhub-collect.sh` | 客户端主脚本 |
| `agent.env.example` | 文件配置示例 |
| `subscriptions.conf.example` | 订阅映射示例 |
| `test/run.sh` | 本地测试 |

## 快速运行

临时容器或 CI 不需要安装。最简配置只需要四项：服务地址、令牌、订阅名和 Key。

```sh
export KEYHUB_URL=https://keyhub.example.com
export KEYHUB_TOKEN='客户端令牌'
export KEYHUB_SUBSCRIPTIONS='mac/main'
export KEYHUB_SUBSCRIPTION_KEY="$OPENAI_API_KEY"

sh client/keyhub-collect.sh check
sh client/keyhub-collect.sh run
sh client/keyhub-collect.sh report
```

`run` 领取批次任务。`report` 直接上报，不领取任务。每 4 到 8 小时上报一次时，用 `report`。`run` 受服务端任务截止时间限制。

订阅名不带等号时，客户端从 `KEYHUB_SUBSCRIPTION_KEY` 读取 Key。

映射也可以指向脚本或指定的环境变量：

```sh
export KEYHUB_SUBSCRIPTIONS='mac/console=/app/console.sh
mac/main=env:OPENAI_API_KEY'
```

`check` 检查本地配置、依赖和映射，然后向服务端确认令牌和前缀。它不执行订阅脚本。

## 配置文件

如果环境变量不够用，用 `KEYHUB_AGENT_ENV` 指定一个配置文件：

```sh
KEYHUB_AGENT_ENV=/app/agent.env sh keyhub-collect run
```

配置示例见 `agent.env.example`。配置文件是 shell 脚本。环境变量优先于文件。

## 配置

配置来源优先级：

1. 环境变量。
2. `KEYHUB_AGENT_ENV` 指向的文件。

没有设置 `KEYHUB_AGENT_ENV` 时，客户端不读取配置文件。客户端只从环境变量取值。客户端没有默认配置文件。客户端不读取固定的 `/etc` 路径。`KEYHUB_AGENT_ENV` 为空时，客户端把它当作未设置。客户端仍会读取 `KEYHUB_TOKEN_FILE` 和 `KEYHUB_SUBSCRIPTIONS_FILE` 指向的文件。

如果 `KEYHUB_AGENT_ENV` 或 `KEYHUB_SUBSCRIPTIONS_FILE` 指向的文件不存在或不可读，客户端退出 `2`。如果缺少 `KEYHUB_URL` 或令牌，客户端也退出 `2`。如果未设置订阅映射，客户端使用空映射。`run` 和 `check` 会在标准错误输出警告。轮询会把该客户端的全部订阅标记为不可用。

必填项：

| 键 | 说明 |
| --- | --- |
| `KEYHUB_URL` | 服务地址。必须使用 `https://`。`http://` 只允许回环主机：`localhost`、`127.0.0.1`、`[::1]`、`::1`。可以包含路径前缀，例如 `https://example.com/keyhub`。不要加末尾斜杠。 |
| `KEYHUB_TOKEN` 或 `KEYHUB_TOKEN_FILE` | 客户端令牌。二选一。文件权限必须为 `0600` 或更严格。 |

可选项：

| 键 | 默认值 | 说明 |
| --- | --- | --- |
| `KEYHUB_SUBSCRIPTIONS` 或 `KEYHUB_SUBSCRIPTIONS_FILE` | 空映射 | 订阅映射。二选一。没有设置时使用空映射。 |
| `KEYHUB_SUBSCRIPTION_KEY` | 空 | 只写订阅名时的默认 Key。读取后立即 `unset`。 |
| `KEYHUB_HOME` | `$TMPDIR/keyhub-agent-<uid>` | 临时文件和锁目录。必须属于当前用户，组和其他用户不可写，且不能是符号链接。 |
| `LOOP_INTERVAL_SECS` | `1` | `loop` 两轮之间的间隔。 |
| `POLL_TIMEOUT_MS` | `25000` | 长轮询等待时间，单位毫秒。 |
| `HTTP_TIMEOUT_SECS` | `35` | curl 总超时，单位秒。必须大于 `POLL_TIMEOUT_MS`。 |
| `LOCK_DIR` | `KEYHUB_HOME` 下的锁目录 | 防止两个 `run` 实例同时运行。不能是符号链接。`report` 使用 `KEYHUB_HOME/report.lock`。 |
| `RUN_BUDGET_SECS` | `120` | 残留锁的等待基准，单位秒。没有 `pid` 文件时，超过 `RUN_BUDGET_SECS + 60` 秒的锁目录才会被清理。 |

配置文件是 shell 脚本。客户端用 `.` 读取配置文件。变量语法与普通 sh 脚本相同。

- `${VAR}`、`${VAR:-默认值}`、`$(命令)` 都可以使用。
- 客户端以 `set -eu` 运行。如果引用未设置的变量，客户端退出。如果变量可能为空，使用 `${VAR:-}`。
- 文件中的赋值是客户端的 shell 变量。
- 新变量默认不导出。订阅脚本和 `env:` 映射只能读取已导出的变量。需要时，使用 `export`。
- 读取文件后，客户端恢复 `set -eu`。如果文件开启 `allexport` 或 `xtrace`，客户端关闭它们。启动时已开启的选项保留。
- 请只让受信用户写入配置文件。不要在 `set -x` 之后写密钥。

环境变量与文件同时提供同一设置时，环境变量生效。同一层不能同时设置 `KEYHUB_TOKEN` 和 `KEYHUB_TOKEN_FILE`。同一层也不能同时设置 `KEYHUB_SUBSCRIPTIONS` 和 `KEYHUB_SUBSCRIPTIONS_FILE`。

客户端通过请求头发送令牌。客户端在请求正文中发送 Key。远程连接必须使用 `https://`。`http://` 只允许回环主机，因为回环流量不离开本机。

## 订阅

订阅映射文件为完整订阅名指定本地脚本、环境变量或默认 Key。格式：

```text
完整订阅名
完整订阅名=脚本绝对路径
完整订阅名=env:变量名
```

示例：

```text
mac/main
mac/console=/app/scripts/get-key.sh
mac/backup=env:BACKUP_KEY
```

只有订阅名时，客户端从 `KEYHUB_SUBSCRIPTION_KEY` 读取 Key。多个订阅需要不同 Key 时，使用 `env:变量名`。

前缀 `mac` 必须是本客户端的 slug。一个客户端只接受自己的前缀。

订阅名与脚本文件名没有关系。脚本可以放在任意目录，文件名任意。客户端只上报映射表中的订阅名。服务端不下发路径。

映射规则：

- 每行一个映射。空行和以 `#` 开头的行忽略。
- 订阅名必须符合 `客户端标识/订阅标识`，且客户端标识必须是本客户端的 slug。
- 只有订阅名时，Key 从 `KEYHUB_SUBSCRIPTION_KEY` 读取。变量为空时上报 `not_found`。
- 脚本路径必须是绝对路径，且不能包含空格。
- `env:` 后面的变量名只能包含字母、数字和下划线，且不能以数字开头。
- 同一订阅名只取第一行。
- 最多上报 32 个订阅。一次任务最多执行 8 个。超过 32 个时，`check` 报错。
- 服务端订阅名必须与映射表中的名称一致。映射缺少名称时，服务端把任务项标为 `unavailable`。映射存在但脚本或环境变量缺失时，客户端上报 `not_found`。

### 脚本订阅

脚本必须满足以下条件。否则客户端上报 `permission_denied`。

- 脚本解引用后是普通文件。
- 所有者可执行。
- 组和其他用户不可写。
- 允许 root 所有的只读脚本。例如 Kubernetes ConfigMap。
- 组和其他用户可读会暴露脚本内容。不要在脚本里写死 Key。

```sh
chown agent:agent /app/scripts/get-key.sh
chmod 755 /app/scripts/get-key.sh
```

脚本的约定：

- 退出码 `0` 表示成功。
- 第一行输出 Key。客户端和服务端会去掉 Key 两端的空白。
- 只输出一行。额外的非空行会被当作多个 Key，并上报 `multiple_keys`。
- 标准输出上限为 4 KiB。超过上限时上报 `too_large`。
- 退出码 `1` 表示命令失败。
- 退出码 `2` 表示输出格式错误。
- 退出码 `124` 表示超时。
- 退出码 `126`、`127` 分别表示无权限、找不到命令。

脚本的标准错误写入临时日志。脚本不把 Key 写到标准错误。

示例：

```sh
#!/bin/sh
set -eu
printf '%s\n' "$MY_API_KEY"
```

### 环境变量订阅

映射目标写成 `env:变量名`。客户端用 `printenv` 读取它。变量为空或不存在时上报 `not_found`。

只写订阅名时，客户端使用 `KEYHUB_SUBSCRIPTION_KEY`。它适合容器 Secret 直接注入：

```sh
export KEYHUB_SUBSCRIPTION_KEY="$OPENAI_API_KEY"
```

客户端读取后立即 `unset` 这个变量。订阅脚本不会继承它。其他 `env:` 变量保持可见。

环境变量订阅适合 systemd、launchd 或容器 Secret 注入密钥的场景。

## 命令

```sh
keyhub-collect.sh          # 同 run
keyhub-collect.sh run      # 轮询一次。有任务就执行并上报。
keyhub-collect.sh check    # 本地检查，再发送 check。它不执行订阅脚本。
keyhub-collect.sh report   # 直接上报映射中的 Key。它不领取任务。
keyhub-collect.sh loop     # 反复执行 run。用于常驻容器。
```

`check` 输出示例：

```text
client: cli_ab12 active
subscription mac/console: available (local: script)
subscription mac/main: missing (local: env (not set))
token: env
config: ok
```

## 运行方式

`run` 每次只做一轮。脚本先加锁，再发一次长轮询。`POLL_TIMEOUT_MS` 默认为 `25000`。服务端最多持有请求 25 秒。`HTTP_TIMEOUT_SECS` 默认为 `35`。它必须大于轮询时间。

- 服务端返回 `idle`：当前没有任务。脚本退出 `0`。
- 服务端返回 `collect`：收到任务。脚本执行订阅脚本，然后调用 `/send` 上报结果。

`run` 需要锁。`check` 不需要锁。它不领取任务，也不执行订阅。

`report` 不轮询。它对映射中的每个订阅调用 `/report`。它需要锁，锁路径为 `$KEYHUB_HOME/report.lock`。有本地 Key 时，脚本发送 `{"protocol":2,"subscription":"...","key":"..."}`。没有本地 Key 时，脚本不发送请求，并记为失败。服务端没有的订阅返回 `subscription_not_configured`。管理员开启“允许上报新订阅”后，服务端新增订阅并保存 Key。新订阅没有模型，不参与推送匹配。所有订阅处理后，脚本输出 `report: N ok, M failed`。至少一个订阅失败时，脚本退出 `4`。

## 退出码

| 码 | 含义 |
| --- | --- |
| `0` | 成功、`idle`、`check` 成功，或 `report` 全部成功。 |
| `2` | 配置错误、参数错误、令牌格式错误、订阅名前缀错误、服务端 404 或协议版本不支持（HTTP 426）。 |
| `3` | 认证失败，或客户端被禁用、吊销。 |
| `4` | 结果或报告已发送，但至少一个订阅失败。`loop` 继续下一轮。 |
| `5` | 网络或服务端错误。结果未确认。`loop` 会退避。 |
| `6` | 另一个实例持有锁，或服务端返回 `already_polling`。 |

脚本把错误原因写入标准错误。常见信息包括 `authentication failed`、`cannot reach the server`、`invalid server response` 和 `cannot acquire lock`。认证失败信息显示 `token: env` 或 `token: file`。`env` 表示环境变量覆盖了配置文件。

## 锁

脚本用 `mkdir "$LOCK_DIR"` 获取锁。锁目录内的 `pid` 文件记录进程号。`.keyhub-agent-lock` 文件记录锁所有者。

`run` 使用 `LOCK_DIR`。`report` 使用 `$KEYHUB_HOME/report.lock`。两个锁互不影响。`check` 不使用锁。

- 如果 `pid` 对应的进程存活，脚本退出 `6`。脚本不抢走存活实例的锁。
- 如果进程已死，脚本检查锁目录后删除残留锁并重试一次。
- 如果没有 `pid` 文件，脚本只在目录足够旧时清理它。阈值是 `RUN_BUDGET_SECS + 60` 秒。
- 清理前脚本检查目录：路径非空，不是 `/`、`.`、`..`，不以 `/` 结尾，属于当前用户。目录可以为空，或含 `.keyhub-agent-lock` 或 `pid` 文件。目录含未知文件时，脚本退出 `6`，不删除目录。
- 脚本先删除已知文件，再调用 `rmdir`。需要时最后才用 `rm -rf`。
- 脚本在 `EXIT`、`INT`、`TERM` 时删除自己的锁。脚本核对标记文件中的进程号。

`SIGKILL` 会留下残留锁。下一次运行会自动清理。如果 `pid` 被其他进程复用，脚本会一直退出 `6`。确认没有实例运行后，删除锁目录。

## 容器运行

| 场景 | 命令 | 注意 |
| --- | --- | --- |
| Kubernetes CronJob | `keyhub-collect run` | 最小间隔 1 分钟。设置 `concurrencyPolicy: Forbid`。 |
| Deployment / Compose | `keyhub-collect loop` | 一个客户端只运行一个副本。 |
| CI / 一次性容器 | `keyhub-collect run` | 没有任务时退出 0。 |
| 每 4 到 8 小时上报 | `keyhub-collect report` | 按映射直接上报。不领取任务。 |

- 镜像需要 `curl` 和 CA 证书。例如 Alpine 安装 `curl` 和 `ca-certificates`。
- 同一个客户端不能并发轮询。并发请求返回 409。
- 令牌用 Secret 环境变量注入。使用文件时，权限为 `0600` 或更严格。
- `KEYHUB_HOME` 必须可写。同一台主机运行多个客户端时，为每个客户端设置不同的 `KEYHUB_HOME`。
- `docker stop` 可能等待一次长轮询（默认 25 秒）。宽限期不足时容器发送 `SIGKILL`。下一次运行清理残留锁。
- 容器重建后使用同一个令牌。不要依赖本地状态。

## 普通主机

cron 建议每 30 秒运行一次。轮询最多等待 25 秒，所以两次运行可以衔接。

```cron
* * * * * /usr/local/bin/keyhub-collect.sh run >/dev/null 2>&1
* * * * * sleep 30; /usr/local/bin/keyhub-collect.sh run >/dev/null 2>&1
```

systemd timer 示例：

```ini
# /etc/systemd/system/keyhub-collect.service
[Unit]
Description=KeyHub collect agent

[Service]
Type=oneshot
User=keyhub-agent
Group=keyhub-agent
Environment=KEYHUB_AGENT_ENV=/app/agent.env
ExecStart=/usr/local/bin/keyhub-collect.sh run
```

不要在 unit 中使用 `EnvironmentFile`。客户端自己读取配置文件。systemd 不展开文件中的 `$(...)` 等 shell 语法。环境变量会覆盖文件值。

服务单元使用专用用户。配置文件、令牌文件、订阅映射文件和运行目录必须属于 `keyhub-agent`。脚本可以属于 root，但组和其他用户不可写。如果使用 systemd 用户单元，请把服务放入对应用户的 `~/.config/systemd/user/`。

```ini
# /etc/systemd/system/keyhub-collect.timer
[Unit]
Description=Run KeyHub collect agent every 30 seconds

[Timer]
OnBootSec=10s
OnUnitActiveSec=30s

[Install]
WantedBy=timers.target
```

代理必须在客户端之前断开。代理读超时应大于 `HTTP_TIMEOUT_SECS`。否则客户端会把代理超时当成网络错误。

## 安全

- 令牌文件必须为 `0600` 或更严格。容器优先使用 Secret 环境变量。
- 环境变量中的令牌会出现在 `/proc/<pid>/environ`。客户端在运行订阅脚本前 `unset KEYHUB_TOKEN`。
- `KEYHUB_SUBSCRIPTION_KEY` 读取后立即 `unset`。订阅脚本不会继承它。
- 客户端不把令牌写入日志、锁目录或 URL。
- 客户端用 curl 配置文件发送 `Authorization: Bearer` 请求头，令牌不出现在命令行参数中。
- 结果临时文件的权限为 `0600`。脚本退出时删除它。
- 客户端对结果和报告正文中的引号、反斜杠做 JSON 转义。Key 不会拆开 JSON 结构。
- Key 只出现在发往服务端的正文中。
- 订阅脚本以运行客户端的用户身份执行。请限制该用户的权限。

## 故障排查

| 现象 | 检查 |
| --- | --- |
| 退出码 `2` | 配置、依赖、令牌格式、令牌权限、订阅名前缀或协议版本（HTTP 426）。 |
| 退出码 `3` | 令牌是否已轮换或吊销。客户端是否停用。环境变量是否覆盖配置文件中的新令牌。 |
| 退出码 `4` | 本轮完成，但至少一个订阅失败。`report` 查看标准错误；`loop` 会继续。 |
| 退出码 `5` | 服务地址、网络和代理。 |
| 退出码 `6` | 是否有另一个实例。`run` 检查 `LOCK_DIR`，`report` 检查 `KEYHUB_HOME/report.lock`。 |
| 订阅为 `permission_denied` | 脚本解引用后是否为普通文件。所有者是否可执行。组和其他用户是否可写。 |
| 订阅为 `unavailable` | 客户端最近一次上报的映射是否包含这个订阅名。 |
| 订阅为 `not_found` | 脚本文件是否存在。环境变量是否为空。 |
| `subscription_not_configured` | 服务端订阅是否存在、已启用并设置模型。开启“允许上报新订阅”后，直接上报未知订阅会新增订阅并保存 Key。 |
| 订阅为 `timeout` | 脚本是否超过服务端下发的单订阅执行时限。 |
| 订阅为 `bad_format` | 输出第一行是否为 Key。输出是否含控制字符。 |
| 订阅为 `multiple_keys` | 输出是否多于两行非空内容。 |
