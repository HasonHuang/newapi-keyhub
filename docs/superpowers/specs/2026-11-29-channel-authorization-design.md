# 渠道授权、写入方式与列表刷新设计

- 状态：已确认（2026-11-29）
- 日期：2026-11-29
- 适用版本：0.1.0 之后

> 2026-11-29 双审查修正：第 21 节是最终实现契约。前文与第 21 节冲突时，以第 21 节为准。
>
> 2026-12-01 更新：允许没有匹配 Key 的渠道提前授权。预授权方式取启用规则的最强方式：有覆盖规则用覆盖，否则用追加。本文旧描述以本条为准。

## 1. 目标

解决三处操作困惑：

1. 渠道确认的作用不清楚。
2. 没有匹配 Key 时无法确认，界面却显示可点击按钮。
3. “保存时清除已保存的 NewAPI 令牌”含义不清楚。

同时加入四项需求：

1. 规则选择渠道时显示单 Key / 多 Key 模式。
2. 渠道支持“覆盖”或“追加”写入方式，默认覆盖。
3. 每个列表页面有刷新按钮。
4. 修正页头颜色与背景不一致、吸顶浮动生硬的问题。

## 2. 目标心智模型

三件事分开：

| 概念 | 决定什么 |
| --- | --- |
| 推送规则 | 来源和模型进入哪个渠道；每条规则选择覆盖或追加 |
| 渠道授权 | 是否允许服务写入该渠道 |
| 写入方式 | 推送时按渠道汇总规则后，本次使用覆盖还是追加 |

授权是渠道级长期许可。一个渠道授权一次，所有指向它的规则共用。授权不推送。

没有匹配 Key 时不能授权。界面显示“等待匹配 Key”，不显示可点击按钮。

推送只处理已授权渠道。推送不再顺带授权。

## 3. 非目标

- 不做多用户、角色或操作审计。
- 不做每次推送重新授权。
- 不做批量授权。
- 不做自动刷新。
- 不改变 `key_mode=replace` 的覆盖语义。
- 不改变 Host 变更清空授权的规则。
- 不为单 Key 渠道模拟多 Key 追加。

## 4. 方案选择

考虑过三种方案：

| 方案 | 内容 | 结论 |
| --- | --- | --- |
| A. 规则页渠道面板 | 授权移到规则页顶部渠道列表，不新增页面/API | 成本较低，但页面职责混合 |
| B. 独立渠道授权页 | 新增导航页、渠道状态接口，授权与推送彻底分离 | 采用 |
| C. 热修包 | 只改文案和按钮状态 | 只作为紧急回退 |

选择 B 的原因：

- 授权对象是渠道。独立页面让动作对象和页面职责一致。
- 规则页可以只表达“来源 + 模型 → 渠道”。
- 推送页可以只表达“执行一次写入”。
- 渠道状态、Key 数量、写入方式有统一展示位置。

## 5. 信息架构

导航：

```text
概览 | API Keys | 推送规则 | 渠道授权 (2) | 调度 | 推送记录 | 设置
```

角标只统计“有匹配 Key、可以立即授权”的渠道。等待 Key 的渠道不计入，避免角标长期不消失。

页面职责：

| 页面 | 职责 |
| --- | --- |
| 概览 | 状态摘要、待授权提醒、最近推送 |
| API Keys | 查看、搜索、添加、作废 Key |
| 推送规则 | 来源 + 模型 → 渠道；每条规则选择写入方式 |
| 渠道授权 | 授权、撤销、查看匹配 Key 和有效写入方式 |
| 调度 | 定时表达式 |
| 推送记录 | 历史与失败详情 |
| 设置 | NewAPI Host、令牌、管理员令牌、上报令牌 |

设置页移除“渠道确认”区。设置页只保留配置。

## 6. 渠道状态机

| 已授权 | 有启用规则 | 匹配 Key | 当前模式 | 状态 | 主操作 |
| --- | --- | --- | --- | --- | --- |
| 否 | 是 | > 0 | 覆盖或追加 | 待授权 | 预览并授权 |
| 否 | 是 | 0 | 无 | 等待匹配 Key | 查看原因 |
| 否 | 否 | 任意 | 无 | 规则已停用 | 查看规则 |
| 是 | 是 | > 0 | 覆盖 | 已授权 | 撤销授权 |
| 是 | 是 | > 0 | 追加 | 已授权 | 撤销授权 |
| 是 | 是 | > 0 | 覆盖，已授权模式为追加 | 需要重新授权 | 预览并授权 |
| 是 | 是 | 0 | 无 | 已授权 · 等待 Key | 撤销授权 |
| 是 | 否 | 任意 | 无 | 已授权 · 无推送计划 | 撤销授权 |

“已授权 · 等待 Key”必须明确显示。授权仍然有效，未来 Key 到达后会自动进入推送。

当前模式由推送计划计算，不由规则静态决定。详见第 7 节。

## 7. 规则写入方式

### 7.1 决策

写入方式按规则保存。每条规则必选覆盖或追加，不允许空值。默认覆盖。

触发推送时，先处理全部启用规则，按渠道汇总，再一次写入。不是每条规则推送一次。

每个渠道的计算：

```text
R = 所有覆盖规则匹配到的 Key 的并集
A = 所有追加规则匹配到的 Key 的并集

final = R ∪ A        （按完整 Key 去重）

if R 非空:
    写入方式 = replace，写入 final
else if A 非空:
    写入方式 = append，写入 A
else:
    不推送
```

解释：

