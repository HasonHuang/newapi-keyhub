# 侧边栏 KeyHub 健康检查实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让 Web 控制台侧边栏的“已连接”反映真实的 KeyHub 后端与数据库健康状态。

**Architecture:** 浏览器登录后轮询现有未认证接口 `GET healthz`。成功显示绿点和“已连接”；失败显示红点和“已断开”，并按 5 秒重试。页面隐藏、浏览器离线或退出登录时暂停。不修改后端，不轮询 NewAPI。

**Tech Stack:** 原生 JavaScript（无构建）、HTML、CSS、Rust/axum 现有 `/healthz` 接口。

**Spec:** `docs/superpowers/specs/2026-12-14-sidebar-health-status-design.md`

## Global Constraints

- 前端保持无构建、无外部依赖。`app.js` 顶部注释写明此约束。
- 所有请求使用相对路径，兼容 `BASE_PATH`。现有代码使用 `fetch('api/admin/...')`，本功能使用 `fetch('healthz')`。
- 不修改 Rust 后端、`/healthz` 接口或认证逻辑。
- 不轮询 NewAPI。NewAPI 状态继续由设置页“测试连接”提供。
- UI 文案使用中文，风格与现有界面一致。
- 资源由 `include_str!` 嵌入二进制。修改 `src/assets/` 后必须重新构建并重启服务，浏览器才能拿到新资源。
- 仓库约定：用户未明确要求前不提交。计划中的提交步骤必须先获得用户确认。

## Review Focus

1. `BASE_PATH` 部署：`healthz` 必须请求 `<BASE_PATH>/healthz`，不能落到域名根路径。验证：设置 `BASE_PATH=/keyhub` 后打开子路径页面，确认请求 URL 正确。
2. 服务停止与恢复：状态必须在 30 秒内变为“已断开”，服务恢复后 5 秒内变回“已连接”。验证：停止和重启服务。
3. 标签页隐藏：后台标签页不能继续轮询，返回前台时立即检查。验证：DevTools Network 观察 40 秒。
4. 浏览器离线：状态立即变为“已断开”，不发送无效请求；恢复在线后立即检查。验证：DevTools Offline 模式。
5. 退出登录或会话失效：轮询必须停止，登录页不能再发 `healthz` 请求。验证：退出登录后观察 Network 40 秒。

## Task 1: 侧边栏健康状态与轮询

**Files:**
- Modify: `src/assets/index.html:111-115`
- Modify: `src/assets/style.css:1214-1228`
- Modify: `src/assets/app.js`：
  - 顶部常量区，`RUNS_PAGE_SIZE` 之后。
  - `init()`（约 106-118 行）。
  - `showLogin()`（约 163-183 行）。
  - `showApp()`（约 185-203 行）。
  - `adminApi()` 的网络错误分支（约 304-306 行）。
  - `readJson()` 之后新增健康检查段。
- Test: 无 JavaScript 测试框架。按 ADR 0007，前端使用手工验收。

**Interfaces:**
- Consumes: `GET healthz`，响应为 `{"ok":true,"data":{"status":"ok",...}}`。该接口无需认证，并检查数据库。
- Consumes: 现有 DOM id `#sidebar-status-dot`、`#sidebar-status-text`，容器 class `.sidebar-status`。
- Produces: `startHealthMonitor()`、`stopHealthMonitor()`、`requestHealthCheck()`。这些函数只在本文件使用。

本项目没有前端测试框架。步骤 1 是手工红灯测试，步骤 8 是手工绿灯验收。不要引入测试框架或构建步骤。

- [ ] **Step 1: 确认现有失败行为**

运行：

```bash
BIND_ADDR=127.0.0.1:18080 \
DATABASE_PATH=/tmp/keyhub-health-manual.db \
ADMIN_TOKEN='dev-token' \
cargo run
```

打开 `http://127.0.0.1:18080/`，用 `dev-token` 登录。停止服务（终端按 Ctrl+C），等待 35 秒。

预期（失败）：侧边栏仍显示“已连接”。这证明当前状态是静态占位。

