# ADR 0017：临时容器与单命令客户端

- 状态：已接受
- 日期：2026-12-12
- 适用版本：0.9.2

## 背景

采集客户端可能运行在临时容器、非 Linux 主机或 CI。此类环境可能没有 `/etc`、systemd、cron 或持久磁盘。客户端只能执行 POSIX shell 脚本。

旧客户端依赖固定的配置文件和令牌文件路径。这不符合临时容器的运行方式。

## 决策

### 1. 单命令模型

客户端是一条命令。`run` 执行一轮：长轮询、执行订阅、上报结果、退出。它不留常驻进程。

命令固定为：

- `check`：本地预检，再发送 check。
- `run`：执行一轮。
- `report`：直接上报映射中的 Key。见 ADR 0018。
- `loop`：反复执行 `run`。用于常驻容器。

### 2. 环境变量优先

连接配置优先使用环境变量：

- `KEYHUB_URL`
- `KEYHUB_TOKEN` 或 `KEYHUB_TOKEN_FILE`
- `KEYHUB_SUBSCRIPTIONS` 或 `KEYHUB_SUBSCRIPTIONS_FILE`
- `KEYHUB_HOME`

配置优先级：环境变量 > `KEYHUB_AGENT_ENV` 文件。

`KEYHUB_HOME` 默认为 `$TMPDIR/keyhub-agent-<uid>`。客户端不需要 `/etc` 或持久磁盘。`KEYHUB_HOME` 和 `LOCK_DIR` 不能是符号链接。没有设置映射时，客户端使用空映射。

### 2.1 最简配置

映射的一行可以只有订阅名。此时 Key 从 `KEYHUB_SUBSCRIPTION_KEY` 读取：

```text
anthropic/main
```

容器与 CI 只需四项：`KEYHUB_URL`、`KEYHUB_TOKEN`、`KEYHUB_SUBSCRIPTIONS`、`KEYHUB_SUBSCRIPTION_KEY`。`agent.env` 可以用 `KEYHUB_SUBSCRIPTION_KEY=$OPENAI_API_KEY` 读取注入的变量。

客户端读取 `KEYHUB_SUBSCRIPTION_KEY` 后立即 `unset`。订阅脚本不继承它。多个订阅需要不同 Key 时，继续使用 `env:变量名`。

### 3. 脚本权限

脚本按最终文件校验：

- 解引用后是普通文件。
- 所有者可执行。
- 组和其他用户不可写。
- 允许 root 所有的只读脚本。

组和其他用户可读会暴露脚本内容。文档要求不要在脚本中写死 Key。

### 4. 令牌处理

- 环境变量中的令牌读取后立即 `unset`，避免订阅脚本继承。
- 令牌写入权限为 `0600` 的 curl 配置文件。它不出现在命令行参数中。
- 令牌文件权限必须为 `0600` 或更严格。
- 令牌字符集限制为无空白、无引号、无反斜杠。

### 5. 上限

- 客户端最多上报 32 个订阅。
- 服务端一次任务最多下发 8 个订阅。
- 映射超过 32 个时，`check` 退出 2。

### 6. 运行和错误

- `check` 本地错误退出 2。缺失脚本或环境变量只警告。
- HTTP 400 退出 2。它是配置错误，不是网络错误。
- `loop` 遇到退出 2 或 3 停止；退出 5 退避；退出 4 继续。收到 `TERM` 后，等当前 `run` 结束再退出 0。容器停止宽限期短于一次长轮询时，进程可能被 `SIGKILL`。
- 同一个客户端不能并发轮询。服务端返回 409。
- `pid` 对应的进程存活时，脚本不抢锁。进程已死或没有 `pid` 文件时，脚本才清理残留锁。

### 7. 直接上报不是采集客户端

本节由 [ADR 0018](0018-json-protocol-and-direct-report.md) 取代。`report` 命令使用客户端令牌直接上报。

采集使用客户端令牌和批次。直接上报使用上报接口 `POST /api/v1/keys` 和上报令牌。两者不能混用。

`run` 不增加上报模式。直接上报保持独立。

## 结果

### 正面

- 客户端可以在临时容器、macOS、BSD、Alpine 和 CI 中运行。
- 最简配置只需四项：服务地址、令牌、订阅名和 Key。
- 配置不需要 `/etc` 或 systemd。
- 令牌不出现在命令行参数中。
- cron 和 systemd 仍可调用 `run`。使用配置文件时设置 `KEYHUB_AGENT_ENV`。

### 负面

- 环境变量中的令牌会出现在 `/proc/<pid>/environ`。容器优先使用 Secret。
- 直接上报的权限范围见 ADR 0018。

## 相关记录

- [ADR 0018：JSON 协议与客户端直接上报](0018-json-protocol-and-direct-report.md)
- [ADR 0013：客户端拉取式主动采集](0013-client-pull-collection.md)
- [ADR 0016：订阅单一名称与显式脚本映射](0016-single-subscription-name.md)
- [客户端说明](../client/README.md)
- [使用说明：采集客户端](../usage.md#8-采集客户端)