- 覆盖规则匹配到 Key 时，渠道使用 replace。追加规则的 Key 也并入 final，一起写入。
- 没有覆盖规则匹配到 Key 时，渠道使用 append。旧 Key 保留。
- 覆盖规则没有匹配 Key 时，不触发 replace。避免用空覆盖或只靠追加 Key 去覆盖渠道。
- 一个渠道一次推送只发一个 NewAPI 请求。
- 一个 Key 同时匹配覆盖规则和追加规则时，只出现一次，按覆盖处理。
- 多标签页修改规则时，推送使用开始时的计划快照。

规则编辑器必须显示：

```text
写入方式只影响这条规则。
同一渠道存在覆盖规则时，推送会用覆盖规则的 Key 加上追加规则的 Key 替换整个渠道。
旧 Key 和未被本服务管理的 Key 会丢失。
```

### 7.2 数据库

`channel_rules` 增加列：

```sql
ALTER TABLE channel_rules
ADD COLUMN key_mode TEXT NOT NULL DEFAULT 'replace'
CHECK (key_mode IN ('replace', 'append'));
```

`channel_approvals` 增加列，记录授权时的写入方式：

```sql
ALTER TABLE channel_approvals
ADD COLUMN approved_key_mode TEXT NOT NULL DEFAULT 'replace'
CHECK (approved_key_mode IN ('replace', 'append'));
```

数据库版本从 2 升到 3。

迁移规则：

- 现有规则全部为 `replace`。
- 现有授权全部为 `approved_key_mode=replace`。
- 保留现有授权，升级后已授权渠道继续参与推送。
- 不新增 `channel_policies` 表。
- 修改 Host 清空授权，但保留规则及其写入方式。Host 变更后需要重新授权。
- 仅删除 NewAPI 令牌不清空授权。

### 7.3 追加模式实测

使用真实 NewAPI 创建临时多 Key 渠道测试：

```text
初始：a
append b    -> a, b
append b    -> a, b        （完整 Key 去重）
append c,d  -> a, b, c, d
replace e   -> e
append e    -> e
```

使用临时单 Key 渠道测试：

```text
初始：a
append b    -> 只有 b
```

结论：

- 多 Key 渠道追加会保留旧 Key，并去重。
- 重复推送不会产生重复 Key。
- 单 Key 渠道追加实际表现为覆盖。
- 追加不会删除旧 Key。作废 Key 也会保留。
- 临时渠道已删除，现有渠道未修改。

### 7.4 规则与授权

- 写入方式是规则必填字段。创建和更新都必须提供 `replace` 或 `append`。
- 单 Key 渠道：追加选项禁用，并显示“单 Key 渠道不支持追加”。
- 多 Key 渠道：覆盖和追加都可选。
- 无法读取渠道模式时：追加选项禁用，提示“无法确认渠道模式，暂不能追加”。
- 规则保存只校验枚举，不调用 NewAPI。
- 单 Key 追加由前端禁用，推送预检最终拒绝。
- 规则保存不因其他规则的模式而失败。规则编辑器提示覆盖优先的后果。

授权规则：

- 当前写入方式由当前推送计划计算：`R` 非空为覆盖，否则为追加。
- 授权时把当前方式写入 `approved_key_mode`。
- 覆盖授权可以用于覆盖和追加。追加授权只能用于追加。
- 当前方式是覆盖、授权方式是追加时，渠道状态为“需要重新授权”，推送跳过该渠道并记录原因。
- 当前方式是追加时，覆盖授权和追加授权都有效。
- 不需要因为 Key 变化立即删除授权。状态由当前计划与 `approved_key_mode` 比较得出。
- 授权弹窗提交 `expected_key_mode`。服务端计算的当前方式不一致时返回 409，要求重新预览。
- 修改 Host 清空授权。
- 推送正在运行时修改规则：当前推送使用启动时的计划；下一次推送使用新规则。

### 7.5 推送预检

每个渠道推送前检查。写入方式由当前计划计算：`R` 非空为 `replace`，否则为 `append`。

| 写入方式 | 渠道模式 | Key 数 | 结果 |
| --- | --- | --- | --- |
| replace | 多 Key | 任意 | 允许 |
| replace | 单 Key | 1 | 允许 |
| replace | 单 Key | > 1 | 拒绝 |
| append | 多 Key | 任意 | 允许 |
| append | 单 Key | 任意 | 拒绝 |

授权覆盖检查：

| 当前方式 | 授权方式 | 结果 |
| --- | --- | --- |
| replace | replace | 允许 |
| replace | append | 拒绝，要求重新授权 |
| append | replace | 允许 |
| append | append | 允许 |

追加模式拒绝时，错误信息写：

```text
渠道 #29 是单 Key 渠道，不能追加。请改用覆盖方式，或在 NewAPI 中启用多 Key 模式。
```

授权不足时，错误信息写：

```text
渠道 #2 当前计划使用覆盖，但授权是追加。
请重新预览并授权覆盖。
```

### 7.6 追加模式警告

授权弹窗和渠道页必须显示：

```text
追加只添加 Key，不删除旧 Key。
已经作废的 Key 仍会保留在渠道中。
需要清理时，请切换到覆盖方式，或在 NewAPI 中手动处理。
```

## 8. 渠道模式读取

现有 NewAPI 渠道列表已返回 `channel_info`。实测：

| 渠道 | is_multi_key | multi_key_size | multi_key_mode |
| --- | --- | --- | --- |
| #29 DeepSeek | false | 0 | 空 |
| #2 Anthropic | true | 2 | polling |
| #1 OpenAI | true | 1 | polling |

后端不需要新增 NewAPI 请求。`/api/admin/newapi/channels` 增加扁平字段：

```json
{
  "id": 2,
  "name": "Anthropic",
  "is_multi_key": true,
  "multi_key_size": 2,
  "multi_key_mode": "polling"
}
```

写入方式不属于渠道元数据。规则编辑器从当前规则的 `key_mode` 读取；新建规则默认选中 `replace`，但必须提交。渠道页从当前推送计划计算写入方式。