如果 `/tmp/keyhub-health-manual.db` 已存在，使用该数据库已有的管理员令牌。或者删除这个测试数据库和它的 `-wal`、`-shm` 文件，再启动服务。不要删除其他数据库。

- [ ] **Step 2: 修改初始 HTML**

将 `src/assets/index.html:112-115` 改为：

```html
        <div class="sidebar-status" role="status">
          <span id="sidebar-status-dot" class="status-dot is-checking" aria-hidden="true"></span>
          <span id="sidebar-status-text">连接中…</span>
        </div>
```

`role="status"` 让文本变化由屏幕阅读器礼貌播报。圆点保持 `aria-hidden="true"`。

- [ ] **Step 3: 增加检查中样式**

在 `src/assets/style.css` 的 `.status-dot` 规则之后、`.status-dot.is-offline` 之前加入：

```css
.status-dot.is-checking {
  background: var(--text-subtle);
  box-shadow: none;
  animation: none;
}
```

- [ ] **Step 4: 增加常量**

在 `src/assets/app.js` 顶部 `RUNS_PAGE_SIZE` 之后加入：

```js
const HEALTH_INTERVAL_MS = 30000;
const HEALTH_RETRY_MS = 5000;
const HEALTH_TIMEOUT_MS = 5000;
const HEALTH_LABELS = {
  checking: '连接中…',
  online: '已连接',
  offline: '已断开',
};
const HEALTH_TITLES = {
  checking: '正在检查与 KeyHub 服务的连接',
  online: '与 KeyHub 服务的连接正常',
  offline: '无法连接 KeyHub 服务，正在重试',
};
```

- [ ] **Step 5: 增加健康检查函数**

在 `src/assets/app.js` 的 `readJson()` 之后、`/* ---------- Routing ---------- */` 之前加入：

```js
/* ---------- Backend health ---------- */

let healthRunning = false;
let healthGeneration = 0;
let healthTimer = null;
let healthAbort = null;
let healthInFlight = false;

function bindHealthEvents() {
  window.addEventListener('online', requestHealthCheck);
  window.addEventListener('offline', () => {
    if (!healthRunning) return;
    setHealthStatus('offline');
    clearHealthTimer();
  });
  document.addEventListener('visibilitychange', () => {
    if (!healthRunning) return;
    if (document.visibilityState === 'visible') {
      requestHealthCheck();
    } else {
      clearHealthTimer();
    }
  });
}

function startHealthMonitor() {
  if (healthRunning) return;
  healthRunning = true;
  healthGeneration += 1;
  setHealthStatus('checking');
  requestHealthCheck();
}

function stopHealthMonitor() {
  healthRunning = false;
  healthGeneration += 1;
  clearHealthTimer();
  if (healthAbort) {
    healthAbort.abort();
    healthAbort = null;
    healthInFlight = false;
  }
}

function clearHealthTimer() {
  if (healthTimer === null) return;
  window.clearTimeout(healthTimer);
  healthTimer = null;
}

function requestHealthCheck() {
  if (!healthRunning) return;
  clearHealthTimer();
  runHealthCheck();
}

function runHealthCheck() {
  if (!healthRunning || healthInFlight) return;
  if (document.visibilityState === 'hidden') return;
  if (!navigator.onLine) {
    setHealthStatus('offline');
    return;
  }
  probeBackendHealth().then((healthy) => {
    if (healthy === null) return;
    if (!healthRunning || document.visibilityState === 'hidden') return;
    if (!navigator.onLine) {
      setHealthStatus('offline');
      return;
    }
    healthTimer = window.setTimeout(() => {
      healthTimer = null;
      runHealthCheck();
    }, healthy ? HEALTH_INTERVAL_MS : HEALTH_RETRY_MS);
  });
}

async function probeBackendHealth() {
  const generation = healthGeneration;
  const controller = new AbortController();
  healthAbort = controller;
  healthInFlight = true;
  const timeout = window.setTimeout(() => controller.abort(), HEALTH_TIMEOUT_MS);
  let healthy = false;
  try {
    const response = await fetch('healthz', {
      headers: { Accept: 'application/json' },
      cache: 'no-store',
      signal: controller.signal,
    });
    const payload = await response.json();
    healthy =
      response.ok &&
      payload &&
      payload.ok === true &&
      payload.data &&
      payload.data.status === 'ok';
  } catch {
    healthy = false;
  } finally {
    window.clearTimeout(timeout);
    if (healthAbort === controller) {
      healthInFlight = false;
      healthAbort = null;
    }
  }
  if (!healthRunning || generation !== healthGeneration) return null;
  if (!navigator.onLine) healthy = false;
  setHealthStatus(healthy ? 'online' : 'offline');
  return healthy;
}

function setHealthStatus(status) {
  const box = $('.sidebar-status');
  const dot = $('#sidebar-status-dot');
  const text = $('#sidebar-status-text');
  if (!box || !dot || !text) return;
  dot.classList.toggle('is-checking', status === 'checking');
  dot.classList.toggle('is-offline', status === 'offline');
  if (text.textContent !== HEALTH_LABELS[status]) {
    text.textContent = HEALTH_LABELS[status];
  }
  if (box.title !== HEALTH_TITLES[status]) {
    box.title = HEALTH_TITLES[status];
  }
}
```

