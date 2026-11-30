# ADR 0009：运行时设置与凭据引导

- 状态：已接受（经双评审对抗修订）
- 日期：2026-11-29

## 背景

旧版本从 `.env` 读取 NewAPI 地址、NewAPI 令牌、管理员令牌和上报令牌。新需求要求：
- 不把 `.env` 作为应用配置源。
- 在 Web 设置页保存 NewAPI Host 和推送令牌。
- 删除默认渠道。
- 首次启动生成管理员令牌。
- 管理员令牌支持 Web 和 `passwd` 修改。
- 上报令牌不再依赖环境变量。

## 决策

1. 删除 `dotenvy`。应用不读取 `.env`。`.env` 只由测试脚本读取。
2. 环境变量只保留非机密启动参数：`BIND_ADDR`、`DATABASE_PATH`、`ADMIN_CREDENTIALS_PATH`、`TZ`、`NEWAPI_TIMEOUT_SECS`、`PUSH_MAX_ATTEMPTS`、`PUSH_RETRY_DELAY_MS`。
3. 复用 `settings` 键值表保存运行时配置：
   - `admin_token_hash`
   - `ingest_token`
   - `newapi_host`
   - `newapi_token`
   - `push_schedules`
4. 首次启动流程：
   - 数据库没有管理员哈希时，生成 32 字节随机管理员令牌。
   - 先写凭据文件，再写数据库哈希。文件写失败则启动失败。
   - 凭据文件包含管理员令牌，不含其他秘密。
   - 上报令牌缺失时自动生成。
   - 数据库已有管理员哈希时，不重新生成，不使用旧文件内容。
5. 凭据文件路径：
   - `ADMIN_CREDENTIALS_PATH` 指定时只使用该路径。
   - 否则先尝试可执行文件同级目录，再尝试当前工作目录。
   - Docker 显式设置 `/data/admin_initial_credentials.txt`。
   - 文件权限 `0600`。文件内容不以 `# NewAPI KeyHub initial admin credentials` 开头时拒绝覆盖。
6. 管理员令牌只保存 SHA-256 哈希。每个管理请求读取当前哈希并做常量时间比较。修改后旧令牌立即失效。
7. 设置页修改管理员令牌时，当前浏览器更新 `localStorage`。其他浏览器下一次请求收到 401。
8. `newapi-keyhub passwd` 从终端无回显读取，或从标准输入读取一行。命令支持 `passwd <令牌>`，但文档建议使用交互或标准输入，避免进程列表泄漏。`passwd` 不创建新数据库。
9. 上报令牌保存在数据库，设置页显示、复制和轮换。轮换后旧令牌立即失效。
10. NewAPI 设置：
    - Host 必须以 `http://` 或 `https://` 开头。
    - NewAPI 令牌不回显。请求省略或留空表示保持原值。
    - `clear_newapi_token` 显式清除令牌。
    - 每次推送或渠道列表操作从数据库构建客户端，设置立即生效。正在运行的推送继续使用启动时的客户端。
11. 修改 NewAPI Host 时清空全部渠道确认。仅修改令牌时保留确认。
12. 删除 `NEWAPI_CHANNEL_ID` 和默认渠道。规则编辑器从 NewAPI API 实时读取渠道列表。
13. Docker 运行时工作目录为 `/data`，命名卷保存数据库和凭据文件。Compose 不使用 `env_file`，也不做 `.env` 变量插值。

## 原因

- 单一事实源。数据库是运行时配置的唯一来源，环境变量只负责启动。
- 文件是首次令牌的安全交付方式。写入失败时失败关闭，不把令牌写入日志。
- 每个请求读取哈希和令牌，使 Web 修改和 `passwd` 修改立即生效，不需要重启或后台 watcher。
- 每次操作从数据库构建 NewAPI 客户端。构建成本低，设置轮换边界清楚。
- Host 变更后确认失效，避免把确认状态用到另一个 NewAPI 实例。

## 结果

- 首次启动后必须读取 `admin_initial_credentials.txt`。修改管理员令牌后文件被删除。
- 数据库包含明文 NewAPI 令牌和上报令牌。数据库与备份必须受控。
- 管理员令牌使用 SHA-256。自定义管理员令牌必须使用高熵随机值。
- 旧 `.env` 中的 `ADMIN_TOKEN`、`INGEST_TOKEN`、`NEWAPI_HOST`、`NEWAPI_TOKEN`、`NEWAPI_CHANNEL_ID` 不再生效。升级后需要在设置页重新配置。
- 多进程共享同一数据库不在支持范围内。

## 备选方案

- 保留环境变量回退：形成双配置源，旧凭据可能复活。已拒绝。
- 凭据文件只放在可执行文件目录：Docker 中不可写。已拒绝。
- 每次管理请求运行 Argon2：成本和限速复杂。当前默认令牌熵足够。暂不采用。
- 独立配置文件保存秘密：单二进制部署仍需要额外文件，且容易出现权限错误。已拒绝。
- 内存缓存 NewAPI 客户端：需要失效通知和锁。当前请求频率低，按操作构建更简单。已拒绝。