前端显示：

- `单 Key`
- `多 Key · 2 个 Key`
- `多 Key · 1 个 Key`
- 模式未知

手动输入渠道 ID 时，前端在失焦后尝试从已有渠道列表读取该渠道。读取失败时保留手动 ID，并禁用追加。

## 9. API

### 9.1 渠道授权列表

```text
GET /api/admin/channels/authorizations
```

返回：

```json
{
  "host": "https://newapi.example.com",
  "items": [
    {
      "channel_id": 2,
      "approved": true,
      "approved_at_ms": 1795887895601,
      "approved_key_mode": "replace",
      "key_mode": "replace",
      "enabled_rule_count": 2,
      "disabled_rule_count": 1,
      "matching_key_count": 5,
      "state": "approved",
      "rules": [
        {"id": 1, "source": "repo-*", "model": "gpt*", "enabled": true, "key_mode": "replace"}
      ]
    }
  ],
  "summary": {
    "ready_to_authorize": 1,
    "waiting_for_keys": 1,
    "requires_reauthorization": 1,
    "rules_disabled": 1,
    "approved": 2,
    "approved_waiting_for_keys": 1,
    "approved_no_plan": 0
  }
}
```

状态值：

- `ready_to_authorize`
- `waiting_for_keys`
- `requires_reauthorization`
- `rules_disabled`
- `approved`
- `approved_waiting_for_keys`
- `approved_no_plan`

`key_mode` 是当前推送计划的方式：`R` 非空为 `replace`，否则为 `append`；没有匹配 Key 时为 `null`。`approved_key_mode` 是授权时的模式。

`state` 互斥，`summary` 按每个状态的条目数计数，不重复计数。UI 的“已授权”标签数量由所有 `approved_*` 状态相加得出，不使用单独的 `approved` 字段。

后端复用 `build_plan` 计算匹配 Key 数量和当前方式。不得再写一套通配符匹配逻辑。

接口只读数据库，不依赖 NewAPI。渠道名称和多 Key 信息由前端并行读取 `/newapi/channels` 后合并。NewAPI 不可用时，接口仍返回 host、授权、写入方式状态，页面显示渠道 ID，不阻塞撤销授权。

item 集合：

- 所有规则引用的渠道，包括只有停用规则的渠道。
- 所有已授权渠道。

### 9.2 修改写入方式

写入方式在规则接口中保存。没有单独的渠道写入方式接口。

渠道页显示当前计划方式和授权方式，并提供“查看规则”入口。修改规则后，服务重新计算当前方式。

### 9.3 推送

```text
POST /api/admin/push
```

- 移除 `confirm_channels`。
- 如果请求带非空 `confirm_channels`，返回 400，错误码 `confirm_channels_removed`。空数组接受，兼容旧客户端。
- `PUT/DELETE /api/admin/channels/{id}/approval` 保留，是唯一授权写入点。
- `PUT /approval` body 必须带 `expected_key_mode`，值为授权弹窗展示的模式。
- 服务端重新计算当前方式。与 `expected_key_mode` 不一致时返回 409 `key_mode_changed`，要求重新预览。
- 授权时把当前方式写入 `approved_key_mode`。
- 推送只处理已授权渠道。
- 未授权渠道计入 `unapproved_channel_ids`，不发送请求。
- 当前方式为覆盖、授权方式为追加的渠道计入 `requires_reauthorization_channel_ids`，不发送请求，记录为渠道失败。
- 没有需要重新授权、没有失败且全部未授权时，run 为 `skipped`。
- 有成功渠道且存在失败、需要重新授权或未授权时，run 为 `partial`。
- 全部尝试失败或全部需要重新授权且没有成功渠道时，run 为 `failed`。
- 需要重新授权的渠道计入 `channels_total` 和 `channels_failed`。
- 每个渠道使用当前计划计算的方式。

移除是破坏性 API 变更。当前项目版本为 0.1.0，没有稳定 API 承诺。README 和发布说明必须写明迁移步骤：先调用授权接口，再调用推送接口。

### 9.4 推送预览

`GET /api/admin/push/preview` 每个渠道增加：

- `approved`
- `approved_key_mode`
- `key_mode`：当前计划方式，`replace` 或 `append`
- `requires_reauthorization`：当前覆盖、授权追加时为 `true`
- `matching_key_count`

前端分组：

- 将推送：已授权且授权覆盖当前方式的渠道。
- 将跳过：未授权渠道。
- 需要重新授权：当前覆盖、授权追加的渠道，提供“重新授权”。

### 9.5 规则接口

`POST /api/admin/rules` 和 `PUT /api/admin/rules/{id}` 要求字段：

```json
{"key_mode": "replace"}
```

- 必填，只接受 `replace` 或 `append`。缺失、空值或其它值返回 400。
- 新建表单默认选中 `replace`，但必须提交。
- 更新必须提交当前选择；不提供“省略保留”语义。
- 只校验枚举，不调用 NewAPI。单 Key 渠道的追加由前端禁用，推送预检拒绝。
- 规则保存不修改授权。当前计划方式由规则和 Key 在预览/推送时计算。
- 规则改 `channel_id` 时，旧渠道和新渠道都在下一次预览中重新计算。
- 多标签页按最后保存为准；前端在切换为覆盖时要求二次确认。

## 10. 页面流程

### 10.1 首次使用

```text
登录
  -> 设置：Host + 令牌
  -> NewAPI：创建专用渠道
  -> 推送规则：创建规则，选择渠道，选择覆盖/追加
  -> 上报 Key
  -> 渠道授权：预览并授权
  -> 立即推送：预览 -> 推送已授权渠道
```

### 10.2 新建规则指向已有渠道