- [ ] **Step 6: 绑定健康检查事件**

在 `src/assets/app.js` 的 `init()` 中，`bindStaticEvents();` 之后加入：

```js
  bindHealthEvents();
```

- [ ] **Step 7: 登录页停止轮询**

在 `showLogin()` 开头加入：

```js
  stopHealthMonitor();
```

- [ ] **Step 8: 应用页启动轮询**

在 `showApp()` 结尾加入：

```js
  startHealthMonitor();
```

- [ ] **Step 9: 管理 API 网络错误时立即检查**

在 `adminApi()` 的 `catch` 块中，`throw new ApiError(0, 'network_error', '网络错误，无法连接服务。');` 之前加入：

```js
    requestHealthCheck();
```

只处理网络错误（`status === 0`）。HTTP 错误和 401 走现有逻辑。

- [ ] **Step 10: 语法检查**

运行：

```bash
node --check src/assets/app.js
```

预期：无输出，退出码为 0。

- [ ] **Step 11: 运行现有健康接口测试**

运行：

```bash
cargo test health_endpoint_works_without_auth
```

预期：测试通过。本功能不修改后端，此步骤确认依赖的接口仍然正常。

- [ ] **Step 12: 手工验收**

重新构建并启动：

```bash
BIND_ADDR=127.0.0.1:18080 \
DATABASE_PATH=/tmp/keyhub-health-manual.db \
ADMIN_TOKEN='dev-token' \
cargo run
```

打开 `http://127.0.0.1:18080/` 并登录。逐项检查：

1. 首次进入：短暂显示“连接中…”，随后显示“已连接”，圆点为绿色并脉冲。
2. 停止服务：最多 30 秒后显示“已断开”，圆点为红色。重启服务：最多 5 秒后显示“已连接”。
3. 打开 DevTools Network，过滤 `healthz`。切换标签页后清空 Network 记录，等待 40 秒：没有新请求。回到页面：立即出现一次请求。
4. DevTools 切换到 Offline：立即显示“已断开”。恢复 Online：最多 5 秒后显示“已连接”。
5. 退出登录：登录页停留 40 秒，没有 `healthz` 请求。
6. 用 `BASE_PATH=/keyhub` 重启服务，打开 `http://127.0.0.1:18080/keyhub/`。重复第 1 至 3 项。确认请求 URL 是 `/keyhub/healthz`。

- [ ] **Step 13: 等待用户确认后提交**

不自动提交。用户确认后运行：

```bash
git add src/assets/index.html src/assets/style.css src/assets/app.js \
  docs/superpowers/specs/2026-12-14-sidebar-health-status-design.md \
  docs/superpowers/plans/2026-12-14-sidebar-health-status.md
git commit -m "feat: 侧边栏显示 KeyHub 后端健康状态"
```
