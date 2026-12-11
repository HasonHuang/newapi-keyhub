# KeyHub 采集客户端

`keyhub-collect.sh` 从 KeyHub 服务端领取采集任务。它在本机运行订阅脚本，然后上报结果。脚本只使用 POSIX `sh`。它不需要 SQLite、`jq` 或 Node.js。

每次 cron 运行只做一轮：长轮询、执行订阅、上报结果。它不留常驻进程。

在管理台的“设置 → 主动采集”中启用功能。步骤见 [docs/usage.md](../docs/usage.md) 的“主动采集”一章。

## 文件

| 文件 | 作用 |
| --- | --- |
| `keyhub-collect.sh` | 客户端主脚本 |
| `agent.env.example` | 配置示例 |
| `subscriptions.conf.example` | 订阅映射示例 |
| `test/run.sh` | 本地测试 |

## 安装

1. 复制 `keyhub-collect.sh` 到 `/usr/local/bin/`。
2. 创建配置目录和脚本目录。

```sh
mkdir -p /etc/keyhub/scripts
chmod 700 /etc/keyhub /etc/keyhub/scripts
```

3. 复制配置示例和订阅映射示例。

```sh
cp client/agent.env.example /etc/keyhub/agent.env
cp client/subscriptions.conf.example /etc/keyhub/subscriptions.conf
chmod 600 /etc/keyhub/agent.env /etc/keyhub/subscriptions.conf
```

4. 写入客户端令牌。令牌来自管理台。文件的权限必须为 `0600`。

```sh
printf '%s\n' 'THE_TOKEN' > /etc/keyhub/agent.token
chmod 600 /etc/keyhub/agent.token
```

5. 检查本地配置。

```sh
sh /usr/local/bin/keyhub-collect.sh check
```

## 配置

脚本默认读取 `/etc/keyhub/agent.env`。设置 `KEYHUB_AGENT_ENV` 可以改用其他文件。

必填项：

| 键 | 说明 |
| --- | --- |
| `KEYHUB_URL` | 服务地址。必须使用 `https://`。`http://` 只允许回环主机：`localhost`、`127.0.0.1`、`[::1]`、`::1`。可以包含路径前缀，例如 `https://example.com/keyhub`。不要加末尾斜杠。 |
| `KEYHUB_TOKEN_FILE` | 令牌文件路径。权限必须为 `0600` 或更严格。 |

可选项：

| 键 | 默认值 | 说明 |
| --- | --- | --- |
| `POLL_TIMEOUT_MS` | `25000` | 长轮询等待时间，单位毫秒。 |
| `HTTP_TIMEOUT_SECS` | `35` | curl 总超时，单位秒。 |
| `SUBSCRIPTION_TIMEOUT_SECS` | `5` | 单个订阅脚本的执行上限，单位秒。 |
| `MAX_SUBSCRIPTIONS_PER_JOB` | `8` | 每次上报的订阅上限。范围为 `1..=8`。服务端最多接受 8 个。 |
| `LOCK_DIR` | 运行时目录下的锁目录 | 防止两个实例同时运行。 |
| `SUBSCRIPTIONS_FILE` | `/etc/keyhub/subscriptions.conf` | 订阅映射文件。 |
| `RUN_BUDGET_SECS` | `120` | 单次运行预算，单位秒。用于清理残留锁。 |

配置是 shell 语法。脚本用 `.` 读取它。请只让受信用户写入该文件。

客户端通过请求头发送令牌，并在请求正文中发送 Key。远程连接必须使用 `https://`。`http://` 只允许回环主机，因为回环流量不离开本机。

## 订阅

订阅映射文件把完整订阅名指向本地脚本或环境变量。格式：

```text
完整订阅名=脚本绝对路径
完整订阅名=env:变量名
```

示例：

```text
mac/console=/etc/keyhub/scripts/get-key.sh
mac/main=env:OPENAI_API_KEY
```

前缀 `mac` 必须是本客户端的 slug。一个客户端只接受自己的前缀。

订阅名与脚本文件名没有关系。脚本可以放在任意目录，文件名任意。客户端只上报映射表中的订阅名。服务端不下发路径。

映射规则：

- 每行一个映射。空行和以 `#` 开头的行忽略。
- 订阅名必须符合 `客户端标识/订阅标识`，且客户端标识必须是本客户端的 slug。
- 脚本路径必须是绝对路径，且不能包含空格。
- `env:` 后面的变量名只能包含字母、数字和下划线，且不能以数字开头。
- 同一订阅名只取第一行。
- 服务端订阅名必须与映射表中的名称一致。映射缺少名称时，任务项上报 `unavailable`。映射存在但脚本或环境变量缺失时，客户端上报 `not_found`。

### 脚本订阅

脚本必须满足以下条件。否则客户端上报 `permission_denied`。

- 脚本属于运行客户端的用户。
- 脚本权限为 `0700`。组和其他用户不能有权限。
- 所有者必须有执行权限。