- 已授权：规则立即显示“已授权”。
- 未授权：显示“待授权”，点击进入渠道详情。
- 新建规则默认选中“覆盖”，但必须提交选择。
- 如果该渠道其他启用规则使用“追加”，推送时覆盖优先。界面在保存前提示：覆盖会替换整个渠道，追加规则不能保护旧 Key。

### 10.3 没有匹配 Key

渠道页显示“等待匹配 Key”，没有授权按钮。页面说明：

```text
授权必须预览将要写入的 Key。
当前有启用规则，但没有匹配 Key。
请先上报 Key，或检查规则匹配。
```

### 10.4 撤销授权

渠道页点击“撤销授权”，确认后：

- 后续定时推送跳过该渠道。
- 远端 Key 不删除。
- 规则和写入方式保持不变。

### 10.5 令牌

设置页改为三态：

```text
NewAPI 推送令牌
当前状态：已保存（不回显）

(•) 保留已保存的令牌
( ) 替换为新令牌
    [输入新令牌……]
( ) 删除已保存的令牌

[保存连接]
```

规则：

- 留空并选择保留：令牌不变。
- 选择替换但输入为空：字段错误，不发送请求。
- 选择删除：保存前确认。
- 删除只删除令牌，Host 不变，授权和规则写入方式保留。
- 修改 Host：保存前确认，清空全部授权；规则和写入方式保留。
- 删除后渠道列表和推送不可用，直到重新保存令牌。
- 不允许同时提交新令牌和删除标记；后端返回 400。

## 11. 页面草图

### 11.1 渠道授权页

```text
渠道授权
授权允许本服务写入渠道 Key。
授权按 Host + 渠道记录，不按规则记录。授权不会立即推送。
修改 NewAPI Host 会清除全部授权，规则和写入方式保留。

当前 Host：https://newapi.example.com

[待授权 2] [等待匹配 Key 1] [需要重新授权 1] [已授权 3] [规则已停用 1]

渠道                规则     匹配 Key   当前方式   状态       操作
#2 · Anthropic      2 启用   5          覆盖       待授权     [预览并授权]
#3 · claude-prod    1 启用   0          —          等待 Key   [查看原因]
#4 · repl-prod      2 启用   4          覆盖       需要重授权 [重新授权]
#5 · api-prod       3 启用   8          追加       已授权     [撤销授权]
#29 · DeepSeek      1 启用   2          覆盖       待授权     [预览并授权]
```

单 Key 渠道的“当前方式”为覆盖时可用；追加不可用。当前方式为覆盖、授权方式为追加时显示“需要重新授权”。

### 11.2 授权弹窗

```text
渠道 #2 · Anthropic

授权后，服务可以在推送中写入这个渠道的 Key。
当前写入方式：覆盖
覆盖会整体替换渠道的 Key 列表。没有被本服务管理的 Key 会丢失。
本渠道有追加规则时，追加规则的 Key 也会并入本次覆盖。

授权范围：https://newapi.example.com + 渠道 #2
启用规则：
- repo-a / gpt*        覆盖
- * / claude*          追加

匹配 Key：5 个
- repo-a / gpt-4o        sk-abc…1234
...

授权长期有效，直到撤销或 Host 变更。
授权后，未来匹配这个渠道的新 Key 也会自动推送。
如果当前方式从追加变为覆盖，需要重新授权。
授权不会立即推送。

[取消] [授权渠道]
```

追加模式提示：

```text
当前写入方式：追加
没有覆盖规则匹配到 Key，本次只追加。
追加只添加 Key，不删除旧 Key。已经作废的 Key 仍会保留。
```

覆盖优先提示：

```text
当前写入方式：覆盖
有覆盖规则匹配到 Key，本次会替换整个渠道。
追加规则的 Key 会并入替换列表。
旧 Key 和未被本服务管理的 Key 会丢失。
```

需要重新授权时：

```text
当前计划使用覆盖，但原授权是追加。
为避免未经确认的覆盖，推送会跳过这个渠道。
请重新预览并授权覆盖。
```

### 11.3 规则编辑器

```text
渠道 ID [2]  #2 · Anthropic  [多 Key · 2 个 Key]

写入方式（必选）
(•) 覆盖：本次用这条规则的 Key 触发渠道替换
( ) 追加：只添加 Key；没有覆盖规则匹配时保留旧 Key
    单 Key 渠道不可选。

写入方式只影响这条规则的 Key 归类。
推送会先汇总全部启用规则，再按渠道写入一次。
同一渠道存在命中的覆盖规则时，覆盖优先；追加规则的 Key 会并入覆盖列表。
旧 Key 和未被本服务管理的 Key 会丢失。
保存规则不会授权渠道。请到“渠道授权”页完成授权。
```

如果该渠道其他启用规则使用不同方式，保存前给出说明，不阻止保存。推送预览会显示最终方式和将写入的 Key。

### 11.4 推送预览

```text
将推送：2 个渠道，8 个 Key
#2 · Anthropic    覆盖    5 个 Key
#5 · api-prod     追加    3 个 Key

将跳过：1 个未授权渠道，4 个 Key
#7 · new-prod     4 个 Key    [去授权]

需要重新授权：1 个渠道，2 个 Key
#4 · repl-prod    当前覆盖，已授权追加    [重新授权]

[取消] [推送已授权渠道]
```

已授权但无匹配 Key 的渠道不出现在预览中。

## 12. 刷新按钮

### 12.1 范围

| 页面 | 刷新 |
| --- | --- |
| 概览 | 保留顶栏刷新按钮 |
| API Keys | 新增 |
| 推送规则 | 新增，同时刷新渠道授权摘要和渠道元数据 |
| 渠道授权 | 新增 |
| 调度 | 新增；有未保存修改时先确认 |
| 推送记录 | 保留现有刷新按钮，统一样式 |
| 设置 | 不新增 |

