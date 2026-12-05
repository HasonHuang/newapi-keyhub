# ADR 0006：数据库模式与迁移

- 状态：已接受（经双评审对抗修订）
- 日期：2026-11-29

## 背景

服务需要保存 Key 历史、规则、渠道确认、调度配置和推送记录。交付物是单一二进制，因此不能依赖外部数据库。

## 决策

1. 使用 SQLite 单文件数据库。默认路径为 `data/newapi-keyhub.db`。环境变量 `DATABASE_PATH` 可以修改。
2. 启动时设置以下 PRAGMA：
   - `journal_mode=WAL`
   - `foreign_keys=ON`
   - `busy_timeout=5000`
   - `synchronous=NORMAL`
   - `secure_delete=ON`
3. 所有时间戳使用 UTC Unix 毫秒，类型为 INTEGER。前端转换为本地时间。
4. 使用 `PRAGMA user_version` 做迁移版本管理。当前版本为 2。
5. 表结构：
   - `api_keys`：Key 历史。部分唯一索引 `(source) WHERE status='active'` 保证一个来源一个有效 Key。`model` 保存首个模型，`models` 保存 JSON 数组。v2 迁移回填 `models`，启动时修复缺失或损坏的值。
   - `channel_rules`：来源、模型、渠道映射。`(source, model, channel_id)` 唯一。模型是通配模式。
   - `channel_approvals`：渠道首次写入确认。主键为渠道 ID。
   - `settings`：键值配置。保存调度列表、管理员令牌哈希、上报令牌、NewAPI Host 和令牌。
   - `push_runs`：推送任务汇总。触发类型为 `manual` 或 `schedule`。
   - `push_attempts`：每个渠道的写入结果。
6. 不创建默认规则，不在迁移中写入任何业务规则。首次启动可以生成管理员和上报令牌。
7. 删除规则使用物理删除。Key 只作废，不物理删除。
8. 数据库连接由进程内互斥锁保护。写入使用事务。上报使用 `BEGIN IMMEDIATE`。
9. Unix 上数据库、WAL 和 SHM 文件权限设为 `0600`。
10. 启动时把遗留的 `running` 推送记录标为 `failed`。

## 原因

- 单文件便于备份和迁移。
- 毫秒时间戳没有时区歧义。
- 推送记录保留历史，便于审计。
- 渠道确认必须持久化，否则重启后保护失效。

## 结果

- 不支持多实例共享同一 SQLite 文件。多实例会绕过渠道确认和推送互斥。
- 数据库文件需要持久化卷。Docker 部署使用命名卷。
- 备份必须同时包含 WAL 和 SHM 文件，或先执行 checkpoint。
- 数据量增长主要来自 Key 历史和推送记录。推送历史有自动保留策略，见 ADR 0012。Key 历史当前没有自动保留策略。

## 备选方案

- PostgreSQL：需要额外服务，不满足单一可执行文件目标。
- 纯文件 JSON：并发和查询能力不足，迁移困难。
- 在迁移中自动插入规则：不可接受的默认破坏行为。已拒绝。