```sh
chown agent:agent /etc/keyhub/scripts/get-key.sh
chmod 700 /etc/keyhub/scripts/get-key.sh
```

脚本的约定：

- 退出码 `0` 表示成功。
- 第一行输出 Key。脚本会去掉行尾空白。行首空格属于 Key。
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

环境变量订阅适合 systemd 或 launchd 注入密钥的场景。

## 命令

```sh
keyhub-collect.sh          # 同 run
keyhub-collect.sh run      # 轮询一次。有任务就执行并上报。
keyhub-collect.sh check    # 发送 CHECK。它执行本地检查，不执行订阅脚本。
```

`check` 输出示例：

```text
client: cli_ab12 active
subscription mac/console: available (local: script)
subscription mac/main: missing (local: env (not set))
token file: ok
config: ok
```

## 运行方式

每次运行只做一轮。脚本先加锁，再发一次长轮询。`POLL_TIMEOUT_MS` 默认为 `25000`。服务端最多持有请求 25 秒。`HTTP_TIMEOUT_SECS` 默认为 `35`。它必须大于轮询时间。

- `IDLE`：当前没有任务。脚本退出 `0`。
- `COLLECT`：收到任务。脚本执行订阅脚本，然后调用 `/send` 上报结果。

`run` 需要锁。`check` 不需要锁。它不领取任务，也不执行订阅。

## 退出码

| 码 | 含义 |
| --- | --- |
| `0` | 成功、`IDLE` 或 `check` 成功。 |
| `2` | 配置错误、参数错误、服务端 404 或协议版本不支持（HTTP 426）。 |
| `3` | 认证失败，或客户端被禁用、吊销。 |
| `4` | 结果已上报，但至少一个订阅失败。 |
| `5` | 网络或服务端错误。结果未确认。协议版本错误除外。 |
| `6` | 另一个实例持有锁，或服务端返回 `already_polling`。 |

## 锁

脚本用 `mkdir "$LOCK_DIR"` 获取锁。锁目录内的 `pid` 文件记录进程号。`.keyhub-agent-lock` 文件记录锁所有者。

- 如果 `pid` 对应的进程存活，脚本退出 `6`。
- 如果进程已死，脚本检查锁目录后删除残留锁并重试一次。
- 如果没有 `pid` 文件，脚本只在目录足够旧时清理它。
- 清理前脚本检查目录：路径非空，不是 `/`、`.`、`..`，不以 `/` 结尾，属于当前用户，且含 `.keyhub-agent-lock` 文件。任一检查失败时，脚本退出 `6`，不删除目录。
- 脚本先删除已知文件，再调用 `rmdir`。需要时最后才用 `rm -rf`。
- 脚本在 `EXIT`、`INT`、`TERM` 时删除自己的锁。脚本核对标记文件中的进程号。

`SIGKILL` 会留下残留锁。下一次运行会自动清理。

## 定时运行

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
ExecStart=/usr/local/bin/keyhub-collect.sh run
EnvironmentFile=-/etc/keyhub/agent.env
```

服务单元使用专用用户。令牌文件、订阅映射文件、脚本和运行目录必须属于 `keyhub-agent`。`/etc/keyhub` 与 `agent.token` 的权限为 `0700`、`0600`。如果使用 systemd 用户单元，请把服务放入对应用户的 `~/.config/systemd/user/`。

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

- 令牌只放在权限为 `0600` 的文件中。
- 客户端不把令牌写入日志、锁目录或 URL。
- 客户端用 `Authorization: Bearer` 请求头发送令牌。
- 结果临时文件的权限为 `0600`。脚本退出时删除它。
- Key 只出现在发往服务端的正文中。
- 订阅脚本以运行客户端的用户身份执行。请限制该用户的权限。

## 故障排查

| 现象 | 检查 |
| --- | --- |
| 退出码 `2` | 配置文件、令牌文件或令牌权限。 |
| 退出码 `3` | 令牌是否吊销。客户端是否禁用。 |
| 退出码 `2`，HTTP 426 | 客户端与服务端协议版本不匹配。升级客户端。 |
| 退出码 `5` | 服务地址、网络、代理和协议版本。 |
| 退出码 `6` | 是否有另一个实例。锁目录是否残留。 |
| 订阅为 `unavailable` | 服务端请求的订阅是否在映射表中。 |
| 订阅为 `not_found` | 脚本文件是否存在。环境变量是否为空。 |
| 订阅为 `permission_denied` | 脚本是否属于当前用户。脚本权限是否为 `0700`。所有者是否有执行权限。 |
| 订阅为 `timeout` | 脚本是否超过 `SUBSCRIPTION_TIMEOUT_SECS`。 |
| 订阅为 `bad_format` | 输出第一行是否为 Key。输出是否含控制字符。 |
| 订阅为 `multiple_keys` | 输出是否多于两行非空内容。 |