### 12.2 行为

- 每个页面只有一个刷新按钮。
- 保持当前搜索、筛选、页码、标签页。
- 刷新时保留旧数据，按钮显示加载状态并禁用。
- 不整页闪烁，不显示加载占位替换现有行。
- 成功不弹 toast；失败保留旧数据并提示。
- 调度页刷新：有未保存修改时先确认。确认后先请求新数据；成功才替换并清除未保存标记。失败时保留当前编辑和未保存标记。
- 规则页刷新失败时，保留旧状态，显示“刷新失败，数据可能不是最新”。
- 确认状态读取失败时显示“状态未知”，不能把所有渠道误显示为未授权。

### 12.3 可访问性

- 按钮有 `aria-label="刷新列表"`。
- 加载时 `aria-busy="true"`。
- 图标加文字；移动端可只显示图标，但保留 tooltip 和 aria-label。
- 支持键盘操作。

## 13. 页头样式

### 13.1 问题

当前 `.topbar`：

- `position: sticky`。
- `background: color-mix(...)`。
- `backdrop-filter: blur(12px)`。

结果是：

- 页头背景与页面背景不一致，出现色带。
- 滚动时整块页头浮在内容上，边界生硬。
- 移动端顶部导航与页头都可能吸顶，存在层叠风险。

### 13.2 设计决定

采用静态页头：

- 移除 `position: sticky`、`z-index`、半透明背景和 `backdrop-filter`。
- 页头背景透明，继承页面背景。
- 标题和副标题随页面滚动。
- 侧边导航仍固定。
- 列表操作放在各自内容工具条中；概览刷新仍在页头，但会随页面滚动。

目标 CSS：

```css
.topbar {
  position: static;
  background: transparent;
  backdrop-filter: none;
  border-bottom: 0;
  box-shadow: none;
  z-index: auto;
}
```

验收时检查计算样式：页头背景必须与 `body` / `.main` 的页面背景一致。页头不再绘制独立色块，因此不会出现截图中的色带。

效果：

- 不再出现色带。
- 不再有浮动页头压住内容。
- 移动端没有双层吸顶冲突。
- 更接近 Swiss minimalism：清晰层级、少装饰。

移动端处理：

- `.topbar` 在全部宽度使用静态布局。
- `max-width: 1000px` 时，顶部导航仍吸顶，但背景改为不透明 `var(--surface)`，去掉 `backdrop-filter`，增加 1px 底边。
- 导航增加“渠道授权”项；横向滚动，保留 active 状态和键盘可达。
- 概览的“刷新”和“立即推送”保留在页头，随页面滚动。内容区已有“立即推送”，不新增重复按钮。

### 13.3 备选

如果后续需要持续显示页面操作，改用“轻量吸顶”：

- 只固定一条紧凑工具条，不固定大标题区。
- 背景使用不透明的 `var(--bg)`，不使用 blur。
- 滚动后出现 1px 边框和轻微阴影，过渡 160ms。
- 移动端保持静态。
- 遵守 `prefers-reduced-motion`。

本次不采用轻量吸顶，避免再次出现浮动感。

## 14. 错误与空状态

- 渠道状态读取失败：显示“无法读取渠道授权状态”，不能显示为“未授权”。
- 渠道名称读取失败：显示渠道 ID，不阻塞授权。
- NewAPI 未配置：渠道授权页显示“先配置 NewAPI”，禁用授权。
- 单 Key 渠道追加：显示原因，禁用选择。
- 当前方式为覆盖、授权方式为追加：显示“需要重新授权”，禁止推送。
- Host 变更：保存前确认，说明授权会清空；规则和写入方式保留。
- 推送锁冲突：显示“已有推送正在运行”，不创建新 run。
- 追加模式下键已作废：显示警告，不自动删除远端 Key。

## 15. 安全

- 授权是渠道级长期许可，不是每次推送确认。
- 授权前必须预览匹配 Key。
- 没有匹配 Key 不能授权。
- 覆盖授权可用于覆盖和追加。追加授权不能用于覆盖。
- 当前覆盖、授权追加时，推送跳过并要求重新授权。
- 推送不能授权。`confirm_channels` 移除。
- 追加模式不删除旧 Key，不能让用户误以为它会清理。
- 有覆盖规则匹配时，追加规则不能保护旧 Key。界面必须说明。
- Host 变更清空授权，规则和写入方式保留。
- 删除令牌保留授权和规则写入方式；重新填写同一 Host 令牌后继续使用。
- 管理员令牌、上报令牌、NewAPI 令牌的存储方式不变。

## 16. 数据迁移

版本 2 -> 3：

```sql
ALTER TABLE channel_rules
ADD COLUMN key_mode TEXT NOT NULL DEFAULT 'replace'
CHECK (key_mode IN ('replace', 'append'));

ALTER TABLE channel_approvals
ADD COLUMN approved_key_mode TEXT NOT NULL DEFAULT 'replace'
CHECK (approved_key_mode IN ('replace', 'append'));
```

- 不修改现有规则、Key、推送记录。
- 保留现有 `channel_approvals`。升级后已确认渠道继续参与推送，避免静默中断。
- 现有规则和授权默认“覆盖”。
- 迁移支持 v1 和 v2 直接升到 v3。迁移阶梯必须逐步执行，不得把旧版本直接写成最新版本。
- 数据库版本高于程序支持版本时拒绝打开。
- 迁移测试覆盖空库、v1 库、v2 库、重复启动。

## 17. 测试

### 17.1 Rust

- schema v3 迁移，保留现有 approvals。
- 默认写入方式为覆盖。
- `key_mode` 必填；缺失、空值、非法值返回 400。
- 聚合算法：R 为覆盖规则 Key 并集，A 为追加规则 Key 并集。
- R 非空时使用 replace，Key 为 R ∪ A。
- R 为空、A 非空时使用 append，Key 为 A。
- 同一渠道只发一个 NewAPI 请求，不按规则多次写入。
- 同一 Key 同时匹配两种规则时只写一次。
- 覆盖规则没有匹配 Key 时不触发 replace。
- 单 Key 渠道的追加在推送预检拒绝。
- 追加模式下 NewAPI 请求体为 `key_mode=append`。
- 覆盖模式下请求体保持 `key_mode=replace`。
- 非空 `confirm_channels` 返回 400；空数组接受。
- 未授权渠道不发送请求。
- 全部未授权且无失败时 run 为 skipped。
- 有成功渠道且存在失败、需要重新授权或未授权时 run 为 partial。
- 全部尝试失败或全部需要重新授权且无成功渠道时 run 为 failed。
- 授权接口仍要求匹配 Key。
- 当前覆盖、授权追加时，推送不写入并标记需要重新授权。
- 覆盖授权可用于追加；追加授权不能用于覆盖。
- 授权请求的 `expected_key_mode` 与当前模式不一致时返回 409。
- 授权列表 summary 互斥计数正确。
- `/channels/authorizations` 在 NewAPI 不可用时仍返回数据库状态。

### 17.2 真实 NewAPI

- 读取 #29、#2、#1 的 `channel_info`。
- 临时多 Key 渠道：append 保留并去重；replace 覆盖。
- 临时单 Key 渠道：append 实际覆盖，确认 UI 禁用追加、推送预检拒绝。
- 临时渠道测试后删除。
- 校验现有渠道 2 的 Key 哈希不变。

### 17.3 UI

- 渠道授权页状态、角标、空状态。
- 规则编辑器显示单/多 Key。
- 规则编辑器每条规则必选覆盖/追加。
- 单 Key 渠道追加禁用。
- 混合规则按聚合算法显示最终方式和 Key；覆盖优先提示清楚。
- 当前覆盖、授权追加时显示“需要重新授权”，推送不给该渠道发请求。
- 授权弹窗提交的模式与当前模式不一致时显示“请重新预览”。
- 无匹配 Key 时没有授权按钮。
- 推送预览分组：将推送、将跳过、需要重新授权。
- 每个列表页只有一个刷新按钮。
- 页头无背景色带、无吸顶。
- 深色/浅色、390/1024/1440 宽度无横向溢出。
- 无控制台错误。

## 18. 验收标准

1. 规则行没有“确认渠道”按钮。
2. 同一渠道只出现一个授权条目。
3. 无匹配 Key 时显示“等待匹配 Key”，没有可点击的授权按钮。
4. 授权不推送；推送不授权。
5. 授权弹窗显示 Host、渠道、规则、Key 和当前写入方式。
6. 规则编辑器显示单 Key / 多 Key 和 Key 数量。
7. 每条规则必选覆盖或追加，默认覆盖。
8. 单 Key 渠道不能选择追加。
9. 推送先汇总全部启用规则，再按渠道写入一次。
10. R 非空时使用覆盖，Key 为 R ∪ A；R 为空时使用追加，Key 为 A。
11. 一个渠道一次推送只发一个 NewAPI 请求。
12. 覆盖规则没有匹配 Key 时不触发覆盖。
13. 同一 Key 同时匹配两种规则时只写一次。
14. 混合模式下覆盖优先，追加规则的 Key 并入覆盖列表。
15. 当前覆盖、授权追加时要求重新授权，不写入渠道。
16. 覆盖授权可用于追加；追加授权不能用于覆盖。
17. 授权时写入方式变化会返回 409，不记录错误授权。
18. 追加模式保留旧 Key，重复 Key 不增长。
19. 追加模式警告作废 Key 不会自动删除。
20. 每个列表页面有且只有一个刷新按钮。
21. 刷新保留筛选和页码，失败不清空数据。
22. 页头与页面背景一致，不吸顶。
23. 删除 NewAPI 令牌是独立三态操作，删除前确认。
24. 所有现有测试通过，真实 NewAPI 验收通过。

## 19. 已确认决策

用户已确认：

1. 每条规则独立选择覆盖或追加，模式必选。
2. 页头采用静态；必须消除页头与背景色不一致的突兀。
3. `confirm_channels` 立即移除。
4. 混合模式按“方案 1”处理：先汇总全部规则，再按渠道一次推送。

聚合语义：

- `R` 是非空覆盖规则匹配到的 Key 集合。
- `A` 是追加规则匹配到的 Key 集合。
- `R` 非空：`replace`，写入 `R ∪ A`。
- `R` 为空：`append`，写入 `A`。
- 覆盖优先，追加规则不保护旧 Key。
- 一次推送每个渠道只写一次，不按规则多次写入。

以下为实现决策：

- 规则保存不调用 NewAPI；单 Key 追加由前端禁用，推送预检最终拒绝。
- `key_mode` 必填；缺失或空值返回 400。
- v3 迁移保留现有 approvals；v1 和 v2 都逐步升级到 v3。
- 授权记录 `approved_key_mode`；覆盖授权可用于追加，追加授权不能用于覆盖。
- 当前覆盖、授权追加时，渠道需要重新授权。
- 授权请求带 `expected_key_mode`，模式变化返回 409。
- 授权列表由规则引用和已授权渠道组成，只读数据库；NewAPI 只用于补充名称和多 Key 信息。
- 调度页刷新确认后先请求，成功才替换并清除 dirty；失败保留编辑。
- 页头静态；移动端顶部导航保留吸顶，但改为不透明并去掉 blur。
- 刷新包含调度页。

## 20. 实施阶段

### 阶段 1：数据与安全

- schema v3、`channel_rules.key_mode`、`channel_approvals.approved_key_mode`。
- 写入方式必填校验、R/A 聚合与推送预检。
- 推送移除自动授权。
- 令牌保存防御：禁止同时清除和提交新令牌。

### 阶段 2：渠道授权页

- 新接口、导航、页面、状态机。
- 规则页改为只读状态。
- 设置页移除渠道确认。
- 授权弹窗、撤销、等待 Key。

### 阶段 3：规则与推送

- 规则编辑器显示单/多 Key、写入方式。
- 推送预览分组、追加警告。
- 概览横幅、规则状态链接。

### 阶段 4：刷新与样式

- 列表刷新按钮。
- 静态页头。
- 深色/浅色、响应式、无障碍。
- 文档与 ADR。

## 21. 双审查后的最终实现契约

本节覆盖前文冲突。两个独立审查都要求先修以下内容，再进入实施计划。

### 21.1 迁移阶梯

当前 V2 迁移把 `user_version` 写成 `SCHEMA_VERSION`。如果把常量改成 3，v1 库会在 V2 步骤被标记为 3，跳过 V3，导致缺列。

实现要求：

- V2 分支写死 `user_version = 2`。
- V3 在单一事务中执行两条 `ALTER TABLE`，成功后写 `user_version = 3`。
- 每步重新读取版本，不复用旧局部变量。
- V3 失败时回滚，版本仍为 2，列不存在。
- 测试 v1→v3、v2→v3、重复启动、V3 失败回滚。
- 迁移后断言现有 `channel_approvals` 保留，规则和授权默认 `replace`。

### 21.2 计划快照与 R/A 输出契约

不能分别读取 Key、规则、授权。新增：

```text
Db::plan_snapshot()
  -> 一次锁/读事务读取 active keys、全部规则、approvals
```

`build_plan` 接收快照，返回统一的渠道计划：

```text
ChannelPlan {
  channel_id,
  mode: replace | append,
  replace_keys: Set<String>,
  append_keys: Set<String>,
  keys: Vec<GroupedKey>,
}
```

计算：

- 按 active key 的“上报时间倒序、ID 倒序”遍历。
- 命中任一启用 replace 规则：Key 放入 `replace_keys`。
- 命中任一启用 append 规则：Key 放入 `append_keys`。
- 首次出现的 Key 按当前顺序加入 `keys`，后续只更新集合。
- `mode = replace` 当且仅当 `replace_keys` 非空；否则 `append`。
- `keys` 是 `replace_keys ∪ append_keys` 的有序去重结果。
- 同一 Key 同时命中两种规则时只出现一次，且计入 `replace_keys`。
- 没有 Key 的渠道不进入 `ChannelPlan`。
- `matching_key_count = keys.len()`。

`preview`、`push`、授权列表和授权检查都使用同一个 `ChannelPlan`。不得再写第二套匹配逻辑。

`NewApiClient::update_channel_keys(channel_id, keys, mode)` 必须接收模式，不能继续硬编码 `replace`。测试断言 append 请求体为 `key_mode=append`。

### 21.3 推送状态与计数矩阵

先分集合：

- `S`：已授权且授权覆盖当前模式，可尝试写入。
- `R`：已授权但需要重新授权，不写 NewAPI。
- `U`：未授权，不写 NewAPI。

`channels_total = |S| + |R| + |U|`。

对每个 `R` 写一条失败 attempt：

- `success=false`
- `attempts=0`
- `key_count = plan.keys.len()`
- `error` 说明“当前 replace、授权 append，需要重新授权”

`channels_failed = 实际失败渠道数 + |R|`。

状态判定：

| 条件 | 状态 |
| --- | --- |
| 无启用规则或计划为空 | skipped |
| `S` 为空且 `R` 非空 | failed |
| `S` 为空且 `R` 为空（只有 `U`） | skipped；`channels_total=|U|` |
| `S` 非空，全部成功，且 `R=0`、`U=0` | success |
| `S` 非空，有成功，且有失败、`R` 或 `U` | partial |
| `S` 非空，全部失败 | failed |

删除或改造 `push.rs` 中 `to_push.is_empty()` 的早退分支。不得让“全部需要重新授权”变成 skipped。

`keys_pushed` 只统计成功写入的 Key。

### 21.4 授权接口

```text
PUT /api/admin/channels/{id}/approval
{
  "expected_host": "https://newapi.example.com",
  "expected_key_mode": "replace"
}
```

校验顺序：

1. `expected_host` 必填；规范化后与当前 Host 不一致返回 409 `host_changed`。
2. `expected_key_mode` 必填，只接受 `replace|append`。缺失、null、空值、非法值返回 400 `invalid_expected_key_mode`。
3. 在同一 Immediate 事务内重新计算计划快照；渠道不在计划或没有匹配 Key 返回 409。
4. 当前模式与 `expected_key_mode` 不一致返回 409 `key_mode_changed`，响应带当前模式。
5. 授权模式单调不降级：
   - 已有 `approved_key_mode=replace` 时，即使当前是 append，也保留 replace。
   - 已有 append、当前 replace 时升级为 replace。
   - 其它情况存当前模式。
6. 授权写入与模式检查必须在同一事务内完成。

前端授权弹窗每次打开都请求 `/push/preview`，用预览返回的 `host`、`key_mode`、`keys` 渲染，并提交同一组值。收到 409 后提示“请重新预览”，重新请求。

### 21.5 不可推送状态

授权页在合并 `/newapi/channels` 元数据后计算 `pushable`：

- append + 单 Key：不可推送，原因“单 Key 渠道不支持追加”。
- append + 模式未知：不可推送，原因“无法确认渠道模式”。
- replace + 单 Key + Key 数 > 1：不可推送，原因“单 Key 渠道不能写入多个 Key”。
- 其它情况可推送。

不可推送时：

- 不显示“预览并授权”，显示原因和“查看规则”。
- 导航角标在 UI 合并渠道元数据后排除不可推送渠道；后端 summary 只提供候选数。
- 推送预览不放入“将推送”组。
- 后端推送预检仍最终拒绝；授权接口不因 UI 状态额外调用 NewAPI。

已存在的 append 规则遇到单 Key 或模式未知：

- 规则编辑器保留并提交原 `key_mode`，不得自动改成 replace。
- 显示不可推送警告。
- 若用户主动改为 replace，必须二次确认。

### 21.6 汇总、导航和概览

授权列表 summary 使用互斥状态计数：

```json
{
  "ready_to_authorize": 1,
  "waiting_for_keys": 1,
  "requires_reauthorization": 1,
  "rules_disabled": 1,
  "approved": 2,
  "approved_waiting_for_keys": 1,
  "approved_no_plan": 0,
  "approved_total": 4,
  "actionable_total": 2
}
```

- `approved_total = approved + approved_waiting_for_keys + approved_no_plan + requires_reauthorization`。
- `actionable_total = ready_to_authorize + requires_reauthorization`，是后端候选数。
- 导航角标使用 `actionable_total`，并在前端合并渠道元数据后减去不可推送渠道。后端 summary 不依赖 NewAPI。
- “已授权”标签使用 `approved_total`；“需要重新授权”单独显示。

`GET /api/admin/stats` 增加 `authorization_summary` 和 `newapi_configured`。概览横幅、导航角标和规则页读取同一来源。

概览横幅的按钮改为进入渠道授权页，不再调用 `startPushFlow`。

状态刷新时机：登录后、切换页面、授权/撤销、规则保存、Key 上报/作废、Host 变更后。

### 21.7 API 兼容性

- `POST /api/admin/push` 保留 `confirm_channels: Option<Vec<i64>>` 用于检测。非空数组返回 400 `confirm_channels_removed`；缺省和空数组接受。
- 规则创建、编辑、启用/停用三条前端路径都必须发送 `key_mode`。
- 旧 `/api/admin/channels/approvals` 与旧前端一起移除或迁移，不保留两套“未授权”语义。
- README 和发布说明列出三项破坏性变更：`confirm_channels`、规则 `key_mode` 必填、授权 `expected_host`/`expected_key_mode` 必填。

### 21.8 渠道元数据 DTO

不要直接在 NewAPI 反序列化结构上加 `flatten`。在 API handler 映射为：

```json
{
  "id": 2,
  "name": "Anthropic",
  "is_multi_key": true,
  "multi_key_size": 2,
  "multi_key_mode": "polling"
}
```

`channel_info` 缺失时：

```json
{"is_multi_key": null, "multi_key_size": null, "multi_key_mode": null}
```

`null` 表示模式未知，不能与单 Key 混用。前端显示三种状态：单 Key、多 Key · N、模式未知。

推送预检对未知模式：

- append 拒绝，错误写“无法确认渠道模式”。
- replace 且 Key 数 > 1 拒绝，错误写“无法确认渠道模式”，不要写“单 Key”。

### 21.9 刷新实现

现有加载函数会在请求前清空数据。刷新必须拆成 fetch/render：

- 刷新模式不清空现有行。
- 按钮 `aria-busy=true` 并禁用。
- 成功才替换数据；失败保留旧数据并提示。
- 调度页先确认，再请求；成功才替换并清除 dirty；失败保留编辑和 dirty。
- 授权状态读取失败返回 `unknown`，显示“状态未知”，不能返回空数组。
- 设置页移除渠道确认区时，同步删除 `#settings-confirm-btn`、`#settings-approved-list` 绑定和 `renderApprovals` 调用，避免初始化空引用。

### 21.10 实施切片

按纵向切片交付，每个切片前后端同时可用：

| 切片 | 内容 |
| --- | --- |
| A | schema v3、模型/mapper、规则 `key_mode` 必填、所有规则前端路径发送字段；行为仍为 replace |
| B | 授权列表接口、授权页、`expected_host`/`expected_key_mode`、授权模式不降级、规则页状态 map、概览/角标/横幅数据源 |
| C | 计划快照、R/A 聚合、append 推送、移除 `confirm_channels`、预览分组、推送状态矩阵 |
| D | 列表刷新、静态页头、移动端导航、深色/浅色与响应式 |

A、B、C 必须同一发布窗口完成。D 可独立并行。

### 21.11 必须新增或重写的测试

- v1→v3、v2→v3、V3 失败回滚、现有 approvals 保留。
- 计划快照并发：Key 作废、规则增删与 preview/push 交错，不推送作废 Key。
- R/A：空 R + 非空 A、同 Key 双命中、R∪A 去重、Key 顺序、一个渠道一个 PUT。
- 推送矩阵：全量 reauth → failed；reauth + 成功 → partial；reauth + 未授权；全量未授权 → skipped；全量失败 → failed。
- 授权：Host 变化 409；expected mode 缺失/空/非法 400；模式变化 409；replace 不降级 append；409 不写入授权。
- 规则：开关和编辑带 key_mode；缺失 400；模式未知/单 Key 保留 append。
- 渠道 DTO：扁平字段；未知模式为 null；推送预检错误文案。
- 前端：授权页状态、角标口径、刷新失败保留数据、规则页状态 map、设置页移除后初始化无异常。
- 旧测试重写：`api.rs` 的 confirm_channels 推送、无 body 授权；`push.rs` 的 confirm 参数；`store.rs` 的版本断言。

## 22. 审查结论

两个独立审查结论均为“需修改后进入计划”。以上契约已覆盖阻断问题。下一步是让用户确认这份修订后的设计，再进入实施计划。
