'use strict';

/* NewAPI KeyHub admin console. Vanilla JS, no build step, no external requests. */

const TOKEN_KEY = 'kb_admin_token';
const THEME_KEY = 'kb_theme';
const PAGE_SIZE = 50;
const RUNS_PAGE_SIZE = 20;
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

const VIEWS = {
  overview: {
    title: '概览',
    subtitle: '服务状态与最近推送。',
  },
  keys: {
    title: 'API Keys',
    subtitle: '每个订阅只保留最新 Key。旧 Key 自动作废并保留记录。',
  },
  rules: {
    title: '推送规则',
    subtitle: '把订阅与模型映射到 NewAPI 渠道。',
  },
  channels: {
    title: '渠道授权',
    subtitle: '授权本服务写入渠道 Key。授权按 Host + 渠道记录。',
  },
  schedules: {
    title: '调度',
    subtitle: '配置每日时间或 cron。保存后 1 秒内生效。',
  },
  runs: {
    title: '推送记录',
    subtitle: '查看每次推送与每个渠道的结果。',
  },
  'collect-clients': {
    title: '采集客户端',
    subtitle: '管理采集客户端、令牌与订阅。',
  },
  'collect-batches': {
    title: '采集批次',
    subtitle: '发起采集、查看结果并推送到 NewAPI。',
  },
  settings: {
    title: '设置',
    subtitle: '运行配置、认证状态与接口说明。',
  },
};

const state = {
  settings: null,
  collectSettings: null,
  ingestRevealed: false,
  token: localStorage.getItem(TOKEN_KEY) || '',
  ingestCommand: '',
  view: 'overview',
  detailId: null,
  stats: null,
  recentRuns: [],
  keys: {
    status: 'active',
    q: '',
    limit: PAGE_SIZE,
    offset: 0,
    total: 0,
    items: [],
    revealed: new Set(),
  },
  rules: [],
  channels: [],
  channelMeta: new Map(),
  channelMetaLoaded: false,
  channelMetaStale: false,
  channelAuth: new Map(),
  channelAuthSummary: null,
  channelAuthHost: '',
  channelAuthConfigured: false,
  channelAuthLoaded: false,
  channelAuthError: false,
  channelAuthFilter: 'all',
  channelAuthSeq: 0,
  schedules: [],
  schedulesDirty: false,
  runs: { limit: RUNS_PAGE_SIZE, offset: 0, total: 0, items: [] },
  viewSeq: 0,
  modalOnClose: null,
  modalReturnFocus: null,
  modalCloseGuard: null,
  runDetailSeq: 0,
  channelsLoaded: false,
};

class ApiError extends Error {
  constructor(status, code, message, field) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
    this.code = code;
    this.field = field;
  }
}

const $ = (selector, root = document) => root.querySelector(selector);
const $$ = (selector, root = document) => Array.from(root.querySelectorAll(selector));

document.addEventListener('DOMContentLoaded', init);

function init() {
  initTheme();
  bindStaticEvents();
  bindHealthEvents();
  window.addEventListener('hashchange', routeFromHash);

  if (state.token) {
    verifySession()
      .then(() => showApp())
      .catch(() => showLogin());
  } else {
    showLogin();
  }
}

/* ---------- Theme ---------- */

function initTheme() {
  const saved = localStorage.getItem(THEME_KEY);
  if (saved === 'light' || saved === 'dark') {
    document.documentElement.dataset.theme = saved;
  }
  updateThemeLabel();
}

function effectiveTheme() {
  const explicit = document.documentElement.dataset.theme;
  if (explicit === 'light' || explicit === 'dark') return explicit;
  return window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
}

function toggleTheme() {
  const next = effectiveTheme() === 'dark' ? 'light' : 'dark';
  document.documentElement.dataset.theme = next;
  localStorage.setItem(THEME_KEY, next);
  updateThemeLabel();
}

function updateThemeLabel() {
  const label = effectiveTheme() === 'dark' ? '切换为浅色主题' : '切换为深色主题';
  $$('.theme-toggle').forEach((button) => {
    button.setAttribute('aria-label', label);
    button.title = label;
  });
}

/* ---------- Auth ---------- */

async function verifySession() {
  const response = await fetch('api/admin/me', {
    headers: { Authorization: `Bearer ${state.token}`, Accept: 'application/json' },
  });
  if (!response.ok) {
    throw new ApiError(response.status, 'unauthorized', '令牌无效或已过期');
  }
  return readJson(response);
}

function showLogin(message = '') {
  stopHealthMonitor();
  const app = $('#app');
  const login = $('#login-view');
  const boot = $('#boot-screen');
  const skip = $('.skip-link');
  if (boot) boot.hidden = true;
  app.hidden = true;
  login.hidden = false;
  if (skip) {
    skip.href = '#login-token';
    skip.textContent = '跳到登录表单';
  }
  const error = $('#login-error');
  if (message) {
    error.textContent = message;
    error.hidden = false;
  } else {
    error.hidden = true;
  }
  window.setTimeout(() => $('#login-token').focus(), 30);
}

function showApp() {
  const boot = $('#boot-screen');
  const skip = $('.skip-link');
  if (boot) boot.hidden = true;
  $('#login-view').hidden = true;
  $('#app').hidden = false;
  if (skip) {
    skip.href = '#main-content';
    skip.textContent = '跳到主要内容';
  }
  if (!location.hash.startsWith('#/')) {
    location.hash = '#/overview';
  }
  routeFromHash();
  loadStatsQuietly();
  if (state.view !== 'channels' && state.view !== 'rules') {
    loadAuthorizations().catch(() => {});
  }
  startHealthMonitor();
}

function logout(message = '') {
  closeModal({ force: true });
  state.token = '';
  state.stats = null;
  state.recentRuns = [];
  state.keys.items = [];
  state.keys.total = 0;
  state.keys.revealed.clear();
  state.rules = [];
  state.channels = [];
  state.channelsLoaded = false;
  state.channelMeta.clear();
  state.channelMetaLoaded = false;
  state.channelMetaStale = false;
  state.channelAuth.clear();
  state.channelAuthSummary = null;
  state.channelAuthHost = '';
  state.channelAuthConfigured = false;
  state.channelAuthLoaded = false;
  state.channelAuthError = false;
  state.channelAuthFilter = 'all';
  state.channelAuthSeq += 1;
  state.schedules = [];
  state.runs.items = [];
  state.settings = null;
  state.ingestRevealed = false;
  localStorage.removeItem(TOKEN_KEY);
  showLogin(message);
}

function requestLogout() {
  confirmAction({
    title: '退出登录？',
    message: '浏览器中的管理员令牌会被清除。',
    confirmLabel: '退出',
    danger: false,
  }).then((confirmed) => {
    if (confirmed) logout();
  });
}

async function handleLoginSubmit(event) {
  event.preventDefault();
  const input = $('#login-token');
  const button = $('#login-submit');
  const error = $('#login-error');
  const token = input.value.trim();
  if (!token) {
    error.textContent = '请输入管理员令牌。';
    error.hidden = false;
    input.focus();
    return;
  }
  error.hidden = true;
  setBusy(button, true);
  state.token = token;
  try {
    await verifySession();
    localStorage.setItem(TOKEN_KEY, token);
    input.value = '';
    showApp();
  } catch (err) {
    state.token = '';
    error.textContent =
      err instanceof ApiError && err.status === 401
        ? '令牌不正确，请检查后重试。'
        : '无法连接服务，请稍后重试。';
    error.hidden = false;
    input.focus();
  } finally {
    setBusy(button, false);
  }
}

function toggleLoginPassword() {
  const input = $('#login-token');
  const button = $('#login-toggle');
  const showing = input.type === 'text';
  input.type = showing ? 'pass' + 'word' : 'text';
  button.setAttribute('aria-pressed', String(!showing));
  button.setAttribute('aria-label', showing ? '显示令牌' : '隐藏令牌');
  button.querySelector('use').setAttribute('href', showing ? '#i-eye' : '#i-eye-off');
}

/* ---------- API ---------- */

async function adminApi(path, options = {}) {
  const { method = 'GET', body, auth = true, signal } = options;
  const headers = { Accept: 'application/json' };
  if (auth && state.token) headers.Authorization = `Bearer ${state.token}`;
  if (body !== undefined) headers['Content-Type'] = 'application/json';

  let response;
  try {
    response = await fetch(`api/admin${path}`, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
      signal,
    });
  } catch (err) {
    if (isAbortError(err)) throw err;
    requestHealthCheck();
    throw new ApiError(0, 'network_error', '网络错误，无法连接服务。');
  }

  if (response.status === 401 && auth) {
    logout('会话已失效，请重新输入管理员令牌。');
    throw new ApiError(401, 'unauthorized', '会话已失效。');
  }
  return parseApiResponse(response);
}

async function adminRawGet(path, { signal } = {}) {
  const headers = { Accept: 'text/csv, application/json' };
  if (state.token) headers.Authorization = `Bearer ${state.token}`;
  let response;
  try {
    response = await fetch(`api/admin${path}`, { headers, signal });
  } catch (err) {
    if (isAbortError(err)) throw err;
    requestHealthCheck();
    throw new ApiError(0, 'network_error', '网络错误，无法连接服务。');
  }
  if (response.status === 401) {
    logout('会话已失效，请重新输入管理员令牌。');
    throw new ApiError(401, 'unauthorized', '会话已失效。');
  }
  return response;
}

function isAbortError(err) {
  return Boolean(err && err.name === 'AbortError');
}

async function parseApiResponse(response) {
  let payload = null;
  try {
    payload = await response.json();
  } catch {
    payload = null;
  }
  if (!response.ok || !payload || payload.ok === false) {
    const error = payload && payload.error ? payload.error : {};
    throw new ApiError(
      response.status,
      error.code || 'http_error',
      error.message || `请求失败（HTTP ${response.status}）。`,
      error.field,
    );
  }
  return payload.data;
}

async function readJson(response) {
  const payload = await response.json();
  if (!response.ok || payload.ok === false) {
    const error = payload && payload.error ? payload.error : {};
    throw new ApiError(
      response.status,
      error.code || 'http_error',
      error.message || `请求失败（HTTP ${response.status}）。`,
      error.field,
    );
  }
  return payload.data;
}

/* ---------- Backend health ---------- */

let healthRunning = false;
let healthGeneration = 0;
let healthTimer = null;
let healthAbort = null;
let healthInFlight = false;
let healthCheckPending = false;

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
  healthCheckPending = false;
  setHealthStatus('checking');
  requestHealthCheck();
}

function stopHealthMonitor() {
  healthRunning = false;
  healthGeneration += 1;
  healthCheckPending = false;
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
  if (healthInFlight) {
    healthCheckPending = true;
    return;
  }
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
    if (!healthRunning) return;
    if (healthCheckPending) {
      healthCheckPending = false;
      runHealthCheck();
      return;
    }
    if (document.visibilityState === 'hidden') return;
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

/* ---------- Routing ---------- */

function routeFromHash() {
  if ($('#app').hidden) return;
  const match = location.hash.match(/^#\/([a-z0-9-]+)(?:\/(\d+))?/);
  const view = match && VIEWS[match[1]] ? match[1] : 'overview';
  const detailId = match && match[2] ? Number(match[2]) : null;
  if (view === state.view && state.detailId === detailId && state.stats) return;
  state.view = view;
  state.detailId = detailId;
  switchView(view, detailId);
}

async function switchView(view, detailId = null) {
  const meta = VIEWS[view];
  $('#page-title').textContent = meta.title;
  $('#page-subtitle').textContent = meta.subtitle;
  document.title = `${meta.title} · NewAPI KeyHub`;

  $$('.nav-link').forEach((link) => {
    if (link.dataset.view === view) {
      link.setAttribute('aria-current', 'page');
    } else {
      link.removeAttribute('aria-current');
    }
  });
  const activeLink = $('.nav-link[aria-current="page"]');
  if (
    activeLink &&
    activeLink.scrollIntoView &&
    window.matchMedia('(max-width: 1160px)').matches
  ) {
    activeLink.scrollIntoView({ block: 'nearest', inline: 'center' });
  }
  $$('[data-view-panel]').forEach((panel) => {
    panel.hidden = panel.dataset.viewPanel !== view;
  });
  renderTopbarActions(view);

  const seq = ++state.viewSeq;
  try {
    await loadView(view, seq, detailId);
  } catch (err) {
    if (seq !== state.viewSeq) return;
    if (err instanceof ApiError && err.status === 401) return;
    clearAllTableBusy();
    toast(err.message || '加载失败。', 'error');
  }
}

async function loadView(view, seq, detailId = null) {
  switch (view) {
    case 'overview':
      await loadOverview(seq);
      break;
    case 'keys':
      await loadKeys(seq);
      break;
    case 'rules':
      await loadRules(seq);
      break;
    case 'channels':
      await loadAuthorizations();
      break;
    case 'schedules':
      await loadSchedules(seq);
      break;
    case 'runs':
      await loadRuns(seq);
      break;
    case 'settings':
      await loadSettings(seq);
      break;
    case 'collect-clients': {
      const root = $('#collect-clients-root');
      if (window.CollectUI && typeof window.CollectUI.mountClients === 'function') {
        window.CollectUI.mountClients(root);
      } else {
        showCollectUnavailable(root);
      }
      break;
    }
    case 'collect-batches': {
      const root = $('#collect-batches-root');
      if (detailId) {
        if (window.CollectUI && typeof window.CollectUI.mountBatchDetail === 'function') {
          window.CollectUI.mountBatchDetail(root, detailId);
        } else {
          showCollectUnavailable(root);
        }
      } else if (window.CollectUI && typeof window.CollectUI.mountBatches === 'function') {
        window.CollectUI.mountBatches(root);
      } else {
        showCollectUnavailable(root);
      }
      break;
    }
    default:
      break;
  }
}

function showCollectUnavailable(root) {
  if (!root) return;
  root.replaceChildren();
  const line = document.createElement('p');
  line.className = 'table-placeholder';
  line.textContent = '采集界面未加载。';
  root.append(line);
}

function renderTopbarActions(view) {
  const container = $('#topbar-actions');
  container.innerHTML = '';
  const actions = [];

  if (view === 'overview') {
    const refreshButton = actionButton('刷新', 'i-refresh', 'btn-secondary', () => {
      runRefresh(refreshButton, () => loadOverview(state.viewSeq));
    });
    refreshButton.setAttribute('aria-label', '刷新列表');
    refreshButton.setAttribute('aria-busy', 'false');
    actions.push(
      refreshButton,
      actionButton('立即推送', 'i-play', 'btn-primary', startPushFlow),
    );
  }
  actions.forEach((button) => container.append(button));
}

function actionButton(label, icon, variant, handler) {
  const button = document.createElement('button');
  button.type = 'button';
  button.className = `btn ${variant}`;
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('class', 'icon');
  svg.setAttribute('aria-hidden', 'true');
  const use = document.createElementNS('http://www.w3.org/2000/svg', 'use');
  use.setAttribute('href', `#${icon}`);
  svg.append(use);
  button.append(svg, document.createTextNode(label));
  button.addEventListener('click', handler);
  return button;
}

/* ---------- Overview ---------- */

async function loadOverview(seq = state.viewSeq) {
  $('#stat-active-keys').textContent = '–';
  $('#stat-subscriptions').textContent = '–';
  $('#stat-rules').textContent = '–';
  $('#stat-next-push').textContent = '–';
  setTablePlaceholder('#recent-runs-body', 5);

  const [stats, runs] = await Promise.all([
    adminApi('/stats'),
    adminApi('/runs?limit=5&offset=0'),
  ]);
  if (seq !== state.viewSeq || state.view !== 'overview') return;

  state.stats = stats;
  state.recentRuns = runs.items;
  renderStats();
  renderRecentRuns();
  renderBanner();
  updateIngestSnippet();
}

function renderStats() {
  const stats = state.stats;
  if (!stats) return;

  $('#stat-active-keys').textContent = formatNumber(stats.active_keys);
  $('#stat-active-keys-hint').textContent =
    stats.invalidated_keys > 0
      ? `另有 ${formatNumber(stats.invalidated_keys)} 条已作废`
      : '正在使用';
  $('#stat-subscriptions').textContent = formatNumber(stats.subscriptions);
  $('#stat-rules').textContent = `${formatNumber(stats.rules_enabled)} / ${formatNumber(stats.rules_total)}`;
  $('#stat-rules-hint').textContent =
    stats.rules_total > 0 ? '启用 / 全部规则' : '订阅 + 模型 → 渠道';

  const next = nextScheduledRun(stats);
  if (next) {
    $('#stat-next-push').textContent = formatDateTime(next.next_run_ms);
    $('#stat-next-push-hint').textContent = `${relativeTime(next.next_run_ms)} · ${next.expression}`;
  } else if (stats.schedules && stats.schedules.length > 0) {
    $('#stat-next-push').textContent = '等待解析';
    $('#stat-next-push-hint').textContent = stats.timezone || '本地时区';
  } else {
    $('#stat-next-push').textContent = '未配置';
    $('#stat-next-push-hint').textContent = '定时推送已关闭';
  }

  const version = $('#version-label');
  const settingsVersion = $('#setting-version');
  if (version) version.textContent = `v${stats.version}`;
  if (settingsVersion) settingsVersion.textContent = `v${stats.version}`;
}

function nextScheduledRun(stats) {
  const items = (stats.next_runs || []).filter((item) => item.next_run_ms);
  if (!items.length) return null;
  return items.reduce((earliest, item) =>
    item.next_run_ms < earliest.next_run_ms ? item : earliest,
  );
}

function renderRecentRuns() {
  clearTableBusy('#recent-runs-body');
  const body = $('#recent-runs-body');
  const empty = $('#recent-runs-empty');
  const runs = state.recentRuns || [];
  if (!runs.length) {
    body.innerHTML = '';
    body.closest('.table-scroll').hidden = true;
    empty.hidden = false;
    return;
  }
  body.closest('.table-scroll').hidden = false;
  empty.hidden = true;
  body.innerHTML = runs
    .map(
      (run) => `<tr>
        <td class="nowrap">${esc(formatDateTime(run.started_at_ms))}</td>
        <td>${triggerBadge(run.trigger)}</td>
        <td>${runStatusBadge(run.status)}</td>
        <td class="nowrap">${formatNumber(run.channels_ok)} / ${formatNumber(run.channels_total)}</td>
        <td class="nowrap">${formatNumber(run.keys_pushed)}</td>
      </tr>`,
    )
    .join('');
}

function renderBanner() {
  const stats = state.stats;
  const banner = $('#banner');
  const title = $('#banner-title');
  const text = $('#banner-text');
  const action = $('#banner-action');
  action.innerHTML = '';
  banner.hidden = true;

  if (!stats) return;

  if (!stats.newapi_configured) {
    showBanner(
      'NewAPI 未配置',
      '请到设置页填写 NewAPI Host 与推送令牌。收集功能仍可用。',
      'warning',
      '前往设置',
      () => {
        location.hash = '#/settings';
      },
    );
    return;
  }

  if (stats.rules_total === 0) {
    showBanner(
      '还没有推送规则',
      '规则决定每个 Key 进入哪个渠道。没有规则时，定时推送会跳过。',
      'warning',
      '新增规则',
      () => {
        location.hash = '#/rules';
      },
    );
    return;
  }

  if (stats.rules_enabled === 0) {
    showBanner(
      '没有启用的规则',
      '全部规则已停用。定时推送会记录 skipped，不会写入 NewAPI。',
      'warning',
      '管理规则',
      () => {
        location.hash = '#/rules';
      },
    );
    return;
  }

  const summary = stats.authorization_summary;
  if (summary && Number(summary.actionable_total) > 0) {
    const ready = Number(summary.ready_to_authorize) || 0;
    const reauth = Number(summary.requires_reauthorization) || 0;
    const parts = [];
    if (ready > 0) parts.push(`${formatNumber(ready)} 个渠道待授权`);
    if (reauth > 0) parts.push(`${formatNumber(reauth)} 个渠道需要重新授权`);
    showBanner(
      '有渠道需要授权',
      `${parts.join('，')}。定时推送和手动推送都会跳过这些渠道。`,
      'warning',
      '去渠道授权',
      () => {
        location.hash = '#/channels';
      },
    );
  }
}

function showBanner(title, text, variant, actionLabel, onAction) {
  const banner = $('#banner');
  banner.hidden = false;
  banner.classList.toggle('banner-warning', variant === 'warning');
  $('#banner-title').textContent = title;
  $('#banner-text').textContent = text;
  const action = $('#banner-action');
  action.innerHTML = '';
  if (actionLabel) {
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'btn btn-sm btn-secondary';
    button.textContent = actionLabel;
    button.addEventListener('click', onAction);
    action.append(button);
  }
}

function baseUrl() {
  return new URL('.', location.href).href.replace(/\/$/, '');
}

function basePath() {
  return new URL('.', location.href).pathname.replace(/\/$/, '');
}

function shellCommand(base) {
  return `curl -X POST ${base}/api/v1/keys \\\n  -H 'Authorization: Bearer <INGEST_TOKEN>' \\\n  -H 'Content-Type: application/json' \\\n  -d '{"key":"sk-...","subscription":"anthropic/console","model":["claude-sonnet-4-5","claude-opus-4-5"]}'`;
}

function updateIngestSnippet() {
  state.ingestCommand = shellCommand(baseUrl());
  const display = shellCommand(`<origin>${basePath()}`);
  $('#ingest-curl').textContent = display;
  $('#settings-curl').textContent = display;

  const note = $('#ingest-auth-note');
  if (note) {
    note.textContent = '上报接口要求 Bearer Token。请在设置页查看上报令牌。<origin> 为当前访问地址。';
    note.classList.remove('panel-note-warning');
  }
}

/* ---------- Keys ---------- */

async function loadKeys(seq = state.viewSeq, refresh = false) {
  if (!refresh) setTablePlaceholder('#keys-tbody', 6);
  const params = new URLSearchParams({
    status: state.keys.status,
    limit: String(state.keys.limit),
    offset: String(state.keys.offset),
  });
  if (state.keys.q) params.set('q', state.keys.q);
  const data = await adminApi(`/keys?${params.toString()}`);
  if (seq !== state.viewSeq || state.view !== 'keys') return;
  state.keys.items = data.items;
  state.keys.total = data.total;
  renderKeys();
}

function renderKeys() {
  clearTableBusy('#keys-tbody');
  hideKeyTooltip();
  const { items, total, limit, offset, q, revealed } = state.keys;
  const body = $('#keys-tbody');
  const empty = $('#keys-empty');
  const scrolling = body.closest('.table-scroll');

  $('#keys-count-label').textContent = `共 ${formatNumber(total)} 条${q ? `，搜索“${q}”` : ''}。`;
  $('#keys-total').textContent = `共 ${formatNumber(total)} 条`;
  const pages = Math.max(1, Math.ceil(total / limit));
  const page = Math.floor(offset / limit) + 1;
  $('#keys-page-label').textContent = `第 ${page} / ${pages} 页`;
  $('#keys-prev').disabled = offset <= 0;
  $('#keys-next').disabled = offset + limit >= total;

  if (!items.length) {
    body.innerHTML = '';
    scrolling.hidden = true;
    empty.hidden = false;
    return;
  }
  scrolling.hidden = false;
  empty.hidden = true;

  body.innerHTML = items
    .map((item) => {
      const isRevealed = revealed.has(item.id);
      const keyText = isRevealed ? item.key : maskKey(item.key);
      return `<tr>
        <td><div class="row-primary"><strong>${esc(item.subscription)}</strong><small>#${item.id}</small></div></td>
        <td>${modelChips(item.models, item.model)}</td>
        <td>
          <div class="key-field">
            <span class="key-value ${isRevealed ? 'is-revealed' : ''}" data-key-display="${item.id}">${esc(keyText)}</span>
            <span class="row-actions">
              <button type="button" class="btn btn-icon btn-ghost btn-sm" data-action="reveal" data-id="${item.id}" aria-label="${isRevealed ? '隐藏 Key' : '显示 Key'}" title="${isRevealed ? '隐藏 Key' : '显示 Key'}">
                <svg class="icon" aria-hidden="true"><use href="#${isRevealed ? 'i-eye-off' : 'i-eye'}"></use></svg>
              </button>
              <button type="button" class="btn btn-icon btn-ghost btn-sm" data-action="copy" data-id="${item.id}" aria-label="复制 Key" title="复制 Key">
                <svg class="icon" aria-hidden="true"><use href="#i-copy"></use></svg>
              </button>
            </span>
          </div>
        </td>
        <td class="nowrap">${esc(formatDateTime(item.reported_at_ms))}</td>
        <td>${keyStatusBadge(item.status)}</td>
        <td class="cell-actions">
          ${
            item.status === 'active'
              ? `<span class="row-actions">
                  <button type="button" class="btn btn-icon btn-ghost btn-sm" data-action="edit" data-id="${item.id}" aria-label="编辑 Key" title="编辑 Key">
                    <svg class="icon" aria-hidden="true"><use href="#i-edit"></use></svg>
                  </button>
                  <button type="button" class="btn btn-sm btn-danger-ghost" data-action="invalidate" data-id="${item.id}">作废</button>
                </span>`
              : '<span class="muted">—</span>'
          }
        </td>
      </tr>`;
    })
    .join('');
}

function modelChips(models, fallback) {
  const list = Array.isArray(models) && models.length ? models : [fallback || '—'];
  return `<span class="model-list">${list.map((model) => `<span class="mono">${esc(model)}</span>`).join('')}</span>`;
}

function handleKeysTableClick(event) {
  const button = event.target.closest('button[data-action]');
  if (!button) return;
  const id = Number(button.dataset.id);
  const item = state.keys.items.find((key) => key.id === id);
  if (!item) return;
  const action = button.dataset.action;

  if (action === 'reveal') {
    const fromKeyboard = event.detail === 0;
    if (state.keys.revealed.has(id)) state.keys.revealed.delete(id);
    else state.keys.revealed.add(id);
    renderKeys();
    if (fromKeyboard) {
      $('#keys-tbody')
        .querySelector(`button[data-action="reveal"][data-id="${id}"]`)
        ?.focus({ preventScroll: true });
    }
    return;
  }
  if (action === 'copy') {
    copyText(item.key, 'Key 已复制。', button);
    return;
  }
  if (action === 'edit') {
    if (item.status !== 'active') return;
    openEditKeyModal(item);
    return;
  }
  if (action === 'invalidate') {
    confirmAction({
      title: '作废这个 Key？',
      message: `订阅 <strong>${esc(item.subscription)}</strong> 将可以上报新 Key。本操作不会清空 NewAPI 渠道。`,
      confirmLabel: '作废 Key',
      danger: true,
    }).then(async (confirmed) => {
      if (!confirmed) return;
      try {
        await adminApi(`/keys/${id}/invalidate`, { method: 'POST' });
        toast('Key 已作废。');
        state.keys.revealed.delete(id);
        await loadKeys(state.viewSeq);
        if (state.stats) loadStatsQuietly();
        loadAuthorizations().catch(() => {});
      } catch (err) {
        toast(err.message, 'error');
      }
    });
  }
}

let keyTooltipTimer = 0;

function hideKeyTooltip() {
  window.clearTimeout(keyTooltipTimer);
  const tooltip = $('#key-tooltip');
  if (!tooltip) return;
  tooltip.classList.remove('is-visible');
  tooltip.setAttribute('aria-hidden', 'true');
}

function positionFloatingTooltip(tooltip, anchor, margin = 8) {
  const rect = anchor.getBoundingClientRect();
  const width = tooltip.offsetWidth;
  const height = tooltip.offsetHeight;
  let left = rect.left + rect.width / 2 - width / 2;
  left = Math.min(Math.max(left, margin), window.innerWidth - width - margin);
  let top = rect.top - height - margin;
  if (top < margin) top = rect.bottom + margin;
  if (top + height > window.innerHeight - margin) {
    top = Math.max(margin, window.innerHeight - height - margin);
  }
  tooltip.style.left = `${Math.round(left)}px`;
  tooltip.style.top = `${Math.round(top)}px`;
}

function showKeyTooltip(anchor) {
  const tooltip = $('#key-tooltip');
  if (!tooltip) return;
  tooltip.textContent = anchor.textContent;
  tooltip.style.maxWidth = `${Math.min(520, window.innerWidth - 16)}px`;
  tooltip.classList.add('is-visible');
  tooltip.setAttribute('aria-hidden', 'false');
  positionFloatingTooltip(tooltip, anchor, 8);
}

function hideHelpTooltip() {
  const tooltip = $('#help-tooltip');
  if (!tooltip) return;
  tooltip.classList.remove('is-visible');
  tooltip.setAttribute('aria-hidden', 'true');
  if (
    typeof tooltip.hidePopover === 'function' &&
    tooltip.matches(':popover-open')
  ) {
    tooltip.hidePopover();
  }
}

function showHelpTooltip(anchor) {
  const tooltip = $('#help-tooltip');
  if (!tooltip) return;
  const text = anchor.dataset.help || '';
  if (!text) return;
  tooltip.textContent = text;
  if (
    typeof tooltip.showPopover === 'function' &&
    !tooltip.matches(':popover-open')
  ) {
    tooltip.showPopover();
  }
  tooltip.classList.add('is-visible');
  tooltip.setAttribute('aria-hidden', 'false');
  positionFloatingTooltip(tooltip, anchor, 6);
}

function handleKeyTooltipEnter(event) {
  const anchor = event.target.closest('.key-value');
  if (!anchor || !anchor.closest('#keys-tbody')) return;
  window.clearTimeout(keyTooltipTimer);
  keyTooltipTimer = window.setTimeout(() => {
    if (anchor.isConnected) showKeyTooltip(anchor);
  }, 220);
}

function handleKeyTooltipLeave(event) {
  if (event.target.closest('.key-value')) hideKeyTooltip();
}

function openAddKeyModal() {
  const body = `<form id="add-key-form" class="modal-form" novalidate>
    <div class="field">
      <label for="add-key-value">API Key <span class="required">*</span></label>
      <input id="add-key-value" name="key" autocomplete="off" spellcheck="false" placeholder="sk-..." required>
      <p class="field-hint">不能包含换行或控制字符。</p>
    </div>
    <div class="form-row">
      <div class="field">
        <label for="add-key-subscription">订阅 <span class="required">*</span></label>
        <input id="add-key-subscription" name="subscription" autocomplete="off" placeholder="例如 anthropic/console" required>
        <p class="field-hint">订阅是 Key 的身份。格式：供应商标识/订阅标识。区分大小写。同一订阅只保留最新 Key。</p>
      </div>
      <div class="field">
        <label for="add-key-model-input">模型 <span class="required">*</span></label>
        <div class="chip-input" id="add-key-model-chips-box">
          <div class="chip-list" id="add-key-model-chips" role="list"></div>
          <input id="add-key-model-input" autocomplete="off" spellcheck="false" placeholder="输入模型，Enter 添加" required aria-required="true" aria-describedby="add-key-model-hint add-key-model-error">
        </div>
        <p id="add-key-model-hint" class="field-hint">输入模型后按 Enter 添加。可添加多个模型；任意一个模型匹配规则即可推送。</p>
        <p id="add-key-model-error" class="field-error" role="alert" hidden></p>
      </div>
    </div>
    <p id="add-key-error" class="form-error" role="alert" hidden></p>
    <div class="notice notice-warning">
      <svg class="icon" aria-hidden="true"><use href="#i-alert"></use></svg>
      <p>同一订阅上报新 Key 时，旧 Key 立即作废。请确认订阅名正确。</p>
    </div>
  </form>`;

  let modelChip = null;

  openModal({
    title: '添加 API Key',
    body,
    actions: [
      { label: '取消', variant: 'ghost' },
      {
        label: '保存 Key',
        variant: 'primary',
        onClick: async () => {
          const form = $('#add-key-form');
          const chip = modelChip;
          const error = $('#add-key-error');
          error.hidden = true;
          if (!chip.commit()) {
            chip.focus();
            return false;
          }
          const models = chip.values();
          if (!models.length) {
            chip.setError('请至少添加一个模型。');
            chip.focus();
            return false;
          }
          const payload = {
            key: form.key.value,
            subscription: form.subscription.value,
            model: models.length === 1 ? models[0] : models,
          };
          try {
            const outcome = await adminApi('/keys', { method: 'POST', body: payload });
            let message = 'Key 已保存。';
            if (outcome.replaced) message = `Key 已保存，旧 Key #${outcome.replaced.id} 已作废。`;
            else if (outcome.refreshed)
              message = outcome.models_changed
                ? 'Key 已存在，模型列表已更新，上报时间已刷新。'
                : 'Key 已存在，上报时间已刷新。';
            toast(message, outcome.replaced || outcome.models_changed ? 'warning' : 'success');
            if (state.view === 'keys') await loadKeys(state.viewSeq);
            loadStatsQuietly();
            loadAuthorizations().catch(() => {});
            return true;
          } catch (err) {
            const field = err.field;
            if (field === 'model' || field === 'models') {
              chip.setError(err.message);
              chip.focus();
            } else {
              error.textContent = err.message;
              error.hidden = false;
              if (field && form[field]) form[field].focus();
            }
            return false;
          }
        },
      },
    ],
  });

  modelChip = bindChipInput({
    box: $('#add-key-model-chips-box'),
    list: $('#add-key-model-chips'),
    input: $('#add-key-model-input'),
    errorEl: $('#add-key-model-error'),
    maxItems: MODEL_MAX_COUNT,
    maxLen: MODEL_MAX_LEN,
    maxLenMessage: `模型不能超过 ${MODEL_MAX_LEN} 个字符。`,
    controlMessage: '模型不能包含控制字符。',
    maxItemsMessage: `最多添加 ${MODEL_MAX_COUNT} 个模型。`,
    removeLabel: (value) => `移除模型 ${value}`,
    removeTitle: '移除模型',
  });
}

function openEditKeyModal(item) {
  const models =
    Array.isArray(item.models) && item.models.length ? item.models : [item.model];
  const body = `<form id="edit-key-form" class="modal-form" novalidate>
    <div class="field">
      <label for="edit-key-value">API Key <span class="required">*</span></label>
      <input id="edit-key-value" name="key" autocomplete="off" spellcheck="false" placeholder="当前 ${escAttr(maskKey(item.key))}，输入新 Key 替换" required>
      <p class="field-hint">原 Key 不回显。输入新 Key 后保存会替换原 Key。不能包含换行或控制字符。</p>
    </div>
    <div class="form-row">
      <div class="field">
        <label for="edit-key-subscription">订阅</label>
        <input id="edit-key-subscription" value="${escAttr(item.subscription)}" readonly>
      </div>
      <div class="field">
        <span class="field-label" id="edit-key-models-label">模型</span>
        <div class="chip-input is-readonly" role="list" aria-labelledby="edit-key-models-label">
          ${models
            .map(
              (model) =>
                `<span class="chip" role="listitem"><span class="chip-label">${esc(model)}</span></span>`,
            )
            .join('')}
        </div>
      </div>
    </div>
    <p class="field-hint">仅 Key 值可修改。订阅、模型、状态和上报时间保持不变。</p>
    <p id="edit-key-error" class="form-error" role="alert" hidden></p>
  </form>`;

  openModal({
    title: `编辑 API Key #${item.id}`,
    body,
    actions: [
      { label: '取消', variant: 'ghost' },
      {
        label: '保存 Key',
        variant: 'primary',
        onClick: async () => {
          const form = $('#edit-key-form');
          const error = $('#edit-key-error');
          error.hidden = true;
          if (!form.key.value.trim()) {
            error.textContent = '请输入新的 API Key。';
            error.hidden = false;
            form.key.focus();
            return false;
          }
          try {
            await adminApi(`/keys/${item.id}`, {
              method: 'PUT',
              body: { key: form.key.value },
            });
          } catch (err) {
            error.textContent = err.message;
            error.hidden = false;
            if (err.field && form[err.field]) form[err.field].focus();
            return false;
          }
          state.keys.revealed.delete(item.id);
          toast('Key 已更新。');
          loadKeys(state.viewSeq).catch((err) => toast(err.message, 'error'));
          return true;
        },
      },
    ],
  });
}

/* ---------- Key import and export ---------- */

const KEY_IMPORT_MAX_BYTES = 5 * 1024 * 1024;
const KEY_IMPORT_MAX_ROWS = 10_000;
const KEY_IMPORT_ROW_PAGE_SIZE = 20;
const KEY_IMPORT_RESULT_META = {
  new: { label: '可新增', badge: 'badge-success' },
  update: { label: '模型更新', badge: 'badge-info' },
  conflict: { label: '冲突', badge: 'badge-warning' },
  unchanged: { label: '无变化', badge: 'badge-neutral' },
  invalidated: { label: '已作废跳过', badge: 'badge-muted' },
  invalid: { label: '校验失败', badge: 'badge-danger' },
};
const KEY_IMPORT_FILTER_ORDER = [
  'new',
  'update',
  'conflict',
  'unchanged',
  'invalidated',
  'invalid',
];
const KEY_IMPORT_FILE_ERROR_CODES = new Set([
  'invalid_file',
  'empty_file',
  'duplicate_subscription',
  'file_too_large',
  'too_many_rows',
]);

function formatFileSize(bytes) {
  const value = Number(bytes) || 0;
  if (value < 1024) return `${value} B`;
  if (value < 1024 * 1024) return `${(value / 1024).toFixed(1)} KB`;
  return `${(value / (1024 * 1024)).toFixed(1)} MB`;
}

function filenameFromContentDisposition(header) {
  if (!header) return '';
  const match = /filename="?([^";]+)"?/i.exec(header);
  return match ? match[1].trim() : '';
}

function saveBlob(blob, filename) {
  const url = URL.createObjectURL(blob);
  const link = document.createElement('a');
  link.href = url;
  link.download = filename;
  link.rel = 'noopener';
  link.hidden = true;
  document.body.append(link);
  link.click();
  link.remove();
  window.setTimeout(() => URL.revokeObjectURL(url), 30_000);
}

function keyImportPlan(preview, conflictPolicy) {
  const counts = preview.counts;
  const importable =
    counts.new + counts.update + (conflictPolicy === 'replace' ? counts.conflict : 0);
  const parts = [];
  if (counts.new) parts.push(`新增 ${formatNumber(counts.new)} 条`);
  if (counts.update) parts.push(`更新 ${formatNumber(counts.update)} 条`);
  if (conflictPolicy === 'replace' && counts.conflict) {
    parts.push(`替换 ${formatNumber(counts.conflict)} 个现有 Key`);
  }
  if (conflictPolicy === 'skip' && counts.conflict) {
    parts.push(`跳过 ${formatNumber(counts.conflict)} 条冲突`);
  }

  let note;
  if (importable > 0) {
    note = `将${parts.join('、')}。`;
  } else if (
    conflictPolicy === 'skip' &&
    counts.conflict > 0 &&
    counts.new + counts.update === 0
  ) {
    note = `没有可导入的内容：${formatNumber(counts.conflict)} 条冲突将跳过。选择“替换现有 Key”可导入这些冲突，或重新选择文件。`;
  } else {
    const reasons = [];
    if (counts.invalidated) reasons.push(`已作废 ${formatNumber(counts.invalidated)} 条`);
    if (counts.invalid) reasons.push(`校验失败 ${formatNumber(counts.invalid)} 条`);
    note = reasons.length
      ? `没有可导入的内容：${reasons.join('、')}不会导入。`
      : '没有可导入的内容。';
  }
  return { importable, note };
}

function expectedImportCounts(preview, conflictPolicy) {
  return {
    new: preview.counts.new,
    update: preview.counts.update,
    replaced: conflictPolicy === 'replace' ? preview.counts.conflict : 0,
    unchanged: preview.counts.unchanged,
    skipped_invalidated: preview.counts.invalidated,
    skipped_conflict: conflictPolicy === 'skip' ? preview.counts.conflict : 0,
    invalid: preview.counts.invalid,
  };
}

function sameImportCounts(left, right) {
  return Object.keys(right).every((name) => Number(left[name] || 0) === Number(right[name]));
}

function transferFileCard(file, format) {
  if (!file) return '';
  const meta = `${formatFileSize(file.size)}${format ? ` · ${format.toUpperCase()}` : ''}`;
  return `<div class="transfer-file">
    <span class="transfer-file-icon" aria-hidden="true"><svg class="icon"><use href="#i-file"></use></svg></span>
    <div class="transfer-file-copy">
      <strong>${esc(file.name)}</strong>
      <span>${esc(meta)}</span>
    </div>
  </div>`;
}

function openExportKeysModal() {
  const status = state.keys.status;
  const q = state.keys.q;
  const total = state.keys.total;
  const statusLabel = { active: '有效', invalidated: '已作废', all: '全部状态' }[status] || '有效';
  let format = 'csv';
  let busy = false;
  let closed = false;
  let controller = null;

  const body = `<div class="transfer-export">
    <div class="transfer-scope">
      <div class="transfer-scope-head">
        <div>
          <span class="transfer-scope-eyebrow">导出范围</span>
          <strong>当前筛选结果</strong>
        </div>
        <div class="transfer-scope-tags">
          <span class="pill badge-neutral">${esc(statusLabel)}</span>
          ${q ? `<span class="pill badge-neutral">搜索：${esc(q)}</span>` : ''}
          <span class="transfer-scope-count">共 ${formatNumber(total)} 条</span>
        </div>
      </div>
      <p class="modal-help">导出符合当前筛选的全部记录，不受列表分页限制。</p>
    </div>

    <fieldset class="mode-fieldset transfer-format">
      <legend>文件格式</legend>
      <div class="transfer-choices">
        <label class="mode-option">
          <input type="radio" name="key-export-format" value="csv" checked>
          <span class="mode-option-copy">
            <span class="mode-option-title"><strong>CSV</strong></span>
            <small>适合用表格软件查看和编辑。</small>
          </span>
        </label>
        <label class="mode-option">
          <input type="radio" name="key-export-format" value="json">
          <span class="mode-option-copy">
            <span class="mode-option-title"><strong>JSON</strong></span>
            <small>带版本信息的完整备份，可以再次导入。</small>
          </span>
        </label>
      </div>
    </fieldset>

    ${
      total > KEY_IMPORT_MAX_ROWS
        ? `<div class="notice notice-warning transfer-limit-notice" role="note">
            <svg class="icon" aria-hidden="true"><use href="#i-alert"></use></svg>
            <p><strong>导出文件将超过本页导入上限。</strong>匹配记录超过 ${formatNumber(KEY_IMPORT_MAX_ROWS)} 条，导出的文件可以用于外部备份，但无法通过本页重新导入。</p>
          </div>`
        : ''
    }
    <div class="notice notice-warning transfer-warning" role="note">
      <svg class="icon" aria-hidden="true"><use href="#i-alert"></use></svg>
      <p><strong>文件包含完整 API Key。</strong>任何拿到文件的人都可以使用这些 Key，请保存到安全位置。JSON 还会保留已作废记录、上报时间和替换关系。导出的文件超过 5 MB 或 ${formatNumber(KEY_IMPORT_MAX_ROWS)} 条记录时仍可保存，但不能通过本页导入。</p>
    </div>
    <p id="key-export-error" class="form-error" role="alert" hidden></p>
  </div>`;

  const footer = `<span class="transfer-footer-note" id="key-export-note" aria-live="polite"></span>
    <span class="transfer-footer-buttons">
      <button type="button" class="btn btn-ghost" id="key-export-cancel">取消</button>
      <button type="button" class="btn btn-primary" id="key-export-submit" ${total > 0 ? '' : 'disabled'}>导出 ${formatNumber(total)} 条</button>
    </span>`;

  openModal({
    title: '导出 API Key',
    body,
    footer,
    onClose: () => {
      closed = true;
      if (controller) controller.abort();
    },
  });

  const dialogEl = $('#modal');
  const errorEl = $('#key-export-error');
  const submit = $('#key-export-submit');
  const cancel = $('#key-export-cancel');
  const note = $('#key-export-note');

  function setError(message) {
    errorEl.textContent = message || '';
    errorEl.hidden = !message;
  }

  function resetSubmit() {
    submit.disabled = false;
    submit.classList.remove('is-busy');
    submit.textContent = `导出 ${formatNumber(total)} 条`;
    note.textContent = '';
    $('#modal-body').removeAttribute('aria-busy');
  }

  $$('#modal-body input[name="key-export-format"]').forEach((input) => {
    input.addEventListener('change', () => {
      if (input.checked) format = input.value;
    });
  });
  cancel.addEventListener('click', () => {
    closed = true;
    if (controller) controller.abort();
    closeModal();
  });
  submit.addEventListener('click', async () => {
    if (busy || closed || total <= 0) return;
    busy = true;
    controller = new AbortController();
    setError('');
    submit.disabled = true;
    submit.classList.add('is-busy');
    submit.textContent = '正在生成…';
    note.textContent = '正在生成文件…';
    $('#modal-body').setAttribute('aria-busy', 'true');

    try {
      const params = new URLSearchParams({ format, status });
      if (q) params.set('q', q);
      const response = await adminRawGet(`/keys/export?${params.toString()}`, {
        signal: controller.signal,
      });
      if (closed || !dialogEl.open) return;
      if (!response.ok) await parseApiResponse(response);
      const blob = await response.blob();
      if (closed || !dialogEl.open) return;
      const filename =
        filenameFromContentDisposition(response.headers.get('Content-Disposition')) ||
        `newapi-keyhub-keys.${format}`;
      saveBlob(blob, filename);
      closed = true;
      closeModal();
      toast(`已导出 ${formatNumber(total)} 条 Key。`);
    } catch (err) {
      if (closed || !dialogEl.open || isAbortError(err)) return;
      if (err instanceof ApiError && err.status === 401) return;
      busy = false;
      resetSubmit();
      setError(err.message || '导出失败，请重试。');
      submit.focus();
    } finally {
      if (!closed) {
        busy = false;
        controller = null;
      }
    }
  });
}

function openImportKeysModal() {
  let closed = false;
  let phase = 'choose';
  let file = null;
  let format = null;
  let fileContent = null;
  let preview = null;
  let fileError = '';
  let uploadError = '';
  let conflictPolicy = 'skip';
  let filter = 'all';
  let page = 0;
  let previewSeq = 0;
  let previewController = null;
  let compareLines = new Set();
  let applying = false;
  let locked = false;
  let result = null;
  let resultDiffers = false;
  let shouldRefresh = false;

  openModal({
    title: '导入 API Key',
    body: `<div class="transfer-modal" id="key-import-root">
      <p id="key-import-announcer" class="sr-only" role="status" aria-live="polite"></p>
      <p id="key-import-error" class="form-error transfer-inline-error" role="alert" hidden></p>
      <div id="key-import-content"></div>
      <input id="key-import-file" type="file" accept=".csv,.json,text/csv,application/json" hidden>
    </div>`,
    footer: '',
    wide: true,
    closeGuard: () => !locked,
    onClose: cleanup,
  });

  const root = $('#key-import-root');
  const content = $('#key-import-content');
  const actions = $('#modal-actions');
  const fileInput = $('#key-import-file');
  const inlineError = $('#key-import-error');
  const announcer = $('#key-import-announcer');
  const dialog = $('#modal');

  function cleanup() {
    closed = true;
    previewSeq += 1;
    if (previewController) previewController.abort();
    root.removeEventListener('click', onClick);
    root.removeEventListener('change', onChange);
    dialog.removeEventListener('dragover', onModalDragOver);
    dialog.removeEventListener('dragleave', onModalDragLeave);
    dialog.removeEventListener('drop', onModalDrop);
    actions.removeEventListener('click', onFooterClick);
    const closeButton = dialog.querySelector('[data-modal-close]');
    if (closeButton) closeButton.disabled = false;
    file = null;
    fileContent = null;
    preview = null;
    result = null;
    compareLines.clear();
    if (shouldRefresh) {
      shouldRefresh = false;
      refreshKeysAfterImport();
    }
  }

  function announce(message) {
    announcer.textContent = message;
  }

  function setInlineError(message) {
    inlineError.textContent = message || '';
    inlineError.hidden = !message;
  }

  function setFooter(html) {
    actions.innerHTML = html;
  }

  function focusStageHeading() {
    const heading = $('#key-import-stage-title', content);
    if (heading) heading.focus({ preventScroll: true });
  }

  function openFilePicker() {
    if (applying) return;
    fileInput.value = '';
    fileInput.click();
  }

  function resetDragHighlight() {
    $$('.transfer-dropzone.is-dragover', root).forEach((node) =>
      node.classList.remove('is-dragover'),
    );
  }

  function renderPhase({ focusHeading = false } = {}) {
    content.removeAttribute('aria-busy');
    content.inert = false;
    clearInlineForPhase();
    if (phase === 'choose') renderChoose();
    else if (phase === 'loading') renderLoading();
    else if (phase === 'file-error') renderFileError();
    else if (phase === 'upload-error') renderUploadError();
    else if (phase === 'preview') renderPreview({ freshFooter: true });
    else if (phase === 'result') renderResult();
    if (focusHeading) focusStageHeading();
  }

  function clearInlineForPhase() {
    if (phase === 'upload-error') {
      setInlineError(uploadError || '网络错误，无法校验文件。');
    } else {
      setInlineError('');
    }
  }

  function renderChoose() {
    content.innerHTML = `<section class="transfer-import">
      <h3 id="key-import-stage-title" class="transfer-stage-title" tabindex="-1">选择 Key 文件</h3>
      <div class="transfer-dropzone" data-transfer-dropzone>
        <svg class="icon" aria-hidden="true"><use href="#i-upload"></use></svg>
        <p><strong>拖放 CSV 或 JSON 文件到这里</strong></p>
        <p class="field-hint">单个文件不超过 5 MB、10,000 条记录。</p>
        <button type="button" class="btn btn-secondary" data-transfer-choose>选择文件</button>
      </div>
      <div class="transfer-help">
        <p>导入只写入 KeyHub 的 Key 记录，不会修改 NewAPI 渠道，也不会自动推送。</p>
        <ul>
          <li><strong>CSV</strong>：至少包含 <code>subscription</code>、<code>models</code>、<code>key</code> 三列；<code>models</code> 用逗号分隔，模型名中的逗号写成 <code>\\,</code>。没有模型的记录 Key 可将 <code>models</code> 留空，<code>status</code> 可省略。</li>
          <li><strong>JSON</strong>：使用本页导出的 JSON 备份文件。</li>
        </ul>
      </div>
    </section>`;
    setFooter(`<span class="transfer-footer-note"></span>
      <span class="transfer-footer-buttons">
        <button type="button" class="btn btn-ghost" data-transfer-action="cancel">取消</button>
      </span>`);
    announce('请选择要导入的文件。');
    const chooseButton = $('[data-transfer-choose]', content);
    if (chooseButton) chooseButton.focus({ preventScroll: true });
  }

  function renderLoading() {
    content.setAttribute('aria-busy', 'true');
    content.innerHTML = `<section class="transfer-import">
      <h3 id="key-import-stage-title" class="transfer-stage-title" tabindex="-1">正在校验文件</h3>
      ${transferFileCard(file, format)}
      <div class="transfer-loading" role="status">
        <span class="spinner" aria-hidden="true"></span>
        <span>正在读取并校验文件内容，请稍候…</span>
      </div>
    </section>`;
    setFooter(`<span class="transfer-footer-note">校验期间不会写入任何记录。</span>
      <span class="transfer-footer-buttons">
        <button type="button" class="btn btn-ghost" data-transfer-action="cancel">取消</button>
      </span>`);
  }

  function renderFileError() {
    content.innerHTML = `<section class="transfer-import">
      <h3 id="key-import-stage-title" class="transfer-stage-title" tabindex="-1">无法导入此文件</h3>
      ${transferFileCard(file, format)}
      <div class="notice notice-warning transfer-error-notice" role="alert">
        <svg class="icon" aria-hidden="true"><use href="#i-alert"></use></svg>
        <div class="notice-lines"><strong>文件未通过检查</strong><span>${esc(fileError)}</span></div>
      </div>
    </section>`;
    setFooter(`<span class="transfer-footer-note">请调整文件后重新选择。</span>
      <span class="transfer-footer-buttons">
        <button type="button" class="btn btn-primary" data-transfer-action="reselect">重新选择</button>
      </span>`);
    announce(`无法导入此文件：${fileError}`);
  }

  function renderUploadError() {
    content.innerHTML = `<section class="transfer-import">
      <h3 id="key-import-stage-title" class="transfer-stage-title" tabindex="-1">无法校验文件</h3>
      ${transferFileCard(file, format)}
      <p class="field-hint">文件没有写入。可以重试校验，或重新选择文件。</p>
    </section>`;
    setFooter(`<span class="transfer-footer-note">连接恢复后可重试。</span>
      <span class="transfer-footer-buttons">
        <button type="button" class="btn btn-ghost" data-transfer-action="reselect">重新选择</button>
        <button type="button" class="btn btn-ghost" data-transfer-action="cancel">取消</button>
        <button type="button" class="btn btn-primary" data-transfer-action="retry">重试校验</button>
      </span>`);
    announce('无法校验文件，请重试。');
  }

  function resetPreviewState() {
    preview = null;
    uploadError = '';
    fileError = '';
    conflictPolicy = 'skip';
    filter = 'all';
    page = 0;
    compareLines.clear();
    result = null;
    resultDiffers = false;
  }

  async function handleFile(selected) {
    if (applying) return;
    previewController?.abort();
    previewSeq += 1;
    const seq = previewSeq;
    const controller = new AbortController();
    previewController = controller;
    resetPreviewState();
    file = selected;
    format = null;
    fileContent = null;
    setInlineError('');

    const name = selected.name.toLowerCase();
    if (name.endsWith('.csv')) format = 'csv';
    else if (name.endsWith('.json')) format = 'json';
    else {
      phase = 'file-error';
      fileError = '仅支持 .csv 或 .json 文件。';
      renderPhase({ focusHeading: true });
      return;
    }
    if (selected.size > KEY_IMPORT_MAX_BYTES) {
      phase = 'file-error';
      fileError = '文件超过 5 MB 限制，请拆分后导入。';
      renderPhase({ focusHeading: true });
      return;
    }

    phase = 'loading';
    renderPhase({ focusHeading: true });
    announce('正在读取并校验文件。');
    let text;
    try {
      text = await selected.text();
    } catch {
      if (seq !== previewSeq || closed || !dialog.open) return;
      phase = 'file-error';
      fileError = '无法读取文件，请重新选择。';
      renderPhase({ focusHeading: true });
      return;
    }
    if (seq !== previewSeq || closed || !dialog.open) return;
    fileContent = text;
    await requestPreview(seq, controller);
  }

  async function requestPreview(seq, controller) {
    try {
      const data = await adminApi('/keys/import/preview', {
        method: 'POST',
        body: { format, content: fileContent },
        signal: controller.signal,
      });
      if (seq !== previewSeq || closed || !dialog.open) return;
      preview = data;
      conflictPolicy = 'skip';
      filter = 'all';
      page = 0;
      compareLines.clear();
      phase = 'preview';
      renderPhase({ focusHeading: true });
      announce(
        `预览完成，共 ${formatNumber(data.total_rows)} 条记录，可导入 ${formatNumber(
          data.counts.new + data.counts.update + data.counts.conflict,
        )} 行，其中 ${formatNumber(data.counts.conflict)} 条冲突。`,
      );
    } catch (err) {
      if (seq !== previewSeq || closed || !dialog.open || isAbortError(err)) return;
      if (err instanceof ApiError && err.status === 401) return;
      if (err instanceof ApiError && KEY_IMPORT_FILE_ERROR_CODES.has(err.code)) {
        fileContent = null;
        preview = null;
        phase = 'file-error';
        fileError = err.message || '文件格式不受支持。';
        renderPhase({ focusHeading: true });
      } else {
        uploadError = err.message || '网络错误，无法校验文件。';
        phase = 'upload-error';
        renderPhase({ focusHeading: true });
      }
    }
  }

  function retryPreview() {
    if (applying || !fileContent || !format) return;
    previewController?.abort();
    previewSeq += 1;
    const seq = previewSeq;
    const controller = new AbortController();
    previewController = controller;
    uploadError = '';
    setInlineError('');
    phase = 'loading';
    renderPhase({ focusHeading: true });
    announce('正在重新校验文件。');
    requestPreview(seq, controller);
  }

  function beginReselect() {
    if (applying) return;
    previewController?.abort();
    previewSeq += 1;
    previewController = null;
    file = null;
    format = null;
    fileContent = null;
    resetPreviewState();
    setInlineError('');
    phase = 'choose';
    renderPhase({ focusHeading: false });
    openFilePicker();
  }

  function previewRowHtml(row) {
    const meta = KEY_IMPORT_RESULT_META[row.category] || KEY_IMPORT_RESULT_META.invalid;
    const isOpen = row.category === 'conflict' && compareLines.has(row.line);
    const reason =
      row.category === 'invalid' && row.reason
        ? `<p class="transfer-row-reason">${esc(row.reason)}</p>`
        : '';
    const compareButton =
      row.category === 'conflict'
        ? `<button type="button" class="transfer-compare-button" data-compare-line="${row.line}" aria-expanded="${isOpen}" aria-controls="transfer-compare-${row.line}">${isOpen ? '收起' : '对比'}</button>`
        : '';
    const compareRow = isOpen
      ? `<tr class="transfer-compare-row" id="transfer-compare-${row.line}">
          <td colspan="5">
            <div class="transfer-compare-grid">
              <div class="transfer-compare-item">
                <span class="transfer-compare-label">现有有效 Key</span>
                <code>${esc(row.current_key_hint || '—')}</code>
                ${modelChips(row.current_models || [], '—')}
              </div>
              <div class="transfer-compare-item">
                <span class="transfer-compare-label">文件中的 Key</span>
                <code>${esc(row.key_hint || '—')}</code>
                ${modelChips(row.models || [], '—')}
              </div>
            </div>
          </td>
        </tr>`
      : '';
    return `<tr>
      <td data-label="记录" class="transfer-line">#${row.line}</td>
      <td data-label="订阅">
        <div class="transfer-sub-cell">${esc(row.subscription || '—')}${reason}</div>
      </td>
      <td data-label="模型">${modelChips(row.models || [], '—')}</td>
      <td data-label="Key"><span class="mono">${esc(row.key_hint || '—')}</span></td>
      <td data-label="结果">
        <div class="transfer-result-cell">
          <span class="badge ${meta.badge}">${meta.label}</span>
          ${compareButton}
        </div>
      </td>
    </tr>${compareRow}`;
  }

  function renderPreviewContent({ preserveScroll = false, focusSelector = null } = {}) {
    if (!preview) return;
    const counts = preview.counts;
    const options = [['all', '全部', preview.total_rows]];
    KEY_IMPORT_FILTER_ORDER.forEach((category) => {
      if (counts[category] > 0) {
        options.push([category, KEY_IMPORT_RESULT_META[category].label, counts[category]]);
      }
    });
    const filtered =
      filter === 'all'
        ? preview.rows
        : preview.rows.filter((row) => row.category === filter);
    const pages = Math.max(1, Math.ceil(filtered.length / KEY_IMPORT_ROW_PAGE_SIZE));
    page = Math.min(Math.max(0, page), pages - 1);
    const start = page * KEY_IMPORT_ROW_PAGE_SIZE;
    const pageRows = filtered.slice(start, start + KEY_IMPORT_ROW_PAGE_SIZE);
    const rowsHtml = pageRows.length
      ? pageRows.map(previewRowHtml).join('')
      : `<tr><td colspan="5" class="transfer-table-empty">没有符合此筛选的记录。</td></tr>`;

    const policyHtml =
      counts.conflict > 0
        ? `<fieldset class="mode-fieldset transfer-policy">
            <legend>存在 ${formatNumber(counts.conflict)} 个冲突</legend>
            <p class="field-hint">这些订阅已有有效 Key，且与文件中的 Key 不同。</p>
            <div class="mode-options">
              <label class="mode-option">
                <input type="radio" name="key-import-policy" value="skip" data-transfer-policy ${conflictPolicy === 'skip' ? 'checked' : ''}>
                <span class="mode-option-copy">
                  <span class="mode-option-title"><strong>跳过冲突</strong>（保留现有 Key）</span>
                  <small>现有有效 Key 保持不变，冲突行不导入。</small>
                </span>
              </label>
              <label class="mode-option">
                <input type="radio" name="key-import-policy" value="replace" data-transfer-policy ${conflictPolicy === 'replace' ? 'checked' : ''}>
                <span class="mode-option-copy">
                  <span class="mode-option-title"><strong>替换现有 Key</strong></span>
                  <small>文件中的 Key 生效，${formatNumber(counts.conflict)} 个现有 Key 作废但保留记录，与正常上报替换一致。</small>
                </span>
              </label>
            </div>
          </fieldset>`
        : '';

    const filterLabel =
      filter === 'all' ? '全部' : (KEY_IMPORT_RESULT_META[filter] || {}).label || '筛选';
    const range = filtered.length
      ? `，当前第 ${formatNumber(start + 1)}–${formatNumber(start + pageRows.length)} 条`
      : '';
    const html = `<section class="transfer-preview" aria-label="导入预览">
      <h3 id="key-import-stage-title" class="transfer-stage-title" tabindex="-1">预览导入内容</h3>
      <p class="field-hint transfer-lead">确认每行的处理结果；Key 只显示掩码。</p>
      ${transferFileCard(file, format)}
      <div class="transfer-counts" role="group" aria-label="按结果筛选">
        ${options
          .map(
            ([key, label, count]) => `<button type="button" class="transfer-count" data-transfer-filter="${key}" aria-pressed="${filter === key}"><strong>${formatNumber(count)}</strong> ${esc(label)}</button>`,
          )
          .join('')}
      </div>
      <div class="transfer-table-wrap">
        <table class="transfer-table">
          <caption class="sr-only">导入记录预览</caption>
          <thead><tr><th scope="col">记录</th><th scope="col">订阅</th><th scope="col">模型</th><th scope="col">Key</th><th scope="col">结果</th></tr></thead>
          <tbody>${rowsHtml}</tbody>
        </table>
      </div>
      <div class="transfer-pager" tabindex="-1">
        <span>${esc(filterLabel)}：共 ${formatNumber(filtered.length)} 条记录${range}</span>
        <div class="transfer-pager-controls">
          <button type="button" class="btn btn-icon btn-ghost btn-sm" data-transfer-page="prev" aria-label="上一页" ${page <= 0 ? 'disabled' : ''}><svg class="icon" aria-hidden="true"><use href="#i-chevron-left"></use></svg></button>
          <span>第 ${formatNumber(page + 1)} / ${formatNumber(pages)} 页</span>
          <button type="button" class="btn btn-icon btn-ghost btn-sm" data-transfer-page="next" aria-label="下一页" ${page >= pages - 1 ? 'disabled' : ''}><svg class="icon" aria-hidden="true"><use href="#i-chevron-right"></use></svg></button>
        </div>
      </div>
      ${policyHtml}
    </section>`;

    const bodyEl = $('#modal-body');
    const scrollTop = preserveScroll ? bodyEl.scrollTop : 0;
    content.innerHTML = html;
    if (preserveScroll) bodyEl.scrollTop = scrollTop;
    else bodyEl.scrollTop = 0;
    if (focusSelector) {
      const target = content.querySelector(focusSelector);
      if (target) target.focus({ preventScroll: true });
    }
  }

  function renderPreviewFooter() {
    setFooter(`<span class="transfer-footer-note" id="key-import-note" aria-live="polite"></span>
      <span class="transfer-footer-buttons">
        <button type="button" class="btn btn-ghost" data-transfer-action="reselect">重新选择</button>
        <button type="button" class="btn btn-ghost" data-transfer-action="cancel">取消</button>
        <button type="button" class="btn btn-primary" id="key-import-submit">导入</button>
      </span>`);
    updatePreviewFooter();
  }

  function updatePreviewFooter() {
    if (!preview || applying) return;
    const note = $('#key-import-note');
    const submit = $('#key-import-submit');
    if (!note || !submit) return;
    const plan = keyImportPlan(preview, conflictPolicy);
    note.textContent = plan.note;
    submit.dataset.importable = String(plan.importable);
    submit.textContent =
      plan.importable > 0 ? `导入 ${formatNumber(plan.importable)} 条` : '没有可导入的记录';
    submit.disabled = plan.importable === 0;
  }

  function renderPreview({ focusHeading = false, freshFooter = false } = {}) {
    renderPreviewContent();
    if (freshFooter) renderPreviewFooter();
    if (focusHeading) focusStageHeading();
  }

  function setApplyingUi(active) {
    content.inert = active;
    content.classList.toggle('is-locked', active);
    if (active) content.setAttribute('aria-busy', 'true');
    else content.removeAttribute('aria-busy');
    actions.querySelectorAll('button').forEach((button) => {
      button.disabled = active;
    });
    const closeButton = dialog.querySelector('[data-modal-close]');
    if (closeButton) closeButton.disabled = active;
    const submit = $('#key-import-submit');
    const note = $('#key-import-note');
    if (active) {
      if (submit) {
        submit.classList.add('is-busy');
        submit.textContent = '正在导入…';
      }
      if (note) {
        const plan = preview ? keyImportPlan(preview, conflictPolicy) : { importable: 0 };
        note.textContent = `正在写入 ${formatNumber(plan.importable)} 条记录…`;
      }
    } else if (submit) {
      submit.classList.remove('is-busy');
      updatePreviewFooter();
    }
  }

  async function applyImport() {
    if (applying || closed || !preview || !fileContent || !format) return;
    const plan = keyImportPlan(preview, conflictPolicy);
    if (plan.importable <= 0) return;
    const applyingPolicy = conflictPolicy;
    const expected = expectedImportCounts(preview, applyingPolicy);
    const previewRows = preview.total_rows;
    applying = true;
    locked = true;
    setInlineError('');
    setApplyingUi(true);
    announce(`正在导入 ${formatNumber(plan.importable)} 条记录。`);

    try {
      const data = await adminApi('/keys/import', {
        method: 'POST',
        body: { format, content: fileContent, conflict: applyingPolicy },
      });
      if (closed || !dialog.open) return;
      applying = false;
      locked = false;
      resultDiffers =
        data.total_rows !== previewRows || !sameImportCounts(data.counts, expected);
      setApplyingUi(false);
      result = data;
      shouldRefresh = true;
      fileContent = null;
      phase = 'result';
      $('#modal-title').textContent = '导入结果';
      renderPhase({ focusHeading: true });
      const imported = data.counts.new + data.counts.update + data.counts.replaced;
      const skipped = data.counts.skipped_conflict + data.counts.skipped_invalidated;
      announce(
        `导入完成：写入 ${formatNumber(imported)} 条，跳过 ${formatNumber(skipped)} 条，失败 ${formatNumber(data.counts.invalid)} 条。`,
      );
    } catch (err) {
      if (closed || !dialog.open) return;
      if (err instanceof ApiError && err.status === 401) {
        applying = false;
        locked = false;
        return;
      }
      applying = false;
      locked = false;
      shouldRefresh = true;
      setApplyingUi(false);
      if (isAbortError(err)) return;
      const message =
        err instanceof ApiError && err.code === 'network_error'
          ? '导入未完成或无法确认结果：网络连接失败。可以重试，已经写入的相同 Key 不会重复创建。'
          : `导入未完成：${err.message || '服务端未能完成导入。'} 请重试。`;
      setInlineError(message);
      const bodyEl = $('#modal-body');
      bodyEl.scrollTop = 0;
      const submit = $('#key-import-submit');
      if (submit) {
        submit.textContent = `重试导入 ${formatNumber(keyImportPlan(preview, conflictPolicy).importable)} 条`;
        submit.focus({ preventScroll: true });
      }
      announce('导入未完成，请重试。');
    }
  }

  function renderResult() {
    if (!result) return;
    const counts = result.counts;
    const imported = counts.new + counts.update + counts.replaced;
    const skipped = counts.skipped_conflict + counts.skipped_invalidated;
    const failures = Array.isArray(result.failures) ? result.failures : [];
    const failureItems = failures
      .slice(0, 50)
      .map(
        (row) => `<li class="transfer-failure">
          <div><strong>第 ${row.line} 条记录</strong><span class="mono">${esc(row.subscription || '未识别订阅')}</span></div>
          <p>${esc(row.reason)}</p>
        </li>`,
      )
      .join('');
    const failureSection = failures.length
      ? `<section class="transfer-failures" aria-labelledby="transfer-failed-title">
          <h4 id="transfer-failed-title">未导入的记录（${formatNumber(counts.invalid)}）</h4>
          <ul>${failureItems}</ul>
          ${failures.length > 50 ? `<p class="field-hint">另有 ${formatNumber(failures.length - 50)} 条记录未显示。</p>` : ''}
        </section>`
      : '';
    const skipDetailParts = [];
    if (counts.skipped_conflict) skipDetailParts.push(`冲突 ${formatNumber(counts.skipped_conflict)}`);
    if (counts.skipped_invalidated) {
      skipDetailParts.push(`已作废 ${formatNumber(counts.skipped_invalidated)}`);
    }
    const skipDetail = skipDetailParts.length
      ? `<small>${skipDetailParts.join(' · ')}</small>`
      : '';
    const stat = (label, value, extra = '') => `<div class="transfer-result-stat">
        <span>${label}</span>
        <strong>${formatNumber(value)}</strong>
        ${extra}
      </div>`;
    const diffNotice = resultDiffers
      ? `<div class="notice notice-warning transfer-result-notice" role="status">
          <svg class="icon" aria-hidden="true"><use href="#i-alert"></use></svg>
          <p><strong>数据在预览后发生了变化。</strong>以下数字已按导入时的数据重新计算。</p>
        </div>`
      : '';

    content.innerHTML = `<section class="transfer-result">
      <h3 id="key-import-stage-title" class="transfer-stage-title" tabindex="-1">导入结果</h3>
      <div class="transfer-result-hero ${imported ? '' : 'is-neutral'}">
        <svg class="icon" aria-hidden="true"><use href="#${imported ? 'i-check' : 'i-info'}"></use></svg>
        <div>
          <strong>${imported ? `已写入 ${formatNumber(imported)} 条 Key` : '没有写入任何更改'}</strong>
          <p>${imported ? '关闭本窗口后会刷新当前列表。' : '文件中的记录无需更改，或已全部跳过。'}</p>
        </div>
      </div>
      ${diffNotice}
      <div class="transfer-result-grid" role="group" aria-label="导入结果统计">
        ${stat('新增', counts.new)}
        ${stat('模型更新', counts.update)}
        ${stat('替换', counts.replaced)}
        ${stat('无变化', counts.unchanged)}
        ${stat('跳过', skipped, skipDetail)}
        ${stat('失败', counts.invalid)}
      </div>
      ${failureSection}
      <p class="field-hint">导入不会自动推送渠道。</p>
    </section>`;
    setFooter(`<span class="transfer-footer-note">可关闭窗口查看列表。</span>
      <span class="transfer-footer-buttons">
        <button type="button" class="btn btn-primary" data-transfer-action="done">完成</button>
      </span>`);
    $('#modal-body').scrollTop = 0;
  }

  function onFooterClick(event) {
    const button = event.target.closest('button');
    if (!button || button.disabled) return;
    const action = button.dataset.transferAction;
    if (action === 'cancel' || action === 'done') {
      closeModal();
      return;
    }
    if (action === 'reselect') {
      beginReselect();
      return;
    }
    if (action === 'retry') {
      retryPreview();
      return;
    }
    if (button.id === 'key-import-submit') applyImport();
  }

  function onClick(event) {
    if (applying) return;
    const target = event.target instanceof Element ? event.target : null;
    if (!target) return;
    if (phase === 'choose' && target.closest('[data-transfer-choose], .transfer-dropzone')) {
      openFilePicker();
      return;
    }
    const filterButton = target.closest('[data-transfer-filter]');
    if (filterButton && phase === 'preview') {
      filter = filterButton.dataset.transferFilter;
      page = 0;
      renderPreviewContent({
        preserveScroll: true,
        focusSelector: `[data-transfer-filter="${filter}"]`,
      });
      announce(`已筛选${filter === 'all' ? '全部' : KEY_IMPORT_RESULT_META[filter].label}记录。`);
      return;
    }
    const pageButton = target.closest('[data-transfer-page]');
    if (pageButton && phase === 'preview' && !pageButton.disabled) {
      const direction = pageButton.dataset.transferPage;
      page = direction === 'prev' ? Math.max(0, page - 1) : page + 1;
      renderPreviewContent({ preserveScroll: true });
      const requested = content.querySelector(`[data-transfer-page="${direction}"]`);
      const enabled = content.querySelector('[data-transfer-page]:not(:disabled)');
      const fallback = content.querySelector('.transfer-pager');
      const focusTarget = requested && !requested.disabled ? requested : enabled || fallback;
      if (focusTarget) focusTarget.focus({ preventScroll: true });
      return;
    }
    const compareButton = target.closest('[data-compare-line]');
    if (compareButton && phase === 'preview') {
      const line = Number(compareButton.dataset.compareLine);
      if (!Number.isFinite(line)) return;
      if (compareLines.has(line)) compareLines.delete(line);
      else compareLines.add(line);
      renderPreviewContent({
        preserveScroll: true,
        focusSelector: `[data-compare-line="${line}"]`,
      });
    }
  }

  function onChange(event) {
    const input = event.target;
    if (!(input instanceof HTMLInputElement)) return;
    if (input.id === 'key-import-file') {
      const selected = input.files && input.files[0];
      input.value = '';
      if (selected) handleFile(selected);
      return;
    }
    if (input.matches('input[data-transfer-policy]') && phase === 'preview' && !applying) {
      conflictPolicy = input.value === 'replace' ? 'replace' : 'skip';
      updatePreviewFooter();
      announce(
        conflictPolicy === 'replace'
          ? '将替换冲突的现有 Key。'
          : '将跳过冲突并保留现有 Key。',
      );
    }
  }

  function onModalDragOver(event) {
    if (closed) return;
    if (event.target instanceof Element && event.target.closest('#modal')) {
      event.preventDefault();
      const dropzone = phase === 'choose' ? event.target.closest('.transfer-dropzone') : null;
      if (event.dataTransfer) event.dataTransfer.dropEffect = dropzone ? 'copy' : 'none';
      $$('.transfer-dropzone', root).forEach((node) => {
        node.classList.toggle('is-dragover', node === dropzone);
      });
    }
  }

  function onModalDragLeave(event) {
    const dropzone = event.target instanceof Element ? event.target.closest('.transfer-dropzone') : null;
    if (dropzone && event.relatedTarget instanceof Node && dropzone.contains(event.relatedTarget)) {
      return;
    }
    resetDragHighlight();
  }

  function onModalDrop(event) {
    if (closed) return;
    event.preventDefault();
    const dropzone =
      event.target instanceof Element ? event.target.closest('.transfer-dropzone') : null;
    resetDragHighlight();
    if (phase !== 'choose' || !dropzone) return;
    const dropped = event.dataTransfer && event.dataTransfer.files && event.dataTransfer.files[0];
    if (dropped) handleFile(dropped);
  }

  root.addEventListener('click', onClick);
  root.addEventListener('change', onChange);
  actions.addEventListener('click', onFooterClick);
  dialog.addEventListener('dragover', onModalDragOver);
  dialog.addEventListener('dragleave', onModalDragLeave);
  dialog.addEventListener('drop', onModalDrop);
  renderPhase();
}

async function refreshKeysAfterImport() {
  if (state.view !== 'keys') return;
  try {
    await loadKeys(state.viewSeq, true);
    const pages = Math.max(1, Math.ceil(state.keys.total / state.keys.limit));
    const lastOffset = (pages - 1) * state.keys.limit;
    if (state.keys.offset > lastOffset) {
      state.keys.offset = lastOffset;
      await loadKeys(state.viewSeq, true);
    }
  } catch (err) {
    if (!(err instanceof ApiError && err.status === 401)) {
      toast(err.message || '刷新列表失败。', 'error');
    }
  } finally {
    loadStatsQuietly();
    loadAuthorizations().catch(() => {});
  }
}

/* ---------- Rules ---------- */

async function loadRules(seq = state.viewSeq, refresh = false) {
  if (!refresh) setTablePlaceholder('#rules-tbody', 7);
  const [rulesResult] = await Promise.allSettled([
    adminApi('/rules'),
    loadAuthorizations(seq, refresh),
  ]);
  if (seq !== state.viewSeq || state.view !== 'rules') return;

  if (rulesResult.status === 'rejected') throw rulesResult.reason;
  state.rules = rulesResult.value.items;
  renderRules();
}

function renderRules() {
  clearTableBusy('#rules-tbody');
  const body = $('#rules-tbody');
  const empty = $('#rules-empty');
  const scrolling = body.closest('.table-scroll');
  const rules = state.rules;
  const enabled = rules.filter((rule) => rule.enabled).length;
  $('#rules-count-label').textContent = `共 ${formatNumber(rules.length)} 条规则，${formatNumber(enabled)} 条启用。`;

  if (!rules.length) {
    body.innerHTML = '';
    scrolling.hidden = true;
    empty.hidden = false;
    return;
  }
  scrolling.hidden = false;
  empty.hidden = true;

  body.innerHTML = rules
    .map((rule) => {
      const ledger = state.channelAuthLoaded
        ? channelLedgerText(state.channelAuth.get(rule.channel_id), true)
        : '';
      return `<tr>
        <td><div class="row-primary"><div class="rule-mapping">${ruleChip(rule.subscription)}<span class="rule-mapping-arrow" aria-hidden="true">→</span>${ruleChip(rule.model)}</div><small>规则 #${rule.id}</small></div></td>
        <td><div class="row-primary"><span class="nowrap">${channelLabel(rule.channel_id)}</span>${ledger ? `<small>${esc(ledger)}</small>` : ''}</div></td>
        <td>${keyModeChip(rule.key_mode)}</td>
        <td>${ruleAuthStatus(rule.channel_id)}</td>
        <td>
          <button type="button" class="switch ${rule.enabled ? 'is-on' : ''}" role="switch" aria-checked="${rule.enabled}" data-action="toggle" data-id="${rule.id}" aria-label="${rule.enabled ? '停用规则' : '启用规则'}">
            <span class="switch-thumb" aria-hidden="true"></span>
          </button>
        </td>
        <td class="nowrap">${esc(formatDateTime(rule.updated_at_ms))}</td>
        <td class="cell-actions">
          <span class="row-actions">
            <button type="button" class="btn btn-icon btn-ghost btn-sm" data-action="edit" data-id="${rule.id}" aria-label="编辑规则" title="编辑规则">
              <svg class="icon" aria-hidden="true"><use href="#i-edit"></use></svg>
            </button>
            <button type="button" class="btn btn-icon btn-ghost btn-sm btn-danger-ghost" data-action="delete" data-id="${rule.id}" aria-label="删除规则" title="删除规则">
              <svg class="icon" aria-hidden="true"><use href="#i-trash"></use></svg>
            </button>
          </span>
        </td>
      </tr>`;
    })
    .join('');
}

// Keep these limits in sync with MAX_MODELS and MAX_MODEL_LEN in validation.rs.
const MODEL_MAX_COUNT = 32;
const MODEL_MAX_LEN = 256;

function splitChipLines(text) {
  return String(text)
    .split(/\r\n|\r|\n/)
    .map((part) => part.trim())
    .filter(Boolean);
}

function bindChipInput({
  box,
  list,
  input,
  errorEl,
  values = [],
  maxItems = MODEL_MAX_COUNT,
  maxLen = MODEL_MAX_LEN,
  validate = null,
  maxItemsMessage = `最多添加 ${maxItems} 项。`,
  maxLenMessage = `每项不能超过 ${maxLen} 个字符。`,
  controlMessage = '内容不能包含控制字符。',
  removeLabel = (value) => `移除 ${value}`,
  removeTitle = '',
  onChange = null,
  onInput = null,
}) {
  let items = [];
  const normalize = (next) => {
    const result = [];
    next.forEach((value) => {
      const text = String(value).trim();
      if (text && !result.includes(text)) result.push(text);
    });
    return result;
  };
  items = normalize(values);

  function messageText(message, value) {
    return typeof message === 'function' ? message(value) : message;
  }

  function setError(message) {
    if (!errorEl) return;
    errorEl.textContent = message || '';
    errorEl.hidden = !message;
    box.classList.toggle('is-invalid', Boolean(message));
    if (message) input.setAttribute('aria-invalid', 'true');
    else input.removeAttribute('aria-invalid');
  }

  function clearError() {
    setError('');
  }

  function render() {
    list.replaceChildren();
    items.forEach((value, index) => {
      const chip = document.createElement('span');
      chip.className = 'chip';
      chip.setAttribute('role', 'listitem');
      const label = document.createElement('span');
      label.className = 'chip-label';
      label.textContent = value;
      const remove = document.createElement('button');
      remove.type = 'button';
      remove.className = 'chip-remove';
      remove.dataset.index = String(index);
      const removeText = removeLabel(value);
      const title = removeTitle || removeText;
      remove.setAttribute('aria-label', removeText);
      remove.setAttribute('title', title);
      remove.textContent = '×';
      chip.append(label, remove);
      list.append(chip);
    });
    if (onChange) onChange([...items]);
  }

  function commitText(raw) {
    if (!raw || !raw.trim()) {
      clearError();
      return true;
    }
    const parts = splitChipLines(raw);
    if (!parts.length) {
      clearError();
      return true;
    }
    const additions = [];
    let message = '';
    for (let index = 0; index < parts.length; index += 1) {
      const value = parts[index];
      let problem = '';
      if ([...value].length > maxLen) problem = messageText(maxLenMessage, value);
      else if (/\p{Cc}/u.test(value)) {
        problem = messageText(controlMessage, value);
      } else if (validate) {
        problem = validate(value) || '';
      }
      if (problem) {
        message = parts.length > 1 ? `第 ${index + 1} 行：${problem}` : problem;
        break;
      }
      if (items.includes(value) || additions.includes(value)) continue;
      if (items.length + additions.length >= maxItems) {
        const limit = messageText(maxItemsMessage, value);
        message = parts.length > 1 ? `第 ${index + 1} 行：${limit}` : limit;
        break;
      }
      additions.push(value);
    }
    if (message) {
      setError(message);
      return false;
    }
    items.push(...additions);
    input.value = '';
    clearError();
    render();
    return true;
  }

  function commit() {
    return commitText(input.value);
  }

  list.addEventListener('mousedown', (event) => {
    if (event.target.closest('button[data-index]')) event.preventDefault();
  });
  list.addEventListener('click', (event) => {
    const button = event.target.closest('button[data-index]');
    if (!button) return;
    const index = Number(button.dataset.index);
    if (!Number.isInteger(index)) return;
    items.splice(index, 1);
    clearError();
    render();
    input.focus();
  });
  box.addEventListener('click', (event) => {
    if (event.target === box || event.target === list) input.focus();
  });
  input.addEventListener('keydown', (event) => {
    if (event.isComposing || event.keyCode === 229) return;
    if (event.key === 'Enter') {
      event.preventDefault();
      commit();
    } else if (event.key === 'Backspace' && !input.value && items.length) {
      event.preventDefault();
      items.pop();
      clearError();
      render();
    }
  });
  input.addEventListener('blur', (event) => {
    const next = event.relatedTarget;
    if (next && next.nodeType === 1 && box.contains(next)) return;
    commit();
  });
  input.addEventListener('input', () => {
    if (!input.value.trim()) clearError();
    if (onInput) onInput([...items]);
  });
  input.addEventListener('paste', (event) => {
    const text = event.clipboardData ? event.clipboardData.getData('text') : '';
    if (!text || !/[\r\n]/.test(text)) return;
    event.preventDefault();
    const start =
      typeof input.selectionStart === 'number' ? input.selectionStart : input.value.length;
    const end = typeof input.selectionEnd === 'number' ? input.selectionEnd : input.value.length;
    const merged = input.value.slice(0, start) + text + input.value.slice(end);
    if (!commitText(merged)) input.value = merged;
  });

  render();
  return {
    values: () => [...items],
    setValues(next = []) {
      items = normalize(next);
      input.value = '';
      clearError();
      render();
    },
    commit,
    setError,
    clearError,
    focus: () => input.focus(),
  };
}

function ruleChip(value) {
  if (value === '*') {
    return '<span class="badge badge-info">任意 *</span>';
  }
  return `<span class="mono">${esc(value)}</span>`;
}

function channelLabel(channelId) {
  const name = channelDisplayName(channelId);
  return `<strong>#${channelId}${name ? ` · ${esc(name)}` : ''}</strong>`;
}

function ruleAuthStatus(channelId) {
  let label = '状态未知';
  let chip = 'auth-status-unknown';
  if (state.channelAuthLoaded) {
    const item = state.channelAuth.get(channelId);
    if (item) {
      const meta = AUTH_STATES[item.state];
      if (meta) {
        label = meta.label;
        chip = meta.chip;
      }
    }
  }
  return `<button type="button" class="auth-status ${chip} auth-status-button" data-action="auth" data-channel-id="${channelId}" title="打开渠道授权" aria-label="渠道 #${channelId}：${escAttr(label)}，打开渠道授权">${esc(label)}</button>`;
}

function handleRulesTableClick(event) {
  const authButton = event.target.closest('button[data-action="auth"]');
  if (authButton) {
    const channelId = Number(authButton.dataset.channelId);
    if (Number.isFinite(channelId) && channelId > 0) openChannelAuth(channelId);
    return;
  }
  const button = event.target.closest('button[data-action]');
  if (!button) return;
  const id = Number(button.dataset.id);
  const rule = state.rules.find((item) => item.id === id);
  if (!rule) return;
  const action = button.dataset.action;

  if (action === 'edit') {
    openRuleModal(rule);
    return;
  }
  if (action === 'delete') {
    confirmAction({
      title: '删除这条规则？',
      message: `删除后，匹配 <strong>${esc(rule.subscription)}</strong> / <strong>${esc(rule.model)}</strong> 的 Key 不再进入渠道 <strong>#${rule.channel_id}</strong>。远端已有 Key 不会自动清除。`,
      confirmLabel: '删除规则',
      danger: true,
    }).then(async (confirmed) => {
      if (!confirmed) return;
      try {
        await adminApi(`/rules/${id}`, { method: 'DELETE' });
        toast('规则已删除。');
        await loadRules(state.viewSeq, true);
        loadStatsQuietly();
      } catch (err) {
        toast(err.message, 'error');
      }
    });
    return;
  }
  if (action === 'toggle') {
    const next = !rule.enabled;
    button.disabled = true;
    // Flip the switch now. Update the row after the request and re-render
    // without loading the table again: the loading placeholder collapses the
    // column widths and makes the list flicker.
    setRuleSwitchState(button, next);
    adminApi(`/rules/${id}`, {
      method: 'PUT',
      body: {
        subscription: rule.subscription,
        model: rule.model,
        channel_id: rule.channel_id,
        enabled: next,
        key_mode: rule.key_mode,
      },
    })
      .then((updated) => {
        toast(next ? '规则已启用。' : '规则已停用。');
        const index = state.rules.findIndex((item) => item.id === id);
        if (index >= 0) {
          state.rules[index] =
            updated && updated.id === id
              ? updated
              : { ...state.rules[index], enabled: next };
        }
        renderRules();
        loadStatsQuietly();
      })
      .catch((err) => {
        toast(err.message, 'error');
        // The state was not changed. Re-render to restore the switch.
        renderRules();
      });
  }
}

function setRuleSwitchState(button, enabled) {
  button.classList.toggle('is-on', enabled);
  button.setAttribute('aria-checked', String(enabled));
  button.setAttribute('aria-label', enabled ? '停用规则' : '启用规则');
}

const RULE_MODE_WARNING = [
  '推送按渠道汇总全部启用规则，然后写入一次。',
  '覆盖是重置触发器：本渠道任一覆盖规则命中 Key 时，整渠道按覆盖写入；追加命中的 Key 也写入。',
  '追加只在没有覆盖命中时保留旧 Key。有覆盖命中时，旧 Key 仍会丢失。',
  '保存规则不会授权渠道。请到“渠道授权”页完成授权。',
];

function ruleHelpButton(text, warning = false) {
  return `<button type="button" class="field-help${warning ? ' field-help-warning' : ''}" data-help="${escAttr(text)}" aria-label="${escAttr(text)}">${warning ? '!' : '?'}</button>`;
}

function channelMetadataFresh() {
  return state.channelMetaLoaded && !state.channelMetaStale;
}

function channelDisplayName(channelId) {
  if (!state.channelMetaLoaded) return '';
  const channel = state.channelMeta.get(channelId);
  return channel && channel.name ? channel.name : '';
}

function channelById(channelId) {
  if (!channelMetadataFresh()) return null;
  if (!Number.isFinite(channelId) || channelId <= 0) return null;
  return state.channelMeta.get(channelId) || null;
}

function appendModeAvailability(channelId) {
  const channel = channelById(channelId);
  if (channel && channel.is_multi_key === true) {
    return { allowed: true, reason: '' };
  }
  if (channel && channel.is_multi_key === false) {
    return { allowed: false, reason: '单 Key 渠道不支持追加' };
  }
  return { allowed: false, reason: '无法确认渠道模式，暂不能追加' };
}

function openRuleModal(rule = null) {
  const editing = Boolean(rule);
  const initialMode = rule && rule.key_mode === 'append' ? 'append' : 'replace';
  const metadataFresh = channelMetadataFresh();
  const channelOptions = metadataFresh
    ? state.channels
        .map(
          (channel) =>
            `<option value="${channel.id}" ${rule && rule.channel_id === channel.id ? 'selected' : ''}>#${channel.id} · ${esc(channel.name)}</option>`,
        )
        .join('')
    : '';
  const subscriptionHint = '* 匹配任意字符。可与文本组合，例如 anthropic/*。';
  const modelHint = editing
    ? '可添加 1 个或多个模型。按 Enter 添加。保存后每条规则只包含一个模型；新增的模型会创建新规则。* 可与文本组合，例如 claude-*。Key 有多个模型时，任意一个匹配即可。模型只用于匹配 Key；渠道模型由 NewAPI 管理。'
    : '可添加 1 个或多个模型；按 Enter 添加。逗号和顿号可以作为模型名的一部分；粘贴多行文本时每行一个模型。* 可与文本组合，例如 claude-*。Key 有多个模型时，任意一个匹配即可。模型只用于匹配 Key；渠道模型由 NewAPI 管理。';
  const channelHint = metadataFresh
    ? '从 NewAPI 列表选择渠道，或手动输入渠道 ID。'
    : state.channelMetaStale
      ? '渠道列表可能不是最新。请手动输入渠道 ID。'
      : '无法从 NewAPI 读取渠道列表。请手动输入渠道 ID。';
  const channelIdHint = '手动输入 NewAPI 渠道 ID。渠道 ID 必须为正整数。';

  const body = `<form id="rule-form" class="modal-form" novalidate>
    ${editing ? `<input type="hidden" id="rule-id" value="${rule.id}">` : ''}
    <div class="form-row">
      <div class="field">
        <div class="field-label-row">
          <label for="rule-subscription">订阅 <span class="required">*</span></label>
          ${ruleHelpButton(subscriptionHint)}
        </div>
        <input id="rule-subscription" name="subscription" autocomplete="off" value="${escAttr(rule ? rule.subscription : '*')}" placeholder="例如 anthropic/* 或 anthropic/console" aria-describedby="rule-subscription-hint" required>
        <p id="rule-subscription-hint" class="sr-only">${esc(subscriptionHint)}</p>
      </div>
      <div class="field">
        <div class="field-label-row">
          <label for="rule-model-input">模型 <span class="required">*</span></label>
          ${ruleHelpButton(modelHint)}
        </div>
        <div class="chip-input" id="rule-model-chips-box">
          <div class="chip-list" id="rule-model-chips" role="list"></div>
          <input id="rule-model-input" autocomplete="off" placeholder="输入模型，Enter 添加" required aria-required="true" aria-describedby="rule-model-hint rule-model-error">
        </div>
        <p class="sr-only" id="rule-model-hint">${esc(modelHint)}</p>
        <p id="rule-model-error" class="field-error" role="alert" hidden></p>
        <p id="rule-model-summary" class="field-hint"></p><span id="rule-model-announce" class="sr-only" role="status" aria-live="polite"></span>
      </div>
    </div>
    <div class="form-row">
      <div class="field">
        <div class="field-label-row">
          <label for="rule-channel-select">从 NewAPI 选择渠道</label>
          ${ruleHelpButton(channelHint, !metadataFresh)}
        </div>
        <select id="rule-channel-select" aria-describedby="rule-channel-hint" ${metadataFresh && state.channels.length ? '' : 'disabled'}>
          <option value="">手动输入渠道 ID</option>
          ${channelOptions}
        </select>
        <p id="rule-channel-hint" class="sr-only">${esc(channelHint)}</p>
      </div>
      <div class="field">
        <div class="field-label-row">
          <label for="rule-channel">渠道 ID <span class="required">*</span></label>
          ${ruleHelpButton(channelIdHint)}
        </div>
        <input id="rule-channel" name="channel_id" type="number" min="1" step="1" inputmode="numeric" value="${rule ? rule.channel_id : ''}" placeholder="例如 2" aria-describedby="rule-channel-id-hint rule-channel-capability" required>
        <p id="rule-channel-id-hint" class="sr-only">${esc(channelIdHint)}</p>
        <p class="field-hint" id="rule-channel-capability">模式未知</p>
      </div>
    </div>
    <fieldset class="mode-fieldset" id="rule-mode-fieldset">
      <legend><span class="field-label-row">写入方式 <span class="required">*</span>${ruleHelpButton(RULE_MODE_WARNING.join(' '), true)}</span></legend>
      <div class="mode-options">
        <label class="mode-option" id="rule-mode-replace-option">
          <input type="radio" name="key_mode" value="replace" ${initialMode === 'replace' ? 'checked' : ''} required>
          <span class="mode-option-copy">
            <span class="mode-option-title"><strong>覆盖</strong>：整渠道替换 Key 列表</span>
          </span>
        </label>
        <label class="mode-option" id="rule-mode-append-option">
          <input type="radio" name="key_mode" value="append" ${initialMode === 'append' ? 'checked' : ''} required>
          <span class="mode-option-copy">
            <span class="mode-option-title"><strong>追加</strong>：仅无覆盖命中时保留旧 Key</span>
            <small class="mode-option-note" id="rule-mode-append-note" hidden></small>
          </span>
        </label>
      </div>
      <div id="rule-mode-preserved" class="notice notice-warning" hidden>
        <svg class="icon" aria-hidden="true"><use href="#i-alert"></use></svg>
        <div class="notice-lines">
          <p><strong>这条规则已保存为“追加”。</strong><span id="rule-mode-preserved-reason"></span></p>
          <p>可以继续保存；推送预检会拒绝这个渠道。请确认渠道模式，或改为“覆盖”。</p>
        </div>
      </div>
      <div id="rule-mode-conflict" class="notice notice-info" hidden>
        <svg class="icon" aria-hidden="true"><use href="#i-info"></use></svg>
        <p id="rule-mode-conflict-text"></p>
      </div>
      <div id="rule-mode-replace-confirm" class="notice notice-warning rule-mode-confirm" hidden>
        <svg class="icon" aria-hidden="true"><use href="#i-alert"></use></svg>
        <div class="notice-lines">
          <p><strong>写入方式已从“追加”改为“覆盖”。</strong>覆盖会整体替换渠道的 Key 列表。</p>
          <label class="check-row">
            <input type="checkbox" id="rule-mode-replace-confirmed">
            <span><strong>我确认改为覆盖</strong><small>保存后，这条规则按覆盖方式参与推送。</small></span>
          </label>
        </div>
      </div>
    </fieldset>
    <div id="rule-channel-result" class="notice notice-info" hidden>
      <svg class="icon" aria-hidden="true"><use href="#i-info"></use></svg>
      <div class="notice-lines">
        <p><strong>本渠道当前结果（已保存规则）</strong></p>
        <p id="rule-channel-result-text"></p>
      </div>
    </div>
    <label class="check-row rule-enabled-row">
      <input type="checkbox" id="rule-enabled" ${!rule || rule.enabled ? 'checked' : ''}>
      <span><strong>启用这条规则</strong><small>停用的规则不参与推送。</small></span>
    </label>
    <p id="rule-error" class="form-error" role="alert" hidden></p>
  </form>`;

  openModal({
    title: editing ? '编辑推送规则' : '新增推送规则',
    body,
    actions: [
      { label: '取消', variant: 'ghost' },
      {
        label: editing ? '保存修改' : '创建规则',
        variant: 'primary',
        onClick: async () => {
          const form = $('#rule-form');
          const modeInput = form.querySelector('input[name="key_mode"]:checked');
          const keyMode = modeInput ? modeInput.value : 'replace';
          const confirmInput = $('#rule-mode-replace-confirmed');
          const error = $('#rule-error');
          error.hidden = true;
          if (
            editing &&
            initialMode === 'append' &&
            keyMode === 'replace' &&
            !(confirmInput && confirmInput.checked)
          ) {
            $('#rule-mode-replace-confirm').hidden = false;
            error.textContent = '请先确认把写入方式从“追加”改为“覆盖”。';
            error.hidden = false;
            if (confirmInput) confirmInput.focus();
            return false;
          }
          const subscription = form.subscription.value.trim();
          const channelId = Number(form.channel_id.value);
          const enabled = $('#rule-enabled').checked;

          modelFieldError('');
          if (!modelChip.commit()) {
            modelInputEl.focus();
            return false;
          }
          const models = modelChip.values();
          if (!models.length) {
            modelFieldError('请至少添加一个模型。');
            modelInputEl.focus();
            return false;
          }
          if (subscription) {
            if (editing) {
              const first = models[0];
              const conflict = state.rules.some(
                (item) =>
                  item.id !== rule.id &&
                  item.subscription === subscription &&
                  item.model === first &&
                  item.channel_id === channelId,
              );
              if (conflict) {
                modelFieldError(`模型 ${first} 已被其他规则使用。请调整模型顺序或删除重复规则。`);
                modelInputEl.focus();
                return false;
              }
            } else {
              const duplicates = models.filter((model) =>
                state.rules.some(
                  (item) =>
                    item.subscription === subscription &&
                    item.model === model &&
                    item.channel_id === channelId,
                ),
              );
              if (duplicates.length) {
                modelFieldError(`已存在相同订阅、模型和渠道的规则：${duplicates.join('、')}。`);
                modelInputEl.focus();
                return false;
              }
            }
          }
          const payload = {
            subscription,
            models: [...models],
            channel_id: channelId,
            enabled,
            key_mode: keyMode,
          };
          try {
            const auth = state.channelAuth.get(payload.channel_id);
            const needsAuth = state.channelAuthLoaded && (!auth || !auth.approved);
            const authHint = needsAuth ? '请到“渠道授权”页完成授权。' : '';
            if (editing) {
              const result = await adminApi(`/rules/${rule.id}/batch`, {
                method: 'PUT',
                body: payload,
              });
              const created = result.items.length;
              const skipped = result.skipped.length;
              let message = '规则已更新。';
              if (created) message += ` 新增 ${formatNumber(created)} 条规则。`;
              if (skipped) message += ` ${formatNumber(skipped)} 条已存在，未重复创建。`;
              message += authHint;
              toast(message, skipped || needsAuth ? 'warning' : 'success');
            } else {
              const result = await adminApi('/rules/batch', { method: 'POST', body: payload });
              const created = result.items.length;
              const skipped = result.skipped.length;
              if (!created && skipped) {
                toast(`未创建规则：所选模型都已存在（${formatNumber(skipped)} 条）。`, 'warning');
              } else if (skipped) {
                toast(
                  `已创建 ${formatNumber(created)} 条规则；${formatNumber(skipped)} 条已存在，未重复创建。${authHint}`,
                  needsAuth ? 'warning' : 'success',
                );
              } else {
                toast(
                  `规则已创建（${formatNumber(created)} 条）。${authHint}`,
                  needsAuth ? 'warning' : 'success',
                );
              }
            }
            await loadRules(state.viewSeq, true);
            loadStatsQuietly();
            return true;
          } catch (err) {
            const field = err.field;
            if (err.code === 'duplicate_record') {
              modelFieldError('已存在相同订阅、模型和渠道的规则。请调整模型顺序或删除重复规则。');
              modelInputEl.focus();
            } else if (field === 'models' || field === 'model') {
              modelFieldError(err.message);
              modelInputEl.focus();
            } else {
              error.textContent = err.message;
              error.hidden = false;
              if (field === 'channel_id') form.channel_id.focus();
              else if (field === 'key_mode') {
                const target = form.querySelector('input[name="key_mode"]:not(:disabled)');
                if (target) target.focus();
              } else if (field && form[field]) form[field].focus();
            }
            return false;
          }
        },
      },
    ],
  });

  const form = $('#rule-form');
  const select = $('#rule-channel-select');
  const channelInput = $('#rule-channel');
  const appendInput = form.querySelector('input[name="key_mode"][value="append"]');
  const appendOption = $('#rule-mode-append-option');
  const modelInputEl = $('#rule-model-input');
  const modelChipsBox = $('#rule-model-chips-box');
  const modelChipsEl = $('#rule-model-chips');
  const modelErrorEl = $('#rule-model-error');
  const modelSummaryEl = $('#rule-model-summary');
  const modelAnnounceEl = $('#rule-model-announce');
  let announcedModelCount = null;

  const modelChip = bindChipInput({
    box: modelChipsBox,
    list: modelChipsEl,
    input: modelInputEl,
    errorEl: modelErrorEl,
    values: editing && rule.model ? [rule.model] : [],
    maxItems: MODEL_MAX_COUNT,
    maxLen: MODEL_MAX_LEN,
    maxLenMessage: `模型不能超过 ${MODEL_MAX_LEN} 个字符。`,
    controlMessage: '模型不能包含控制字符。',
    maxItemsMessage: `最多添加 ${MODEL_MAX_COUNT} 个模型。`,
    removeLabel: (value) => `移除模型 ${value}`,
    removeTitle: '移除模型',
    onChange: updateModelSummary,
    onInput: updateModelSummary,
  });

  function modelFieldError(message) {
    modelChip.setError(message);
  }

  function clearModelErrorIfIdle() {
    if (!modelInputEl.value.trim()) modelChip.clearError();
  }

  function updateModelSummary(currentValues) {
    if (!modelSummaryEl) return;
    const values = currentValues || modelChip.values();
    const subscription = form.subscription.value.trim() || '*';
    const channelId = Number(channelInput.value);
    const mode = checkedMode() === 'append' ? '追加' : '覆盖';
    const preview = [...values];
    const pending = modelInputEl.value.trim();
    if (pending && !preview.includes(pending)) preview.push(pending);
    if (!preview.length) {
      modelSummaryEl.textContent = '请至少添加一个模型。';
    } else {
      const channel =
        Number.isInteger(channelId) && channelId > 0 ? `渠道 #${channelId}` : '渠道（未填写）';
      const previewText = preview.map((value) => `「${value}」`).join('、');
      modelSummaryEl.textContent = editing
        ? `保存后：${subscription} + ${previewText} → ${channel}（${mode}）；新增模型会创建新规则。`
        : `将创建 ${formatNumber(preview.length)} 条规则：${subscription} + ${previewText} → ${channel}（${mode}）。`;
    }
    if (announcedModelCount !== null && announcedModelCount !== values.length) {
      modelAnnounceEl.textContent = values.length
        ? `当前有 ${formatNumber(values.length)} 个模型。`
        : '当前没有模型。';
    }
    announcedModelCount = values.length;
  }

  form.subscription.addEventListener('input', () => {
    clearModelErrorIfIdle();
    updateModelSummary();
  });

  function checkedMode() {
    const checked = form.querySelector('input[name="key_mode"]:checked');
    return checked ? checked.value : 'replace';
  }

  function updateRuleModeState() {
    const channelId = Number(channelInput.value);
    const validChannel = Number.isInteger(channelId) && channelId > 0;
    const availability = appendModeAvailability(validChannel ? channelId : 0);
    const capability = $('#rule-channel-capability');
    if (capability) {
      capability.textContent = channelCapabilityLabel(
        validChannel ? channelById(channelId) : null,
      );
    }
    const sameOriginalChannel = editing && rule && channelId === rule.channel_id;
    const preserveAppend =
      editing && initialMode === 'append' && sameOriginalChannel;
    const appendEnabled = availability.allowed || preserveAppend;
    let selected = checkedMode();

    if (selected === 'append' && !appendEnabled) {
      const replaceInput = form.querySelector('input[name="key_mode"][value="replace"]');
      if (replaceInput) replaceInput.checked = true;
      selected = 'replace';
    }

    appendInput.disabled = !availability.allowed;
    appendOption.classList.toggle('is-disabled', appendInput.disabled);

    const preservedVisible =
      preserveAppend && selected === 'append' && !availability.allowed && validChannel;

    const note = $('#rule-mode-append-note');
    if (!availability.allowed && validChannel && !preservedVisible) {
      note.textContent = availability.reason;
      note.hidden = false;
    } else {
      note.hidden = true;
    }

    const preserved = $('#rule-mode-preserved');
    if (preservedVisible) {
      $('#rule-mode-preserved-reason').textContent = `${availability.reason}。`;
      preserved.hidden = false;
    } else {
      preserved.hidden = true;
    }

    const conflict = $('#rule-mode-conflict');
    if (validChannel) {
      const others = state.rules.filter(
        (item) =>
          item.enabled &&
          item.channel_id === channelId &&
          (!editing || item.id !== rule.id) &&
          item.key_mode !== selected,
      );
      if (others.length) {
        const replaceCount = others.filter((item) => item.key_mode === 'replace').length;
        const appendCount = others.filter((item) => item.key_mode === 'append').length;
        const parts = [];
        if (replaceCount) parts.push(`覆盖 ${formatNumber(replaceCount)} 条`);
        if (appendCount) parts.push(`追加 ${formatNumber(appendCount)} 条`);
        $('#rule-mode-conflict-text').textContent = `该渠道还有其他启用的规则使用不同写入方式（${parts.join('、')}）。本渠道是否覆盖，取决于是否有覆盖规则命中 Key；一条覆盖规则都没命中时只追加。保存不会被阻止。`;
        conflict.hidden = false;
      } else {
        conflict.hidden = true;
      }
    } else {
      conflict.hidden = true;
    }

    const resultBlock = $('#rule-channel-result');
    const resultText = $('#rule-channel-result-text');
    if (resultBlock && resultText) {
      if (!validChannel || !state.channelAuthLoaded) {
        resultBlock.hidden = true;
      } else {
        const channelResult = state.channelAuth.get(channelId);
        if (channelResult && channelResult.key_mode) {
          resultText.textContent = channelLedgerText(channelResult);
          resultBlock.hidden = false;
        } else {
          resultBlock.hidden = true;
        }
      }
    }

    const confirming = editing && initialMode === 'append' && selected === 'replace';
    const confirmBlock = $('#rule-mode-replace-confirm');
    confirmBlock.hidden = !confirming;
    if (!confirming) $('#rule-mode-replace-confirmed').checked = false;

    clearModelErrorIfIdle();
    updateModelSummary();
  }

  if (select) {
    select.addEventListener('change', () => {
      if (select.value) channelInput.value = select.value;
      updateRuleModeState();
    });
  }
  channelInput.addEventListener('input', updateRuleModeState);
  channelInput.addEventListener('change', updateRuleModeState);
  form.querySelectorAll('input[name="key_mode"]').forEach((input) => {
    input.addEventListener('change', updateRuleModeState);
  });
  updateRuleModeState();
  if (!editing) {
    window.setTimeout(() => $('#rule-subscription').focus(), 40);
  }
}

/* ---------- Schedules ---------- */

async function loadSchedules(seq = state.viewSeq, refresh = false) {
  if (refresh && state.schedulesDirty) {
    const confirmed = await confirmAction({
      title: '刷新调度？',
      message: '刷新会丢失未保存的调度改动。是否继续？',
      confirmLabel: '继续刷新',
      danger: true,
    });
    if (!confirmed) return;
  }
  if (!refresh) {
    $('#schedules-list').innerHTML =
      '<div class="schedule-item"><div class="schedule-main"><span class="schedule-next">加载中…</span></div></div>';
  }
  const data = await adminApi('/schedules');
  if (seq !== state.viewSeq || state.view !== 'schedules') return;
  state.schedules = data.items.map((item) => item.expression);
  renderSchedules(data.items, data.timezone);
  setSchedulesDirty(false);
}

function renderSchedules(items, timezone) {
  $('#schedules-tz').textContent = timezone || '本地时区';
  const list = $('#schedules-list');
  if (!items.length) {
    list.innerHTML = '<div class="empty-state"><svg class="icon" aria-hidden="true"><use href="#i-clock"></use></svg><h3>没有推送时间</h3><p>定时推送已关闭。可以添加时间，或使用手动推送。</p></div>';
    return;
  }
  list.innerHTML = items
    .map((item, index) => {
      const invalid = item.error ? ' is-invalid' : '';
      const soon =
        !item.error &&
        item.next_run_ms &&
        item.next_run_ms > Date.now() &&
        item.next_run_ms - Date.now() <= 3600000;
      const nextText = item.error
        ? `无效：${esc(item.error)}`
        : item.next_run_ms
          ? `下次：${esc(formatDateTime(item.next_run_ms))}（${esc(relativeTime(item.next_run_ms))}）`
          : '尚未计算下一次执行';
      return `<div class="schedule-item${invalid}" data-index="${index}">
        <span class="schedule-index" aria-hidden="true">${index + 1}</span>
        <div class="schedule-main">
          <label class="sr-only" for="schedule-input-${index}">推送时间 ${index + 1}</label>
          <input id="schedule-input-${index}" class="schedule-input" value="${escAttr(item.expression)}" spellcheck="false" autocomplete="off" data-index="${index}" placeholder="00:00:00 或 cron">
          <span class="schedule-next ${item.error ? 'is-error' : ''}${soon ? ' is-soon' : ''}">${nextText}</span>
        </div>
        <button type="button" class="btn btn-icon btn-ghost btn-danger-ghost" data-remove-schedule="${index}" aria-label="删除这个推送时间" title="删除">
          <svg class="icon" aria-hidden="true"><use href="#i-trash"></use></svg>
        </button>
      </div>`;
    })
    .join('');
}

function readAllScheduleInputs() {
  return $$('.schedule-input').map((input) => input.value.trim());
}

function readScheduleInputs() {
  return readAllScheduleInputs().filter(Boolean);
}

function onScheduleInput() {
  state.schedulesDirty = true;
  setSchedulesDirty(true);
}

function addSchedule(value = '') {
  const list = $('#schedules-list');
  if (list.querySelector('.empty-state')) {
    list.innerHTML = '';
  }
  const current = readAllScheduleInputs();
  current.push(value);
  state.schedules = current.filter(Boolean);
  renderSchedules(
    current.map((expression) => ({
      expression,
      error: null,
      next_run_ms: null,
    })),
    $('#schedules-tz').textContent,
  );
  state.schedulesDirty = true;
  setSchedulesDirty(true);
  const inputs = $$('.schedule-input');
  const target = inputs[inputs.length - 1];
  if (target) target.focus();
}

function setSchedulesDirty(dirty) {
  state.schedulesDirty = dirty;
  $('#schedules-dirty').hidden = !dirty;
  const panel = $('#schedules-list').closest('.panel');
  if (panel) panel.classList.toggle('is-dirty', dirty);
}

async function saveSchedules() {
  const button = $('#schedules-save');
  const schedules = readScheduleInputs();
  if (schedules.length === 0) {
    const confirmed = await confirmAction({
      title: '关闭定时推送？',
      message: '保存空列表后，服务只会在手动推送时写入 NewAPI。',
      confirmLabel: '保存并关闭',
      danger: true,
    });
    if (!confirmed) return;
  }
  setBusy(button, true);
  try {
    const data = await adminApi('/schedules', { method: 'PUT', body: { schedules } });
    state.schedules = data.items.map((item) => item.expression);
    renderSchedules(data.items, data.timezone);
    setSchedulesDirty(false);
    toast('调度已保存，1 秒内生效。');
    loadStatsQuietly();
  } catch (err) {
    toast(err.message, 'error');
  } finally {
    setBusy(button, false);
  }
}

/* ---------- Runs ---------- */

async function loadRuns(seq = state.viewSeq, refresh = false) {
  if (!refresh) setTablePlaceholder('#runs-tbody', 7);
  const data = await adminApi(`/runs?limit=${state.runs.limit}&offset=${state.runs.offset}`);
  if (seq !== state.viewSeq || state.view !== 'runs') return;
  state.runs.items = data.items;
  state.runs.total = data.total;
  renderRuns();
}

function renderRuns() {
  clearTableBusy('#runs-tbody');
  const { items, total, limit, offset } = state.runs;
  const body = $('#runs-tbody');
  const empty = $('#runs-empty');
  const scrolling = body.closest('.table-scroll');
  $('#runs-count-label').textContent = `共 ${formatNumber(total)} 次推送。`;
  $('#runs-total').textContent = `共 ${formatNumber(total)} 条`;
  const pages = Math.max(1, Math.ceil(total / limit));
  const page = Math.floor(offset / limit) + 1;
  $('#runs-page-label').textContent = `第 ${page} / ${pages} 页`;
  $('#runs-prev').disabled = offset <= 0;
  $('#runs-next').disabled = offset + limit >= total;

  if (!items.length) {
    body.innerHTML = '';
    scrolling.hidden = true;
    empty.hidden = false;
    return;
  }
  scrolling.hidden = false;
  empty.hidden = true;

  body.innerHTML = items
    .map(
      (run) => `<tr>
        <td class="nowrap">${esc(formatDateTime(run.started_at_ms))}</td>
        <td>${triggerBadge(run.trigger)}${run.schedule ? `<small class="run-schedule">${esc(run.schedule)}</small>` : ''}</td>
        <td>${runStatusBadge(run.status)}</td>
        <td class="nowrap">${formatNumber(run.channels_ok)} 成功 / ${formatNumber(run.channels_failed)} 失败 / ${formatNumber(run.channels_total)} 总</td>
        <td class="nowrap">${formatNumber(run.keys_pushed)}</td>
        <td class="nowrap">${esc(formatDuration(run.started_at_ms, run.finished_at_ms))}</td>
        <td class="cell-actions">
          <button type="button" class="btn btn-sm btn-secondary" data-run-id="${run.id}">详情</button>
        </td>
      </tr>`,
    )
    .join('');
}

function handleRunsTableClick(event) {
  const button = event.target.closest('button[data-run-id]');
  if (!button) return;
  openRunDetail(Number(button.dataset.runId));
}

async function openRunDetail(runId) {
  const seq = ++state.runDetailSeq;
  openModal({
    title: `推送任务 #${runId}`,
    body: '<div class="modal-loading"><span class="spinner"></span><span>加载详情…</span></div>',
    actions: [{ label: '关闭', variant: 'secondary' }],
  });
  try {
    const data = await adminApi(`/runs/${runId}`);
    if (seq !== state.runDetailSeq) return;
    const run = data.run;
    const attempts = data.attempts || [];
    const body = `<div class="run-summary">
        <div><dt>状态</dt><dd>${runStatusBadge(run.status)}</dd></div>
        <div><dt>渠道</dt><dd>${formatNumber(run.channels_ok)} 成功 / ${formatNumber(run.channels_failed)} 失败</dd></div>
        <div><dt>Key 推送次数</dt><dd>${formatNumber(run.keys_pushed)}</dd></div>
      </div>
      <dl class="mini-list">
        <div><dt>触发</dt><dd>${triggerBadge(run.trigger)} ${run.schedule ? `<span class="mono">${esc(run.schedule)}</span>` : ''}</dd></div>
        <div><dt>开始</dt><dd>${esc(formatDateTime(run.started_at_ms))}</dd></div>
        <div><dt>结束</dt><dd>${run.finished_at_ms ? esc(formatDateTime(run.finished_at_ms)) : '—'}</dd></div>
        <div><dt>耗时</dt><dd>${esc(formatDuration(run.started_at_ms, run.finished_at_ms))}</dd></div>
        ${run.error ? `<div><dt>错误</dt><dd class="modal-danger-text">${esc(run.error)}</dd></div>` : ''}
      </dl>
      <h3 class="section-title">渠道结果</h3>
      ${
        attempts.length
          ? `<div class="attempt-list">${attempts
              .map(
                (attempt) => `<div class="attempt">
                  <div class="attempt-head">
                    <strong>渠道 #${attempt.channel_id}</strong>
                    ${attempt.success ? '<span class="badge badge-success">成功</span>' : '<span class="badge badge-danger">失败</span>'}
                  </div>
                  <div class="attempt-meta">${formatNumber(attempt.key_count)} 个 Key · 尝试 ${attempt.attempts} 次 · ${esc(formatMillis(attempt.duration_ms))}${attempt.http_status ? ` · HTTP ${attempt.http_status}` : ''}</div>
                  ${
                    attempt.enable_all_attempted
                      ? `<div class="attempt-meta attempt-enable-all">${
                          attempt.enable_all_success
                            ? `启用全部密钥${
                                typeof attempt.enable_all_count === 'number'
                                  ? ` · 清除 ${formatNumber(attempt.enable_all_count)} 个禁用状态`
                                  : ''
                              }`
                            : `启用全部密钥失败${
                                attempt.enable_all_http_status
                                  ? ` · HTTP ${attempt.enable_all_http_status}`
                                  : ''
                              }`
                        }</div>`
                      : ''
                  }
                  ${attempt.error ? `<div class="attempt-error">${esc(attempt.error)}</div>` : ''}
                  ${
                    attempt.response
                      ? `<details class="attempt-response-details">
                          <summary>查看原始响应</summary>
                          <pre class="attempt-response">${esc(attempt.response)}</pre>
                        </details>`
                      : ''
                  }
                </div>`,
              )
              .join('')}</div>`
          : '<p class="muted">这次任务没有渠道请求。可能没有匹配的 Key，或推送正在进行。</p>'
      }`;
    $('#modal-body').innerHTML = body;
  } catch (err) {
    $('#modal-body').innerHTML = `<p class="form-error">${esc(err.message)}</p>`;
  }
}

/* ---------- Settings ---------- */

async function loadSettings(seq = state.viewSeq) {
  const [stats, settings, collectSettings] = await Promise.all([
    adminApi('/stats'),
    adminApi('/settings'),
    adminApi('/collect/settings'),
  ]);
  if (seq !== state.viewSeq || state.view !== 'settings') return;
  state.stats = stats;
  state.settings = settings;
  state.collectSettings = collectSettings;
  renderSettings(stats, settings);
}

function clearNewapiTokenError() {
  const error = $('#newapi-token-error');
  const input = $('#newapi-token');
  if (error) {
    error.textContent = '';
    error.hidden = true;
  }
  if (input) input.removeAttribute('aria-invalid');
}

function showNewapiTokenError(message) {
  const error = $('#newapi-token-error');
  const input = $('#newapi-token');
  if (error) {
    error.textContent = message;
    error.hidden = false;
  }
  if (input) {
    input.setAttribute('aria-invalid', 'true');
    if (!input.disabled) input.focus();
  }
}

function setNewapiTokenVisible(visible) {
  const input = $('#newapi-token');
  const button = $('#newapi-token-toggle');
  input.type = visible ? 'text' : 'pass' + 'word';
  button.setAttribute('aria-pressed', String(visible));
  button.setAttribute('aria-label', visible ? '隐藏令牌' : '显示令牌');
  button.querySelector('use').setAttribute('href', visible ? '#i-eye-off' : '#i-eye');
}

function setNewapiTestResult(message, tone = 'hint') {
  const result = $('#newapi-test-result');
  if (!result) return;
  result.textContent = message;
  result.className =
    tone === 'success'
      ? 'field-hint field-success'
      : tone === 'error'
        ? 'field-hint field-error'
        : 'field-hint';
}

const NEWAPI_TEST_HINT = '测试连接只检查当前输入，不会保存，也不会阻止保存。';

function renderSettings(stats, settings = state.settings) {
  if (!settings) return;
  $('#newapi-host').value = settings.newapi_host || '';
  const tokenSet = Boolean(settings.newapi_token_set);
  const tokenInput = $('#newapi-token');
  tokenInput.value = '';
  tokenInput.placeholder = tokenSet ? '已保存，留空保持不变' : '粘贴 NewAPI 令牌';
  $('#newapi-token-state').textContent = tokenSet
    ? '已保存 NewAPI 令牌，不会回显。留空保持不变；输入新令牌后保存会替换旧令牌。'
    : '未保存 NewAPI 令牌。填写令牌后保存。';
  setNewapiTokenVisible(false);
  clearNewapiTokenError();
  setNewapiTestResult(NEWAPI_TEST_HINT);
  const newapiState = $('#setting-newapi-state');
  newapiState.textContent = settings.newapi_configured ? '已配置' : '未配置';
  newapiState.className = `pill ${settings.newapi_configured ? 'pill-success' : 'pill-warning'}`;

  $('#setting-bind').textContent = stats.bind_addr || '—';
  $('#setting-db').textContent = stats.database_path || '—';
  $('#setting-timezone').textContent = stats.timezone || 'system local';
  $('#setting-version').textContent = `v${stats.version}`;
  $('#setting-uptime').textContent = formatUptime(stats.uptime_secs);

  const ingestInput = $('#setting-ingest-token');
  ingestInput.value = settings.ingest_token || '';
  ingestInput.type = state.ingestRevealed ? 'text' : 'pass' + 'word';
  updateIngestRevealButton();
  updateIngestSnippet();
  renderRetentionSettings(settings, stats);
  renderCollectSettings(state.collectSettings);
  renderStats();
}

const COLLECT_SETTINGS_RULES = [
  {
    input: '#collect-settings-subscription-timeout',
    error: '#collect-settings-subscription-error',
    label: '单订阅执行时限',
  },
  {
    input: '#collect-settings-budget',
    error: '#collect-settings-budget-error',
    label: '采集总时长',
  },
  {
    input: '#collect-settings-deadline',
    error: '#collect-settings-deadline-error',
    label: '结果等待时限',
  },
];
const COLLECT_TIMING_EXPIRER_SECS = 1;
const COLLECT_TIMING_GRACE_FALLBACK_SECS = 10;

function collectSettingsRuleBounds(rule) {
  const input = $(rule.input);
  return {
    min: Number.parseFloat(input ? input.min : ''),
    max: Number.parseFloat(input ? input.max : ''),
  };
}

function collectSettingsRuleMessage(rule, min, max) {
  return `${rule.label}必须在 ${min} 到 ${max} 秒之间。`;
}

function clearCollectSettingsFieldErrors() {
  COLLECT_SETTINGS_RULES.forEach((rule) => {
    const input = $(rule.input);
    const error = $(rule.error);
    if (input) input.removeAttribute('aria-invalid');
    if (error) {
      error.textContent = '';
      error.hidden = true;
    }
  });
}

function setCollectSettingsFieldError(rule, message, focus) {
  const input = $(rule.input);
  const error = $(rule.error);
  if (error) {
    error.textContent = message;
    error.hidden = false;
  }
  if (input) {
    input.setAttribute('aria-invalid', 'true');
    if (focus) input.focus();
  }
}

function collectWaitAsText(seconds) {
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  const rest = seconds % 60;
  if (hours > 0) return `${hours} 小时 ${minutes} 分 ${rest} 秒`;
  if (minutes === 0) return `${seconds} 秒`;
  if (rest === 0) return `${minutes} 分钟`;
  return `${minutes} 分 ${rest} 秒`;
}

function updateCollectTimingSummary(graceOverride) {
  const input = $('#collect-settings-deadline');
  if (!input) return;
  const parsed = Number(input.value);
  const min = Number.parseFloat(input.min);
  const max = Number.parseFloat(input.max);
  const valid = Number.isInteger(parsed) && parsed >= min && parsed <= max;
  const result = $('#collect-timing-result');
  const invalid = $('#collect-timing-invalid');
  if (result) result.hidden = !valid;
  if (invalid) {
    invalid.textContent = `结果等待时限需在 ${min} 到 ${max} 秒之间，公式才会显示。`;
    invalid.hidden = valid;
  }
  if (!valid) return;
  const configuredGrace = graceOverride ?? Number(
    (state.collectSettings || {}).result_grace_secs,
  );
  const graceSecs = Number.isFinite(configuredGrace) && configuredGrace >= 0
    ? configuredGrace
    : COLLECT_TIMING_GRACE_FALLBACK_SECS;
  const queued = parsed + COLLECT_TIMING_EXPIRER_SECS;
  const delivered = queued + graceSecs;
  const setText = (selector, value) => {
    const node = $(selector);
    if (node) node.textContent = String(value);
  };
  setText('#collect-timing-deadline-value', parsed);
  setText('#collect-timing-queued', queued);
  setText('#collect-timing-total', delivered);
  setText('#collect-timing-human', collectWaitAsText(delivered));
}

function renderCollectSettings(settings) {
  if (!settings) return;
  const enabled = $('#collect-settings-enabled');
  if (!enabled) return;
  const isEnabled = Boolean(settings.enabled);
  enabled.classList.toggle('is-on', isEnabled);
  enabled.setAttribute('aria-checked', String(isEnabled));
  enabled.setAttribute('aria-label', isEnabled ? '停用采集客户端' : '启用采集客户端');
  $('#collect-settings-subscription-timeout').value = String(
    Math.round((Number(settings.subscription_timeout_ms) || 5000) / 1000),
  );
  $('#collect-settings-budget').value = String(
    Math.round((Number(settings.budget_ms) || 60000) / 1000),
  );
  $('#collect-settings-deadline').value = String(
    Number(settings.job_deadline_secs) || 180,
  );
  const graceNode = $('#collect-settings-grace-value');
  const grace = Number(settings.result_grace_secs);
  if (graceNode) {
    graceNode.textContent = Number.isFinite(grace)
      ? String(grace)
      : String(COLLECT_TIMING_GRACE_FALLBACK_SECS);
  }
  updateCollectTimingSummary(grace);
  clearCollectSettingsFieldErrors();
  const allowNew = $('#collect-settings-allow-new');
  if (allowNew) {
    const allow = Boolean(settings.allow_new_subscriptions);
    allowNew.classList.toggle('is-on', allow);
    allowNew.setAttribute('aria-checked', String(allow));
  }
  const error = $('#collect-settings-error');
  if (error) {
    error.textContent = '';
    error.hidden = true;
  }
}

function toggleSwitch(button) {
  if (!button) return;
  const next = button.getAttribute('aria-checked') !== 'true';
  button.classList.toggle('is-on', next);
  button.setAttribute('aria-checked', String(next));
}

function toggleCollectSettings() {
  const button = $('#collect-settings-enabled');
  if (!button) return;
  toggleSwitch(button);
  button.setAttribute('aria-label', button.getAttribute('aria-checked') === 'true' ? '停用采集客户端' : '启用采集客户端');
}

function toggleCollectAllowNew() {
  toggleSwitch($('#collect-settings-allow-new'));
}

async function saveCollectSettings() {
  const button = $('#collect-settings-save');
  const error = $('#collect-settings-error');
  clearCollectSettingsFieldErrors();
  if (error) {
    error.textContent = '';
    error.hidden = true;
  }
  const values = {};
  let firstInvalid = null;
  for (const rule of COLLECT_SETTINGS_RULES) {
    const input = $(rule.input);
    const value = Number(input ? input.value : NaN);
    const { min, max } = collectSettingsRuleBounds(rule);
    const valid =
      Number.isInteger(value) &&
      Number.isInteger(min) &&
      Number.isInteger(max) &&
      value >= min &&
      value <= max;
    if (!valid) {
      setCollectSettingsFieldError(
        rule,
        collectSettingsRuleMessage(rule, min, max),
        firstInvalid === null,
      );
      if (firstInvalid === null) firstInvalid = rule;
      continue;
    }
    values[rule.input] = value;
  }
  if (firstInvalid) return;
  const subscriptionSeconds = values['#collect-settings-subscription-timeout'];
  const budgetSeconds = values['#collect-settings-budget'];
  const deadlineSeconds = values['#collect-settings-deadline'];
  setBusy(button, true);
  try {
    const saved = await adminApi('/collect/settings', {
      method: 'PUT',
      body: {
        ...(state.collectSettings || {}),
        enabled: $('#collect-settings-enabled').getAttribute('aria-checked') === 'true',
        allow_new_subscriptions:
          $('#collect-settings-allow-new').getAttribute('aria-checked') === 'true',
        subscription_timeout_ms: subscriptionSeconds * 1000,
        budget_ms: budgetSeconds * 1000,
        job_deadline_secs: deadlineSeconds,
      },
    });
    state.collectSettings = saved;
    renderCollectSettings(saved);
    toast('采集设置已保存。');
  } catch (err) {
    if (err instanceof ApiError && err.status === 401) return;
    error.textContent = err.message || '保存失败。';
    error.hidden = false;
  } finally {
    setBusy(button, false);
  }
}

function renderRetentionSettings(settings, stats) {
  const retention = settings.push_history_retention || { days: 90, max_runs: 2000 };
  $('#retention-days').value = String(retention.days);
  $('#retention-max-runs').value = String(retention.max_runs);
  clearRetentionError();
  renderRetentionState(stats);
}

function renderRetentionState(stats) {
  const label = $('#retention-state');
  if (!label) return;
  const runs = stats && Number.isFinite(stats.push_runs_total) ? stats.push_runs_total : 0;
  const bytes =
    stats && Number.isFinite(stats.database_size_bytes) ? stats.database_size_bytes : 0;
  label.textContent = `共 ${formatNumber(runs)} 次推送 · ${formatBytes(bytes)}`;
}

function clearRetentionError() {
  const error = $('#retention-error');
  if (!error) return;
  error.textContent = '';
  error.hidden = true;
}

function showRetentionError(message) {
  const error = $('#retention-error');
  if (!error) return;
  error.textContent = message;
  error.hidden = false;
}

async function saveRetentionSettings() {
  const daysInput = $('#retention-days');
  const maxRunsInput = $('#retention-max-runs');
  const days = Number(daysInput.value);
  const maxRuns = Number(maxRunsInput.value);
  clearRetentionError();

  if (!Number.isInteger(days) || days < 0 || days > 3650) {
    showRetentionError('保留天数必须是 0 到 3650 的整数。');
    daysInput.focus();
    return;
  }
  if (!Number.isInteger(maxRuns) || maxRuns < 0 || maxRuns > 100000) {
    showRetentionError('最多保留条数必须是 0 到 100000 的整数。');
    maxRunsInput.focus();
    return;
  }

  try {
    state.settings = await adminApi('/settings', {
      method: 'PUT',
      body: { push_history_retention: { days, max_runs: maxRuns } },
    });
    toast('推送历史保留策略已保存。');
    await loadSettings(state.viewSeq);
    loadStatsQuietly();
  } catch (err) {
    toast(err.message, 'error');
    showRetentionError(err.message);
  }
}

async function pruneRuns() {
  const confirmed = await confirmAction({
    title: '立即清理推送历史？',
    message: '按当前保留策略删除旧推送记录。此操作不可撤销。',
    confirmLabel: '开始清理',
    danger: true,
  });
  if (!confirmed) return;

  const button = $('#retention-prune');
  setBusy(button, true);
  try {
    const report = await adminApi('/runs/prune', { method: 'POST' });
    const compressed = report.vacuumed ? '，数据库已压缩' : '';
    toast(
      `已删除 ${formatNumber(report.runs_deleted)} 次推送（${formatNumber(report.attempts_deleted)} 条渠道记录）${compressed}。`,
    );
    state.runs.offset = 0;
    await loadSettings(state.viewSeq);
    loadStatsQuietly();
    if (state.view === 'runs') await loadRuns(state.viewSeq);
  } catch (err) {
    toast(err.message, 'error');
  } finally {
    setBusy(button, false);
  }
}

function formatBytes(bytes) {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let value = bytes;
  let index = 0;
  while (value >= 1024 && index < units.length - 1) {
    value /= 1024;
    index += 1;
  }
  return `${value.toFixed(index === 0 ? 0 : 1)} ${units[index]}`;
}

function updateIngestRevealButton() {
  const button = $('#ingest-token-reveal');
  if (!button) return;
  button.setAttribute('aria-pressed', String(state.ingestRevealed));
  button.setAttribute('aria-label', state.ingestRevealed ? '隐藏上报令牌' : '显示上报令牌');
  const use = button.querySelector('use');
  if (use) use.setAttribute('href', state.ingestRevealed ? '#i-eye-off' : '#i-eye');
}

function normalizeNewapiHostForCompare(value) {
  return String(value || '').trim().replace(/\/+$/, '');
}

async function testNewapiConnection() {
  const hostInput = $('#newapi-host');
  const tokenInput = $('#newapi-token');
  const button = $('#newapi-test');
  const host = hostInput.value.trim();
  const token = tokenInput.value.trim();
  const tokenSet = Boolean(state.settings && state.settings.newapi_token_set);

  clearNewapiTokenError();
  if (!host) {
    setNewapiTestResult('请先填写 NewAPI 地址。', 'error');
    hostInput.focus();
    return false;
  }
  if (!token && !tokenSet) {
    setNewapiTestResult('请填写 NewAPI 令牌。', 'error');
    tokenInput.focus();
    return false;
  }

  const body = { newapi_host: host };
  if (token) body.newapi_token = token;
  setBusy(button, true);
  setNewapiTestResult('正在测试连接…');
  try {
    const data = await adminApi('/newapi/test', { method: 'POST', body });
    setNewapiTestResult(`连接成功，读取到 ${data.channel_count} 个渠道。`, 'success');
    return true;
  } catch (err) {
    setNewapiTestResult(`连接失败：${err.message}`, 'error');
    toast(err.message, 'error');
    if (err.field === 'newapi_token') {
      showNewapiTokenError(err.message);
    } else if (err.field === 'newapi_host') {
      hostInput.focus();
    }
    return false;
  } finally {
    setBusy(button, false);
  }
}

async function saveNewapiSettings() {
  const hostInput = $('#newapi-host');
  const tokenInput = $('#newapi-token');
  const host = hostInput.value.trim();
  const token = tokenInput.value.trim();
  const savedHost = state.settings ? state.settings.newapi_host : '';
  const hostChanged =
    normalizeNewapiHostForCompare(host) !== normalizeNewapiHostForCompare(savedHost);

  clearNewapiTokenError();
  if (!host && token) {
    setNewapiTestResult('请先填写 NewAPI 地址。', 'error');
    hostInput.focus();
    return;
  }

  if (hostChanged) {
    const confirmed = await confirmAction({
      title: '修改 NewAPI Host？',
      message: '修改 NewAPI Host 后，现有渠道授权只对原 Host 有效。改回原 Host 时会恢复。是否继续？',
      confirmLabel: '继续保存',
      danger: true,
    });
    if (!confirmed) return;
  }

  const body = { newapi_host: host };
  if (token) body.newapi_token = token;

  try {
    state.settings = await adminApi('/settings', { method: 'PUT', body });
    toast(
      token
        ? 'NewAPI 令牌已替换。'
        : hostChanged
          ? 'NewAPI Host 已修改，请检查渠道授权。'
          : 'NewAPI 连接设置已保存。',
    );
    await loadSettings(state.viewSeq);
    loadStatsQuietly();
    loadAuthorizations().catch(() => {});
  } catch (err) {
    toast(err.message, 'error');
    if (err.field === 'newapi_token') {
      showNewapiTokenError(err.message);
    } else if (err.field === 'newapi_host') {
      hostInput.focus();
    }
  }
}

function toggleNewapiToken() {
  const input = $('#newapi-token');
  setNewapiTokenVisible(input.type !== 'text');
}

async function rotateIngestToken() {
  const confirmed = await confirmAction({
    title: '轮换上报令牌？',
    message: '旧令牌会立即失效。所有上报客户端必须改用新令牌。',
    confirmLabel: '轮换令牌',
    danger: true,
  });
  if (!confirmed) return;
  try {
    const result = await adminApi('/ingest-token/rotate', { method: 'POST' });
    if (state.settings) state.settings.ingest_token = result.ingest_token;
    state.ingestRevealed = true;
    $('#setting-ingest-token').value = result.ingest_token;
    $('#setting-ingest-token').type = 'text';
    updateIngestRevealButton();
    toast('上报令牌已轮换。旧令牌已失效。', 'warning');
  } catch (err) {
    toast(err.message, 'error');
  }
}

function setAdminTokenHint(selector, message, isError) {
  const hint = $(selector);
  if (!hint) return;
  hint.textContent = message;
  hint.classList.toggle('field-error', isError);
  hint.classList.toggle('field-hint', !isError);
}

function validateAdminTokenFields() {
  const input = $('#admin-new-token');
  const confirm = $('#admin-confirm-token');
  if (!input || !confirm) return;
  const token = input.value.trim();
  const confirmation = confirm.value.trim();
  const error = $('#admin-token-error');
  if (error) {
    error.hidden = true;
    error.textContent = '';
  }

  if (token.length > 0 && token.length < 6) {
    input.setAttribute('aria-invalid', 'true');
    setAdminTokenHint(
      '#admin-new-token-hint',
      `还需 ${6 - token.length} 个字符。`,
      true,
    );
  } else {
    input.removeAttribute('aria-invalid');
    setAdminTokenHint('#admin-new-token-hint', '至少 6 个字符，建议 32 位以上。', false);
  }

  if (confirmation.length > 0 && confirmation !== token) {
    confirm.setAttribute('aria-invalid', 'true');
    setAdminTokenHint('#admin-confirm-token-hint', '两次输入不一致。', true);
  } else {
    confirm.removeAttribute('aria-invalid');
    setAdminTokenHint('#admin-confirm-token-hint', '再次输入以确认。', false);
  }
}

async function saveAdminToken() {
  const input = $('#admin-new-token');
  const confirm = $('#admin-confirm-token');
  const error = $('#admin-token-error');
  const token = input.value.trim();
  error.hidden = true;
  validateAdminTokenFields();
  if (token.length < 6) {
    error.textContent = '管理员令牌至少需要 6 个字符，建议使用 32 位以上随机字符。';
    error.hidden = false;
    input.setAttribute('aria-invalid', 'true');
    input.focus();
    return;
  }
  if (token !== confirm.value.trim()) {
    error.textContent = '两次输入不一致。';
    error.hidden = false;
    confirm.setAttribute('aria-invalid', 'true');
    confirm.focus();
    return;
  }
  try {
    await adminApi('/admin-token', { method: 'POST', body: { new_token: token } });
    state.token = token;
    localStorage.setItem(TOKEN_KEY, token);
    input.value = '';
    confirm.value = '';
    validateAdminTokenFields();
    toast('管理员令牌已修改。旧令牌已失效。');
  } catch (err) {
    error.textContent = err.message;
    error.hidden = false;
    input.setAttribute('aria-invalid', 'true');
    input.focus();
  }
}

/* ---------- Channel authorization ---------- */

const AUTH_STATES = {
  ready_to_authorize: { label: '待授权', chip: 'auth-status-ready', badge: 'badge-warning' },
  waiting_for_keys: { label: '等待匹配 Key', chip: 'auth-status-waiting', badge: 'badge-info' },
  requires_reauthorization: {
    label: '需要重新授权',
    chip: 'auth-status-reauth',
    badge: 'badge-danger',
  },
  rules_disabled: { label: '规则已停用', chip: 'auth-status-disabled', badge: 'badge-neutral' },
  approved: { label: '已授权', chip: 'auth-status-approved', badge: 'badge-success' },
  approved_waiting_for_keys: {
    label: '已授权 · 等待 Key',
    chip: 'auth-status-approved-waiting',
    badge: 'badge-success',
  },
  approved_no_plan: {
    label: '已授权 · 无推送计划',
    chip: 'auth-status-approved-no-plan',
    badge: 'badge-success',
  },
};

const AUTH_WARNINGS = {
  replace: ['覆盖会整体替换渠道的 Key 列表。没有被本服务管理的 Key 会丢失。'],
  coverPriority: [
    '本渠道有覆盖命中，按覆盖写入。',
    '写入名单 = 覆盖命中 + 追加命中。',
    '名单外的旧 Key 和未被本服务管理的 Key 将删除。',
  ],
  append: [
    '当前写入方式：追加',
    '本渠道没有覆盖规则命中，本次只追加。',
    '只添加 Key，不删除旧 Key。',
    '已作废的 Key 仍会保留在渠道中。',
    '需要清理时，请让本渠道出现覆盖命中，或在 NewAPI 中手动处理。',
  ],
  appendCleanup: [
    '追加写入不会删除旧 Key。',
    '已作废的 Key 会保留在渠道中。',
    '需要清理时，请让本渠道出现覆盖命中，或在 NewAPI 中手动处理。',
  ],
  reauthorization: [
    '当前计划使用覆盖，但原授权是追加。',
    '为避免未经确认的覆盖，推送会跳过这个渠道。',
    '请重新预览并授权覆盖。',
  ],
};

const PREAUTH_WARNINGS = {
  replace: [
    '预授权方式：覆盖。',
    '后续推送命中覆盖时，整渠道替换。',
    '名单外的旧 Key 将删除。',
  ],
  append: [
    '预授权方式：追加。',
    '后续推送没有覆盖命中时，保留旧 Key。',
    '后续出现覆盖命中时，渠道需要重新授权。',
  ],
};

function noticeLines(lines) {
  return lines.map((line) => `<p>${esc(line)}</p>`).join('');
}

function warningNotice(lines) {
  return `<div class="notice notice-warning">
    <svg class="icon" aria-hidden="true"><use href="#i-alert"></use></svg>
    <div class="notice-lines">${noticeLines(lines)}</div>
  </div>`;
}

function hasAppendPlanOrRule(item) {
  if (item.key_mode === 'append') return true;
  return (item.rules || []).some((rule) => rule.enabled && rule.key_mode === 'append');
}

const AUTH_FILTERS = {
  all: () => true,
  ready_to_authorize: (item) => item.state === 'ready_to_authorize',
  waiting_for_keys: (item) => item.state === 'waiting_for_keys',
  requires_reauthorization: (item) => item.state === 'requires_reauthorization',
  approved: (item) => item.approved === true,
  rules_disabled: (item) => item.state === 'rules_disabled',
};

async function loadAuthorizations(seq = state.viewSeq, refresh = false) {
  const authSeq = ++state.channelAuthSeq;
  if (!refresh && state.view === 'channels' && !state.channelAuthLoaded && !state.channelAuthError) {
    setTablePlaceholder('#channels-tbody', 7);
  }
  const [authResult] = await Promise.allSettled([
    adminApi('/channels/authorizations'),
  ]);
  let channelsResult;
  if (authResult.status === 'rejected') {
    channelsResult = { status: 'rejected', reason: authResult.reason };
  } else if (authResult.value && authResult.value.newapi_configured) {
    [channelsResult] = await Promise.allSettled([adminApi('/newapi/channels')]);
  } else {
    channelsResult = { status: 'fulfilled', value: { items: [] } };
  }
  if (authSeq !== state.channelAuthSeq || seq !== state.viewSeq) return;

  const keepOldAuth = refresh && state.channelAuthLoaded;
  const keepOldChannels = refresh && state.channelMetaLoaded;
  let refreshError = null;

  if (authResult.status === 'rejected') {
    const error = authResult.reason;
    if (error instanceof ApiError && error.status === 401) throw error;
    if (!keepOldAuth) {
      state.channelAuthLoaded = false;
      state.channelAuthError = true;
    }
    if (refresh) refreshError = refreshError || error;
  } else {
    const data = authResult.value || {};
    state.channelAuth = new Map((data.items || []).map((item) => [item.channel_id, item]));
    state.channelAuthSummary = data.summary || null;
    state.channelAuthHost = data.host || '';
    state.channelAuthConfigured = Boolean(data.newapi_configured);
    state.channelAuthLoaded = true;
    state.channelAuthError = false;
  }

  if (channelsResult.status === 'rejected') {
    const error = channelsResult.reason;
    if (error instanceof ApiError && error.status === 401) throw error;
    if (keepOldChannels) {
      state.channelMetaStale = true;
    } else {
      state.channelMeta.clear();
      state.channels = [];
      state.channelMetaLoaded = false;
      state.channelMetaStale = false;
      state.channelsLoaded = false;
    }
    if (refresh) refreshError = refreshError || error;
  } else {
    const items = (channelsResult.value && channelsResult.value.items) || [];
    state.channelMeta = new Map(items.map((item) => [item.id, item]));
    state.channelMetaLoaded = true;
    state.channelMetaStale = false;
    state.channels = items;
    state.channelsLoaded = true;
  }

  renderAuthorizations();
  if (refreshError) throw refreshError;
}

function renderAuthorizations() {
  const body = $('#channels-tbody');
  if (!body) return;
  clearTableBusy('#channels-tbody');
  const scroll = body.closest('.table-scroll');
  const empty = $('#channels-empty');
  const error = $('#channels-error');
  const countLabel = $('#channels-count-label');
  const host = $('#channel-auth-host');
  const config = $('#channel-auth-config');
  const appendWarning = $('#channel-append-warning');
  const appendWarningLines = $('#channel-append-warning-lines');

  if (host) host.textContent = state.channelAuthHost || '未配置';
  if (config) {
    config.textContent = state.channelAuthConfigured ? '已配置' : '未配置';
    config.className = `pill ${state.channelAuthConfigured ? 'pill-success' : 'pill-warning'}`;
  }

  const items = [...state.channelAuth.values()].sort((a, b) => a.channel_id - b.channel_id);
  updateAuthTabs(items);
  updateChannelAuthBadge();

  if (state.channelAuthError) {
    if (appendWarning) appendWarning.hidden = true;
    error.hidden = false;
    countLabel.textContent = '无法读取渠道授权状态。';
    body.innerHTML = '';
    scroll.hidden = true;
    empty.hidden = false;
    empty.innerHTML = `<svg class="icon" aria-hidden="true"><use href="#i-alert"></use></svg>
      <h3>状态未知</h3>
      <p>授权状态读取失败。请检查服务连接，然后点击刷新重试。</p>`;
    return;
  }
  error.hidden = true;

  if (!items.length) {
    if (appendWarning) appendWarning.hidden = true;
    countLabel.textContent = '暂无渠道。';
    body.innerHTML = '';
    scroll.hidden = true;
    empty.hidden = false;
    empty.innerHTML = `<svg class="icon" aria-hidden="true"><use href="#i-shield"></use></svg>
      <h3>没有渠道需要授权</h3>
      <p>添加推送规则后，渠道会显示在这里。</p>`;
    return;
  }

  const showAppendWarning = items.some(hasAppendPlanOrRule);
  if (appendWarning) {
    appendWarning.hidden = !showAppendWarning;
    if (showAppendWarning && appendWarningLines) {
      appendWarningLines.innerHTML = noticeLines(AUTH_WARNINGS.appendCleanup);
    }
  }

  const filter = AUTH_FILTERS[state.channelAuthFilter] ? state.channelAuthFilter : 'all';
  const filtered = items.filter(AUTH_FILTERS[filter]);
  const summary = state.channelAuthSummary || {};
  countLabel.textContent = `共 ${formatNumber(items.length)} 个渠道，${formatNumber(summary.actionable_total || 0)} 个待处理${
    filter === 'all' ? '' : `，当前筛选 ${formatNumber(filtered.length)} 个`
  }${state.channelMetaStale ? ' · 渠道模式数据可能不是最新' : ''}。`;

  if (!filtered.length) {
    body.innerHTML = '';
    scroll.hidden = true;
    empty.hidden = false;
    empty.innerHTML = `<svg class="icon" aria-hidden="true"><use href="#i-shield"></use></svg>
      <h3>当前筛选下没有渠道</h3>
      <p>切换状态筛选，查看其他渠道。</p>`;
    return;
  }

  scroll.hidden = false;
  empty.hidden = true;
  body.innerHTML = filtered.map(authorizationRow).join('');
}

function authorizationRow(item) {
  const meta = state.channelMetaLoaded ? state.channelMeta.get(item.channel_id) : null;
  const name = meta && meta.name ? ` · ${esc(meta.name)}` : '';
  const stateClass =
    item.state === 'ready_to_authorize'
      ? 'auth-row-ready'
      : item.state === 'requires_reauthorization'
        ? 'auth-row-reauth'
        : item.state === 'waiting_for_keys'
          ? 'auth-row-waiting'
          : item.state === 'rules_disabled'
            ? 'auth-row-disabled'
            : String(item.state || '').startsWith('approved')
              ? 'auth-row-approved'
              : 'auth-row-unknown';
  const disabledRules =
    Number(item.disabled_rule_count) > 0
      ? `<small>${formatNumber(item.disabled_rule_count)} 停用</small>`
      : '';
  return `<tr class="${stateClass}" role="row">
    <td role="cell" data-label="渠道"><div class="row-primary"><strong>#${esc(item.channel_id)}${name}</strong><small class="channel-capability">${channelCapabilityHtml(meta)}</small></div></td>
    <td role="cell" data-label="规则"><div class="row-primary"><strong>${formatNumber(item.enabled_rule_count)} 启用</strong>${disabledRules}</div></td>
    <td role="cell" data-label="写入 Key"><div class="row-primary"><strong>${formatNumber(item.matching_key_count)}</strong>${item.key_mode ? `<small>${esc(channelSubscriptionCounts(item))}</small>` : ''}</div></td>
    <td role="cell" data-label="当前方式"><div class="row-primary">${keyModeChip(item.key_mode)}${!item.key_mode && item.preauthorize_key_mode ? `<small>预授权 ${keyModeText(item.preauthorize_key_mode)}</small>` : ''}</div></td>
    <td role="cell" data-label="授权方式">${keyModeChip(item.approved_key_mode)}</td>
    <td role="cell" data-label="状态">${authStatusChip(item.state)}</td>
    <td role="cell" data-label="操作" class="cell-actions">${authorizationActions(item)}</td>
  </tr>`;
}

function authorizationActions(item) {
  if (item.state === 'waiting_for_keys') {
    if (!state.channelAuthConfigured) {
      return `<div class="auth-actions">
        <span class="auth-reason">先配置 NewAPI</span>
        <a class="btn btn-sm btn-secondary" href="#/settings">前往设置</a>
      </div>`;
    }
    if (!item.preauthorize_key_mode) {
      return '<a class="btn btn-sm btn-ghost" href="#/rules">查看规则</a>';
    }
    const pushability = preauthorizationPushability(item);
    if (pushability.pushable) {
      return `<button type="button" class="btn btn-sm btn-secondary" data-action="authorize" data-id="${escAttr(item.channel_id)}">提前授权</button>`;
    }
    return `<div class="auth-actions">
      <span class="auth-reason">${esc(pushability.reason || '当前不可提前授权')}</span>
      <a class="btn btn-sm btn-secondary" href="#/rules">查看规则</a>
    </div>`;
  }

  if (item.state === 'ready_to_authorize' || item.state === 'requires_reauthorization') {
    if (!state.channelAuthConfigured) {
      return `<div class="auth-actions">
        <span class="auth-reason">先配置 NewAPI</span>
        <a class="btn btn-sm btn-secondary" href="#/settings">前往设置</a>
      </div>`;
    }
    const pushability = authorizationPushability(item);
    if (pushability.pushable) {
      const label = item.state === 'requires_reauthorization' ? '重新授权' : '预览并授权';
      const variant = item.state === 'requires_reauthorization' ? 'btn-secondary' : 'btn-primary';
      return `<button type="button" class="btn btn-sm ${variant}" data-action="authorize" data-id="${escAttr(item.channel_id)}">${label}</button>`;
    }
    return `<div class="auth-actions">
      <span class="auth-reason">${esc(pushability.reason || '当前不可推送')}</span>
      <a class="btn btn-sm btn-secondary" href="#/rules">查看规则</a>
    </div>`;
  }

  const revoke = `<button type="button" class="btn btn-sm btn-danger-ghost" data-action="revoke" data-id="${escAttr(item.channel_id)}">撤销授权</button>`;
  const view =
    item.key_mode || item.preauthorize_key_mode
      ? `<button type="button" class="btn btn-sm btn-ghost" data-action="view-auth" data-id="${escAttr(item.channel_id)}">查看授权</button>`
      : '';
  if (item.approved) {
    const pushability = authorizationPushability(item);
    if (!pushability.pushable && item.key_mode && pushability.reason) {
      return `<div class="auth-actions">
        <span class="auth-reason">${esc(pushability.reason)}</span>
        <span class="auth-action-pair">${view}<a class="btn btn-sm btn-ghost" href="#/rules">查看规则</a>${revoke}</span>
      </div>`;
    }
    return `<span class="auth-action-pair">${view}${revoke}</span>`;
  }
  return '<a class="btn btn-sm btn-ghost" href="#/rules">查看规则</a>';
}

function channelPushability(keyMode, matchingKeyCount, meta) {
  const isMultiKey = meta ? meta.is_multi_key : null;

  if (keyMode === 'append') {
    if (isMultiKey === true) return { pushable: true, reason: '' };
    return {
      pushable: false,
      reason: isMultiKey === false ? '单 Key 渠道不支持追加' : '无法确认渠道模式',
    };
  }
  if (keyMode === 'replace') {
    if (isMultiKey === false && Number(matchingKeyCount) > 1) {
      return { pushable: false, reason: '单 Key 渠道不能写入多个 Key' };
    }
    return { pushable: true, reason: '' };
  }
  return { pushable: false, reason: '' };
}

function authorizationPushability(item) {
  const meta = channelById(item.channel_id);
  return channelPushability(item.key_mode, item.matching_key_count, meta);
}

function preauthorizationPushability(item) {
  const meta = channelById(item.channel_id);
  return channelPushability(item.preauthorize_key_mode, 0, meta);
}

function previewChannelPushability(channel) {
  const count = Number.isFinite(Number(channel.matching_key_count))
    ? Number(channel.matching_key_count)
    : (channel.keys || []).length;
  return channelPushability(channel.key_mode, count, channelById(channel.channel_id));
}

function authEnableAllHelp(mode) {
  if (mode === 'append') {
    return '追加的新 Key 默认启用。开启后，推送成功时调用一次“启用全部密钥”，同时恢复渠道内所有旧 Key，包括本服务未管理的 Key。只在这些禁用状态已经过时时开启。';
  }
  return '覆盖写入会替换全部 Key。NewAPI 按位置保存禁用状态，新 Key 会继承旧位置的禁用状态。开启后，推送成功时调用一次“启用全部密钥”，清除这些状态。';
}

function authEnableAllWarning(mode, checked, disabledCount) {
  if (!checked && mode === 'replace' && disabledCount > 0) {
    return warningNotice(['关闭后，新 Key 可能继承禁用状态。']);
  }
  if (checked && mode === 'append' && disabledCount > 0) {
    return warningNotice([
      `将清除 ${formatNumber(disabledCount)} 个禁用状态，包括本服务未管理的 Key。`,
    ]);
  }
  return '';
}

function authEnableAllRow({ mode, checked, disabledCount, singleKey }) {
  const help = authEnableAllHelp(mode);
  const disabled = Boolean(singleKey);
  return `<div class="check-row auth-enable-all${disabled ? ' is-disabled' : ''}">
      <input
        type="checkbox"
        id="auth-enable-all"
        ${checked && !disabled ? 'checked' : ''}
        ${disabled ? 'disabled' : ''}
        aria-describedby="auth-enable-all-desc"
      >
      <label for="auth-enable-all">推送后启用全部密钥</label>
      ${ruleHelpButton(help)}
      ${disabled ? '<span class="auth-enable-all-reason">单 Key 渠道不支持</span>' : ''}
    </div>
    <p id="auth-enable-all-desc" class="sr-only">${esc(help)}</p>
    <div id="auth-enable-all-warning" class="auth-enable-all-warning">${authEnableAllWarning(mode, checked && !disabled, disabledCount)}</div>`;
}

function channelCapabilityParts(meta) {
  if (!channelMetadataFresh() || !meta) return { text: '模式未知', disabled: 0 };
  if (meta.is_multi_key === true) {
    const size = Number(meta.multi_key_size);
    const disabled = Math.max(0, Number(meta.disabled_key_count) || 0);
    const text =
      Number.isFinite(size) && size > 0 ? `多 Key · ${formatNumber(size)} 个 Key` : '多 Key';
    return { text, disabled };
  }
  if (meta.is_multi_key === false) return { text: '单 Key', disabled: 0 };
  return { text: '模式未知', disabled: 0 };
}

function channelCapabilityLabel(meta) {
  const { text, disabled } = channelCapabilityParts(meta);
  return disabled > 0 ? `${text} · ${formatNumber(disabled)} 禁用` : text;
}

function channelCapabilityHtml(meta) {
  const { text, disabled } = channelCapabilityParts(meta);
  return disabled > 0
    ? `${esc(text)} · <span class="key-disabled-count">${formatNumber(disabled)} 禁用</span>`
    : esc(text);
}

function keyModeChip(mode) {
  if (mode === 'replace') return '<span class="mode-label mode-replace">覆盖</span>';
  if (mode === 'append') return '<span class="mode-label mode-append">追加</span>';
  return '<span class="muted">—</span>';
}

function authStatusChip(stateName) {
  const meta = AUTH_STATES[stateName];
  if (!meta) return '<span class="auth-status auth-status-unknown">状态未知</span>';
  return `<span class="auth-status ${meta.chip}">${esc(meta.label)}</span>`;
}

function authFilterCounts(items) {
  const summary = state.channelAuthSummary || {};
  return {
    all: items.length,
    ready_to_authorize: summary.ready_to_authorize || 0,
    waiting_for_keys: summary.waiting_for_keys || 0,
    requires_reauthorization: summary.requires_reauthorization || 0,
    approved: summary.approved_total || 0,
    rules_disabled: summary.rules_disabled || 0,
  };
}

function updateAuthTabs(items) {
  const tabs = $$('#channel-auth-tabs [data-auth-filter]');
  if (!tabs.length) return;
  const counts = state.channelAuthError ? null : authFilterCounts(items);
  tabs.forEach((tab) => {
    const filter = tab.dataset.authFilter;
    const count = tab.querySelector('.auth-tab-count');
    if (count) count.textContent = counts ? formatNumber(counts[filter] || 0) : '—';
    const active = filter === state.channelAuthFilter;
    tab.classList.toggle('is-active', active);
    tab.setAttribute('aria-pressed', String(active));
    tab.disabled = Boolean(state.channelAuthError);
  });
}

function updateChannelAuthBadge() {
  const badge = $('#channel-auth-badge');
  if (!badge) return;
  const summary = state.channelAuthSummary;
  let count = 0;
  if (state.channelAuthLoaded && !state.channelAuthError && summary) {
    count = Number(summary.actionable_total) || 0;
    if (channelMetadataFresh()) {
      for (const item of state.channelAuth.values()) {
        if (
          item.state !== 'ready_to_authorize' &&
          item.state !== 'requires_reauthorization'
        ) {
          continue;
        }
        if (!authorizationPushability(item).pushable) count -= 1;
      }
    }
    count = Math.max(0, count);
  }
  badge.textContent = String(count);
  badge.hidden = count === 0;
  if (count > 0) {
    badge.setAttribute('aria-label', `${count} 个渠道待处理`);
    badge.title = `${count} 个渠道待处理`;
  } else {
    badge.removeAttribute('aria-label');
    badge.removeAttribute('title');
  }
}

function handleChannelsTableClick(event) {
  const button = event.target.closest('button[data-action]');
  if (!button) return;
  const channelId = Number(button.dataset.id);
  if (!Number.isFinite(channelId) || channelId <= 0) return;
  if (button.dataset.action === 'authorize') {
    openChannelAuth(channelId);
  } else if (button.dataset.action === 'view-auth') {
    openChannelAuth(channelId, true);
  } else if (button.dataset.action === 'revoke') {
    revokeChannelAuth(channelId);
  }
}

async function revokeChannelAuth(channelId) {
  const confirmed = await confirmAction({
    title: `撤销渠道 #${channelId} 的授权？`,
    message: '撤销后，定时推送会跳过这个渠道，直到你再次授权。渠道中的 Key 不会被删除。',
    confirmLabel: '撤销授权',
    danger: true,
  });
  if (!confirmed) return;
  try {
    await adminApi(`/channels/${channelId}/approval`, { method: 'DELETE' });
  } catch (err) {
    toast(err.message, 'error');
    return;
  }

  let refreshFailed = false;
  try {
    await loadAuthorizations(state.viewSeq, true);
  } catch (err) {
    if (err instanceof ApiError && err.status === 401) return;
    refreshFailed = true;
  }
  await loadStatsQuietly();
  if (state.view === 'rules') renderRules();
  const revoked = `渠道 #${channelId} 的授权已撤销。`;
  toast(
    refreshFailed ? `${revoked} 但刷新失败，页面可能不是最新。请手动刷新。` : revoked,
    'warning',
  );
}

async function openChannelAuth(channelId, editApproval = false) {
  let preview;
  try {
    preview = await adminApi('/push/preview');
  } catch (err) {
    toast(err.message, 'error');
    return;
  }
  const item = state.channelAuth.get(channelId) || null;
  const editingApproval = Boolean(editApproval && item && item.approved);
  const previewChannel = (preview.channels || []).find((entry) => entry.channel_id === channelId);
  const preauthorization = !previewChannel;
  const mode = previewChannel
    ? previewChannel.key_mode
    : item && (item.preauthorize_key_mode || (editingApproval ? item.approved_key_mode : null));
  if (!mode) {
    openModal({
      title: `渠道 #${channelId} 没有启用规则`,
      body: `<div class="empty-state"><svg class="icon" aria-hidden="true"><use href="#i-route"></use></svg><h3>没有启用规则</h3><p>请先添加并启用指向这个渠道的规则，然后授权。</p></div>`,
      actions: [
        { label: '关闭', variant: 'ghost' },
        {
          label: '查看规则',
          variant: 'secondary',
          onClick: () => {
            location.hash = '#/rules';
            return true;
          },
        },
      ],
    });
    return;
  }

  const meta = state.channelMetaLoaded ? state.channelMeta.get(channelId) : null;
  const disabledCount = Math.max(0, Number(meta && meta.disabled_key_count) || 0);
  const singleKey = Boolean(meta && meta.is_multi_key === false);
  const defaultEnableAll = mode === 'replace';
  const storedEnableAll = previewChannel
    ? previewChannel.enable_all_after_push
    : item && item.enable_all_after_push;
  const enableAllChecked =
    typeof storedEnableAll === 'boolean' ? storedEnableAll : defaultEnableAll;
  const host = (preview.host || '').trim();
  const hostMissing = !state.channelAuthConfigured || !host;
  const enabledRules = (item ? item.rules || [] : []).filter((rule) => rule.enabled);
  const warningBlocks = [];
  if (!editingApproval) {
    if (preauthorization) {
      warningBlocks.push(PREAUTH_WARNINGS[mode] || PREAUTH_WARNINGS.replace);
    } else {
      if (mode === 'replace') {
        warningBlocks.push(AUTH_WARNINGS.replace);
        if (enabledRules.some((rule) => rule.key_mode === 'append')) {
          warningBlocks.push(AUTH_WARNINGS.coverPriority);
        }
      }
      if (mode === 'append') warningBlocks.push(AUTH_WARNINGS.append);
      if (previewChannel.requires_reauthorization) {
        warningBlocks.push(AUTH_WARNINGS.reauthorization);
      }
    }
  }

  const ruleItems = enabledRules
    .map(
      (rule) =>
        `<li><span class="mono">${esc(rule.subscription)} / ${esc(rule.model)}</span>${keyModeChip(rule.key_mode)}</li>`,
    )
    .join('');
  const keys = previewChannel ? previewChannel.keys || [] : [];
  const visible = keys.slice(0, 5);
  const more = keys.length - visible.length;
  const keyItems = visible.map(previewKeyItem).join('');

  const body = `<div class="notice notice-info">
      <svg class="icon" aria-hidden="true"><use href="#i-shield"></use></svg>
      <p><strong>${
        editingApproval
          ? '修改授权设置不会立即推送。'
          : preauthorization
            ? '提前授权后，服务可以在后续推送中写入这个渠道的 Key。'
            : '授权后，服务可以在推送中写入这个渠道的 Key。'
      }</strong>授权按 Host + 渠道记录，长期有效，直到撤销或 Host 变更。${
        editingApproval ? '' : '授权不会立即推送。'
      }</p>
    </div>
    ${
      hostMissing
        ? `<div class="notice notice-warning">
            <svg class="icon" aria-hidden="true"><use href="#i-alert"></use></svg>
            <p><strong>先配置 NewAPI。</strong>请到设置页填写 NewAPI Host 与推送令牌，然后重新打开授权。</p>
          </div>`
        : ''
    }
    <dl class="mini-list auth-scope-list">
      <div><dt>${editingApproval ? '授权方式' : preauthorization ? '预授权方式' : '当前写入方式'}</dt><dd>${keyModeChip(mode)}</dd></div>
      ${item && item.approved_key_mode ? `<div><dt>已授权方式</dt><dd>${keyModeChip(item.approved_key_mode)}</dd></div>` : ''}
      <div><dt>渠道 Key 状态</dt><dd>${channelCapabilityHtml(meta)}</dd></div>
      <div><dt>授权范围</dt><dd class="mono">${esc(host || '未配置')} + 渠道 #${esc(channelId)}</dd></div>
    </dl>
    ${authEnableAllRow({ mode, checked: enableAllChecked, disabledCount, singleKey })}
    ${warningBlocks.map(warningNotice).join('')}
    <h3 class="section-title">启用规则</h3>
    ${
      enabledRules.length
        ? `<ul class="auth-rule-list">${ruleItems}</ul>`
        : '<p class="modal-help">没有启用的规则。</p>'
    }
    <h3 class="section-title">${preauthorization ? '匹配 Key' : '写入 Key'}（${formatNumber(keys.length)} 个）${
      previewChannel && channelLedgerText(previewChannel)
        ? ruleHelpButton(channelLedgerText(previewChannel))
        : ''
    }</h3>
    ${
      keys.length
        ? `<div class="preview-channel">
            <div class="preview-channel-head">
              <strong>渠道 #${esc(channelId)}</strong>
              <span class="badge badge-info">${formatNumber(keys.length)} 个 Key</span>
            </div>
            <ul class="preview-keys">
              ${keyItems}
              ${more > 0 ? `<li class="muted">另有 ${formatNumber(more)} 个 Key…</li>` : ''}
            </ul>
          </div>`
        : '<p class="modal-help">没有匹配 Key。可以提前授权，Key 到达后自动参与推送。</p>'
    }`;

  const actions = [{ label: '取消', variant: 'ghost' }];
  if (!hostMissing) {
    actions.push({
      label: editingApproval
        ? '保存'
        : preauthorization
          ? '提前授权'
          : previewChannel.requires_reauthorization
            ? '重新授权'
            : '授权渠道',
      variant: 'primary',
      onClick: async () => {
        const enableAllInput = $('#auth-enable-all');
        const payload = { expected_host: host, expected_key_mode: mode };
        if (enableAllInput && !enableAllInput.disabled) {
          payload.enable_all_after_push = enableAllInput.checked;
        }
        try {
          await adminApi(`/channels/${channelId}/approval`, {
            method: 'PUT',
            body: payload,
          });
        } catch (err) {
          const stale =
            err instanceof ApiError &&
            err.status === 409 &&
            (err.code === 'host_changed' || err.code === 'key_mode_changed');
          const notInPlan =
            err instanceof ApiError && err.status === 409 && err.code === 'channel_not_in_plan';
          if (stale || notInPlan) {
            closeModal();
            toast('渠道状态已变化，请重新预览并授权。', 'warning');
            await loadAuthorizations().catch(() => {});
            await loadStatsQuietly();
            if (state.view === 'rules') renderRules();
            return false;
          }
          toast(err.message, 'error');
          return false;
        }

        let refreshFailed = false;
        try {
          await loadAuthorizations(state.viewSeq, true);
        } catch (err) {
          if (err instanceof ApiError && err.status === 401) return true;
          refreshFailed = true;
        }
        await loadStatsQuietly();
        if (state.view === 'rules') renderRules();
        const saved = editingApproval
          ? `渠道 #${channelId} 授权设置已保存。`
          : preauthorization
            ? `渠道 #${channelId} 已提前授权。`
            : previewChannel.requires_reauthorization
              ? `渠道 #${channelId} 已重新授权。`
              : `渠道 #${channelId} 已授权。`;
        toast(
          refreshFailed ? `${saved} 但刷新失败，页面可能不是最新。请手动刷新。` : saved,
          refreshFailed ? 'warning' : 'success',
        );
        return true;
      },
    });
  }

  const channelName = meta && meta.name ? ` · ${meta.name}` : '';
  openModal({
    title: editingApproval
      ? `渠道 #${channelId}${channelName} 授权设置`
      : preauthorization
        ? `渠道 #${channelId} 提前授权`
        : `渠道 #${channelId}${channelName} 授权`,
    body,
    actions,
  });
  const enableAllInput = $('#auth-enable-all');
  if (enableAllInput) {
    enableAllInput.addEventListener('change', () => {
      const warning = $('#auth-enable-all-warning');
      if (warning) {
        warning.innerHTML = authEnableAllWarning(
          mode,
          enableAllInput.checked,
          disabledCount,
        );
      }
    });
  }
}

/* ---------- Push preview and trigger ---------- */

function keyModeText(mode) {
  if (mode === 'replace') return '覆盖';
  if (mode === 'append') return '追加';
  return '未知';
}

function channelSubscriptionCounts(item) {
  const replace = Number(item.replace_key_count) || 0;
  const append = Number(item.append_key_count) || 0;
  return `覆盖 ${formatNumber(replace)} + 追加 ${formatNumber(append)}`;
}

function channelLedgerText(item, compact = false) {
  if (!item || !item.key_mode) return '';
  const replace = Number(item.replace_key_count) || 0;
  const append = Number(item.append_key_count) || 0;
  const matching = Number.isFinite(Number(item.matching_key_count))
    ? Number(item.matching_key_count)
    : 0;
  const duplicate = Math.max(0, replace + append - matching);
  const equation = `覆盖命中 ${formatNumber(replace)} + 追加命中 ${formatNumber(append)} → 写入 ${formatNumber(matching)}`;
  if (compact) return equation;
  const duplicateNote = duplicate > 0 ? `（去重 ${formatNumber(duplicate)}）` : '';
  const outcome =
    item.key_mode === 'replace'
      ? '方式：覆盖。名单外的旧 Key 将删除。'
      : '方式：追加。旧 Key 保留。';
  return `${equation}${duplicateNote}。${outcome}`;
}

const PUSH_APPEND_WARNING = [
  '当前写入方式：追加',
  '本渠道没有覆盖规则命中，本次只追加。',
  '只添加 Key，不删除旧 Key。',
  '已作废的 Key 仍会保留在渠道中。',
  '需要清理时，请让本渠道出现覆盖命中，或在 NewAPI 中手动处理。',
];

function previewTotals(channels) {
  return channels.reduce(
    (totals, channel) => {
      const replace = Number(channel.replace_key_count) || 0;
      const append = Number(channel.append_key_count) || 0;
      const write = Number.isFinite(Number(channel.matching_key_count))
        ? Number(channel.matching_key_count)
        : (channel.keys || []).length;
      totals.replace += replace;
      totals.append += append;
      totals.write += write;
      totals.duplicate += Math.max(0, replace + append - write);
      return totals;
    },
    { replace: 0, append: 0, write: 0, duplicate: 0 },
  );
}

function previewKeyItem(key) {
  const models =
    Array.isArray(key.models) && key.models.length ? key.models : key.model ? [key.model] : [];
  const modelList = models.length
    ? `<span class="model-list preview-key-models">${models
        .map((model) => `<span class="mono">${esc(model)}</span>`)
        .join('')}</span>`
    : '';
  return `<li class="preview-key-item">
    <span class="preview-key-ident">
      <strong>${esc(key.subscription || '—')}</strong>
      ${modelList}
    </span>
    <code class="preview-key-mask">${esc(maskKey(key.key))}</code>
  </li>`;
}

function wildcardMatch(pattern, value) {
  const p = Array.from(pattern);
  const v = Array.from(value);
  let pi = 0;
  let vi = 0;
  let star = -1;
  let mark = 0;
  while (vi < v.length) {
    if (pi < p.length && p[pi] === v[vi]) {
      pi += 1;
      vi += 1;
    } else if (pi < p.length && p[pi] === '*') {
      star = pi;
      pi += 1;
      mark = vi;
    } else if (star !== -1) {
      pi = star + 1;
      mark += 1;
      vi = mark;
    } else {
      return false;
    }
  }
  while (pi < p.length && p[pi] === '*') pi += 1;
  return pi === p.length;
}

function ruleMatchesKey(rule, key) {
  if (!rule.enabled) return false;
  const models = key.models && key.models.length ? key.models : [key.model];
  return (
    wildcardMatch(rule.subscription, key.subscription) &&
    models.some((model) => wildcardMatch(rule.model, model))
  );
}

function matchedRulesForChannel(channel, rules) {
  const found = new Map();
  for (const rule of rules) {
    if (rule.channel_id !== channel.channel_id || !rule.enabled) continue;
    if ((channel.keys || []).some((key) => ruleMatchesKey(rule, key))) {
      found.set(rule.id, rule);
    }
  }
  return Array.from(found.values());
}

function previewRuleRow(rule) {
  return `<li class="preview-rule">
    <span class="preview-rule-id">#${rule.id}</span>
    <span class="preview-rule-pattern"><span class="mono">${esc(rule.subscription)}</span><span class="rule-mapping-arrow" aria-hidden="true">→</span><span class="mono">${esc(rule.model)}</span></span>
    ${keyModeChip(rule.key_mode)}
  </li>`;
}

function previewEquation(channel) {
  const replace = Number(channel.replace_key_count) || 0;
  const append = Number(channel.append_key_count) || 0;
  const write = Number.isFinite(Number(channel.matching_key_count))
    ? Number(channel.matching_key_count)
    : (channel.keys || []).length;
  const duplicate = Math.max(0, replace + append - write);
  return `覆盖命中 ${formatNumber(replace)} + 追加命中 ${formatNumber(append)} → 写入 ${formatNumber(write)}${
    duplicate > 0 ? `（去重 ${formatNumber(duplicate)}）` : ''
  }`;
}

function previewChannelCard(channel, rules = []) {
  const keys = channel.keys || [];
  const visible = keys.slice(0, 8);
  const remaining = keys.slice(visible.length);
  const name = channelDisplayName(channel.channel_id);
  const nameSuffix = name ? ` · ${esc(name)}` : '';
  const matchedRules = rules.length
    ? `<div class="preview-rules">
        <span class="preview-label">命中规则</span>
        <ul class="preview-rule-list">${rules.map(previewRuleRow).join('')}</ul>
      </div>`
    : '';
  const keyList = keys.length
    ? `<ul class="preview-keys">${visible.map(previewKeyItem).join('')}</ul>
      ${
        remaining.length
          ? `<details class="preview-more">
              <summary>展开其余 ${formatNumber(remaining.length)} 个 Key，共 ${formatNumber(keys.length)} 个</summary>
              <ul class="preview-keys">${remaining.map(previewKeyItem).join('')}</ul>
            </details>`
          : ''
      }`
    : '<p class="preview-group-empty">没有匹配 Key。</p>';
  const modeNote = channel.key_mode
    ? `<p class="preview-mode-outcome">${
        channel.key_mode === 'replace'
          ? '覆盖写入会删除名单外旧 Key。'
          : '追加写入会保留旧 Key。'
      }</p>`
    : '';
  return `<article class="preview-channel" aria-label="渠道 #${channel.channel_id}">
    <div class="preview-channel-head">
      <div class="preview-channel-title">
        <strong>#${channel.channel_id}${nameSuffix}</strong>
        ${keyModeChip(channel.key_mode)}
      </div>
      <div class="preview-channel-actions">
        <span class="preview-key-count">${formatNumber(keys.length)} 个 Key</span>
      </div>
    </div>
    <div class="preview-channel-body">
      ${matchedRules}
      <div class="preview-content">
        <div class="preview-content-head">
          <span class="preview-label">推送内容</span>
          <span class="preview-equation">${esc(previewEquation(channel))}</span>
        </div>
        ${keyList}
      </div>
      ${modeNote}
    </div>
  </article>`;
}

function previewSkipRow(channel, reason, authLabel = '') {
  const name = channelDisplayName(channel.channel_id);
  const nameSuffix = name ? ` · ${esc(name)}` : '';
  const keys = (channel.keys || []).length;
  const action = authLabel
    ? `<button type="button" class="btn btn-sm btn-secondary" data-preview-auth="${channel.channel_id}">${authLabel}</button>`
    : '';
  return `<div class="preview-skip-row">
    <div class="preview-skip-channel">
      <span class="preview-skip-title"><strong>#${channel.channel_id}${nameSuffix}</strong>${keyModeChip(channel.key_mode)}</span>
      <span>${esc(reason)} · ${formatNumber(keys)} 个 Key</span>
    </div>
    ${action}
  </div>`;
}

function previewSkippedSection({
  skipChannels,
  reauthChannels,
  unpushableChannels,
  unmatched,
  open,
}) {
  const parts = [];
  if (skipChannels.length) parts.push(`待授权 ${formatNumber(skipChannels.length)}`);
  if (reauthChannels.length) parts.push(`需重新授权 ${formatNumber(reauthChannels.length)}`);
  if (unpushableChannels.length) parts.push(`不可推送 ${formatNumber(unpushableChannels.length)}`);
  if (unmatched.length) parts.push(`未匹配 ${formatNumber(unmatched.length)}`);
  if (!parts.length) return '';
  const skippedRows = [
    ...skipChannels.map((channel) => previewSkipRow(channel, '待授权', '去授权')),
    ...reauthChannels.map((channel) => previewSkipRow(channel, '需重新授权', '重新授权')),
    ...unpushableChannels.map((channel) =>
      previewSkipRow(channel, previewChannelPushability(channel).reason),
    ),
  ].join('');
  const hasUnmatched = unmatched.length > 0;
  const summaryText = skippedRows
    ? hasUnmatched
      ? `未推送与未匹配（${parts.join(' · ')}）`
      : `未推送渠道（${parts.join(' · ')}）`
    : `未匹配 Key（${formatNumber(unmatched.length)} 个），不会写入`;
  const unmatchedList = hasUnmatched
    ? `<ul class="preview-keys">${unmatched.map(previewKeyItem).join('')}</ul>`
    : '';
  const unmatchedBlock = hasUnmatched
    ? skippedRows
      ? `<section class="preview-unmatched" aria-label="未匹配 Key">
          <div class="preview-unmatched-head">
            <strong>未匹配 Key（${formatNumber(unmatched.length)} 个）</strong>
            <span>没有规则命中，不会写入</span>
          </div>
          ${unmatchedList}
        </section>`
      : unmatchedList
    : '';
  return `<details class="preview-skipped"${open ? ' open' : ''}>
    <summary>${summaryText}</summary>
    <div class="preview-skipped-body">
      ${skippedRows ? `<div class="preview-skip-list">${skippedRows}</div>` : ''}
      ${unmatchedBlock}
    </div>
  </details>`;
}

async function refreshAfterPush() {
  await loadStatsQuietly();
  try {
    if (state.view === 'runs') await loadRuns(state.viewSeq);
    else if (state.view === 'overview') await loadOverview(state.viewSeq);
    else if (state.view === 'rules') await loadRules(state.viewSeq);
    else if (state.view === 'channels') await loadAuthorizations();
    else if (state.view === 'settings') await loadSettings(state.viewSeq);
  } catch {
    /* The push already completed. A refresh failure must not change its result. */
  }
  if (state.view !== 'rules' && state.view !== 'channels') {
    loadAuthorizations().catch(() => {});
  }
}

function pushResultToast(run, unapprovedCount) {
  if (run.status === 'skipped') {
    toast('推送已跳过：没有写入任何渠道。', 'warning');
    return;
  }
  const parts = [
    `${formatNumber(run.channels_ok)} 个渠道成功`,
    `${formatNumber(run.channels_failed)} 个失败`,
  ];
  if (unapprovedCount > 0) {
    parts.push(`${formatNumber(unapprovedCount)} 个未授权渠道已跳过`);
  }
  const detail = parts.join('，');
  if (run.status === 'success') {
    toast(`推送完成：${detail}。`, 'success');
  } else if (run.status === 'partial') {
    toast(`部分完成：${detail}。`, 'warning');
  } else {
    toast(`推送失败：${detail}。`, 'error');
  }
}

async function openPushPreview({ allowPush = true } = {}) {
  let preview;
  let rules = [];
  try {
    const [previewResult, rulesResult] = await Promise.all([
      adminApi('/push/preview'),
      adminApi('/rules').catch(() => null),
    ]);
    preview = previewResult;
    rules = rulesResult && Array.isArray(rulesResult.items) ? rulesResult.items : [];
  } catch (err) {
    toast(err.message, 'error');
    return;
  }
  const channels = preview.channels || [];
  if (!channels.length) {
    openModal({
      title: '没有可推送的 Key',
      body: `<div class="empty-state"><svg class="icon" aria-hidden="true"><use href="#i-route"></use></svg><h3>没有匹配结果</h3><p>没有有效 Key 匹配已启用规则。请先上报 Key 或检查规则。</p></div>
        <dl class="mini-list">
          <div><dt>有效 Key</dt><dd>${formatNumber(preview.total_active_keys)}</dd></div>
          <div><dt>未匹配</dt><dd>${formatNumber((preview.unmatched || []).length)}</dd></div>
        </dl>`,
      actions: [{ label: '关闭', variant: 'secondary' }],
    });
    return;
  }

  const pushChannels = [];
  const skipChannels = [];
  const reauthChannels = [];
  const unpushableChannels = [];
  for (const channel of channels) {
    if (!previewChannelPushability(channel).pushable) {
      unpushableChannels.push(channel);
    } else if (channel.requires_reauthorization) {
      reauthChannels.push(channel);
    } else if (channel.approved) {
      pushChannels.push(channel);
    } else {
      skipChannels.push(channel);
    }
  }

  const pushReplace = pushChannels.some((channel) => channel.key_mode === 'replace');
  const pushAppend = pushChannels.some((channel) => channel.key_mode === 'append');
  const warningBlocks = [];
  if (pushReplace) warningBlocks.push(AUTH_WARNINGS.coverPriority);
  if (pushAppend) {
    warningBlocks.push(pushReplace ? AUTH_WARNINGS.appendCleanup : PUSH_APPEND_WARNING);
  }

  const pushTotals = previewTotals(pushChannels);
  const unmatched = preview.unmatched || [];

  const body = `<div class="preview-decision">
    <div>
      <span class="preview-label">本次推送</span>
      <p class="preview-decision-main">${
        pushChannels.length
          ? `写入 <strong>${formatNumber(pushChannels.length)}</strong> 个渠道，<strong>${formatNumber(pushTotals.write)}</strong> 个 Key`
          : '没有可推送渠道'
      }</p>
    </div>
    <div class="preview-decision-meta">
      <span>有效 Key ${formatNumber(preview.total_active_keys)}</span>
      <span>涉及渠道 ${formatNumber(channels.length)}</span>
      ${pushTotals.replace ? `<span>覆盖 ${formatNumber(pushTotals.replace)}</span>` : ''}
      ${pushTotals.append ? `<span>追加 ${formatNumber(pushTotals.append)}</span>` : ''}
      ${pushTotals.duplicate ? `<span>去重 ${formatNumber(pushTotals.duplicate)}</span>` : ''}
      ${allowPush ? '' : '<span class="preview-readonly">只读预览，不会写入</span>'}
    </div>
  </div>
    ${
      pushChannels.length
        ? `<section class="preview-group" aria-label="可推送渠道">
            <div class="preview-group-head">
              <strong>可推送渠道</strong>
            </div>
            <div class="preview-group-list">${pushChannels
              .map((channel) => previewChannelCard(channel, matchedRulesForChannel(channel, rules)))
              .join('')}</div>
          </section>`
        : '<div class="notice notice-info"><svg class="icon" aria-hidden="true"><use href="#i-info"></use></svg><p>没有可推送渠道。请先处理待授权、需重新授权或不可推送的渠道。</p></div>'
    }
    ${
      warningBlocks.length
        ? `<details class="preview-notes">
            <summary>写入说明</summary>
            <div class="preview-notes-body">${warningBlocks.map(warningNotice).join('')}</div>
          </details>`
        : ''
    }
    ${previewSkippedSection({
      skipChannels,
      reauthChannels,
      unpushableChannels,
      unmatched,
      open: pushChannels.length === 0,
    })}`;

  const actions = [
    { label: allowPush ? '取消' : '关闭', variant: allowPush ? 'ghost' : 'secondary' },
  ];
  if (allowPush) {
    actions.push({
      label: pushChannels.length
        ? `推送 ${formatNumber(pushChannels.length)} 个渠道`
        : '推送',
      variant: 'primary',
      disabled: pushChannels.length === 0,
      onClick: async () => {
        try {
          const result = await adminApi('/push', { method: 'POST' });
          const run = result.run || {};
          const unapprovedCount = (result.unapproved_channel_ids || []).length;
          pushResultToast(run, unapprovedCount);
          await refreshAfterPush();
          if (run.status === 'partial' || run.status === 'failed') {
            window.setTimeout(() => openRunDetail(run.id), 250);
          }
          return true;
        } catch (err) {
          toast(err.message, 'error');
          return false;
        }
      },
    });
  }

  openModal({
    title: allowPush ? '推送预览' : '推送前核对',
    body,
    actions,
  });
}

function startPushFlow() {
  return openPushPreview({ allowPush: true });
}

function previewPush() {
  return openPushPreview({ allowPush: false });
}

/* ---------- Modal, confirm, toast ---------- */

function openModal({
  title,
  body,
  actions = [],
  onClose = null,
  footer = null,
  wide = false,
  closeGuard = null,
}) {
  hideHelpTooltip();
  const dialog = $('#modal');
  state.modalOnClose = onClose;
  state.modalCloseGuard = closeGuard;
  if (!dialog.open) {
    state.modalReturnFocus = document.activeElement;
  }
  dialog.classList.toggle('modal-wide', wide);
  $('#modal-title').textContent = title;
  $('#modal-body').innerHTML = body;
  $('#modal-body').removeAttribute('aria-busy');
  const footerEl = $('#modal-actions');
  footerEl.innerHTML = '';
  footerEl.classList.toggle('modal-actions-split', footer !== null);

  if (footer !== null) {
    footerEl.innerHTML = footer;
  } else {
    const list = actions.length ? actions : [{ label: '关闭', variant: 'secondary' }];
    list.forEach((action) => {
      const button = document.createElement('button');
      button.type = 'button';
      button.className = `btn btn-${action.variant || 'secondary'}`;
      button.textContent = action.label;
      if (action.disabled) button.disabled = true;
      button.addEventListener('click', async () => {
        if (action.onClick) {
          setBusy(button, true);
          try {
            const result = await action.onClick();
            if (result === false) return;
          } catch (err) {
            toast(err.message || '操作失败。', 'error');
            return;
          } finally {
            setBusy(button, false);
          }
        }
        closeModal();
      });
      footerEl.append(button);
    });
  }

  if (!dialog.open) dialog.showModal();
  window.setTimeout(() => {
    const focusable =
      $('#modal-body').querySelector(
        'input:not([type="hidden"]):not([disabled]), select:not([disabled]), textarea:not([disabled]), button:not([disabled]):not(.field-help)',
      ) || dialog.querySelector('[data-modal-close]');
    if (focusable) focusable.focus();
  }, 30);
}

function closeModal({ force = false } = {}) {
  if (!force && state.modalCloseGuard && !state.modalCloseGuard()) return;
  const dialog = $('#modal');
  if (dialog.open) dialog.close();
}

function onModalClosed() {
  hideHelpTooltip();
  state.modalCloseGuard = null;
  $('#modal').classList.remove('modal-wide');
  $('#modal-actions').classList.remove('modal-actions-split');
  $('#modal-body').removeAttribute('aria-busy');
  const resolve = state.modalOnClose;
  state.modalOnClose = null;
  if (resolve) resolve();
  const target = state.modalReturnFocus;
  state.modalReturnFocus = null;
  if (target && typeof target.focus === 'function') {
    window.setTimeout(() => target.focus(), 0);
  }
}

function confirmAction({ title, message, confirmLabel = '确认', danger = false }) {
  return new Promise((resolve) => {
    let settled = false;
    const finish = (value) => {
      if (settled) return;
      settled = true;
      resolve(value);
    };
    openModal({
      title,
      body: `<div class="confirm-copy"><p>${message}</p><p class="modal-help">此操作立即生效。</p></div>`,
      actions: [
        { label: '取消', variant: 'ghost', onClick: () => finish(false) },
        {
          label: confirmLabel,
          variant: danger ? 'danger' : 'primary',
          onClick: () => finish(true),
        },
      ],
      onClose: () => finish(false),
    });
  });
}

function toast(message, type = 'success', timeout = 4200) {
  const container = $('#toasts');
  const node = document.createElement('div');
  node.className = `toast${type === 'error' ? ' is-error' : type === 'warning' ? ' is-warning' : ''}`;
  node.setAttribute('role', type === 'error' ? 'alert' : 'status');

  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('class', 'icon');
  svg.setAttribute('aria-hidden', 'true');
  const use = document.createElementNS('http://www.w3.org/2000/svg', 'use');
  use.setAttribute(
    'href',
    type === 'error' ? '#i-alert' : type === 'warning' ? '#i-alert' : '#i-check',
  );
  svg.append(use);
  const span = document.createElement('span');
  span.textContent = message;
  node.append(svg, span);
  container.append(node);

  window.setTimeout(() => {
    node.classList.add('is-leaving');
    window.setTimeout(() => node.remove(), 200);
  }, timeout);
}

/* ---------- Helpers ---------- */

function setBusy(button, busy) {
  if (!button) return;
  button.classList.toggle('is-busy', busy);
  button.disabled = busy;
}

function setRefreshBusy(button, busy) {
  setBusy(button, busy);
  if (button) button.setAttribute('aria-busy', String(busy));
}

async function runRefresh(button, loader) {
  setRefreshBusy(button, true);
  try {
    await loader();
  } catch (err) {
    if (!(err instanceof ApiError && err.status === 401)) {
      toast(err.message || '刷新失败。', 'error');
    }
  } finally {
    setRefreshBusy(button, false);
  }
}

function setTablePlaceholder(selector, columns) {
  const body = $(selector);
  if (!body) return;
  const scroll = body.closest('.table-scroll');
  if (scroll) scroll.hidden = false;
  body.setAttribute('aria-busy', 'true');
  body.innerHTML = `<tr><td colspan="${columns}" class="table-placeholder"><span class="sr-only" role="status">正在加载数据…</span><span class="skeleton-lines" aria-hidden="true"><span class="skeleton-line"></span><span class="skeleton-line"></span><span class="skeleton-line"></span></span></td></tr>`;
}

function clearTableBusy(selector) {
  const body = $(selector);
  if (body) body.removeAttribute('aria-busy');
}

function clearAllTableBusy() {
  ['#recent-runs-body', '#keys-tbody', '#rules-tbody', '#channels-tbody', '#runs-tbody'].forEach(
    clearTableBusy,
  );
}

async function loadStatsQuietly() {
  try {
    state.stats = await adminApi('/stats');
    renderStats();
    renderBanner();
    updateIngestSnippet();
  } catch {
    /* A toast would duplicate the primary error. */
  }
}

const copyTimers = new WeakMap();

function flashCopied(button) {
  if (!button) return;
  const use = button.querySelector('use');
  if (!use) return;
  window.clearTimeout(copyTimers.get(button));
  const original = use.getAttribute('href') || '#i-copy';
  use.setAttribute('href', '#i-check');
  button.classList.add('is-copied');
  copyTimers.set(
    button,
    window.setTimeout(() => {
      use.setAttribute('href', original);
      button.classList.remove('is-copied');
    }, 1400),
  );
}

async function copyText(text, successMessage, button = null) {
  try {
    if (navigator.clipboard && window.isSecureContext) {
      await navigator.clipboard.writeText(text);
    } else {
      const helper = document.createElement('textarea');
      helper.className = 'clipboard-helper';
      helper.value = text;
      helper.setAttribute('readonly', '');
      document.body.append(helper);
      helper.select();
      document.execCommand('copy');
      helper.remove();
    }
    flashCopied(button);
    toast(successMessage || '已复制。');
  } catch {
    toast('复制失败。请手动选择文本。', 'error');
  }
}

function maskKey(value) {
  if (!value) return '';
  if (value.length <= 10) return `${value.slice(0, 2)}…`;
  return `${value.slice(0, 6)}…${value.slice(-4)}`;
}

function formatNumber(value) {
  return new Intl.NumberFormat('zh-CN').format(Number(value) || 0);
}

function formatDateTime(ms) {
  if (!ms) return '—';
  return new Intl.DateTimeFormat('zh-CN', {
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
    hour12: false,
  }).format(new Date(ms));
}

function relativeTime(ms) {
  if (!ms) return '—';
  const diff = ms - Date.now();
  const abs = Math.abs(diff);
  const units = [
    [86400000, '天'],
    [3600000, '小时'],
    [60000, '分钟'],
    [1000, '秒'],
  ];
  for (const [size, label] of units) {
    if (abs >= size) {
      const value = Math.round(abs / size);
      return diff >= 0 ? `${value} ${label}后` : `${value} ${label}前`;
    }
  }
  return '即将';
}

function formatDuration(startMs, endMs) {
  if (!startMs) return '—';
  return formatMillis(Math.max(0, (endMs || Date.now()) - startMs));
}

function formatMillis(ms) {
  const value = Math.max(0, Number(ms) || 0);
  if (value < 1000) return `${value} ms`;
  if (value < 60000) return `${(value / 1000).toFixed(1)} s`;
  const minutes = Math.floor(value / 60000);
  const seconds = Math.round((value % 60000) / 1000);
  return `${minutes} 分 ${seconds} 秒`;
}

function formatUptime(seconds) {
  let remaining = Math.max(0, Number(seconds) || 0);
  const days = Math.floor(remaining / 86400);
  remaining %= 86400;
  const hours = Math.floor(remaining / 3600);
  remaining %= 3600;
  const minutes = Math.floor(remaining / 60);
  if (days > 0) return `${days} 天 ${hours} 小时`;
  if (hours > 0) return `${hours} 小时 ${minutes} 分`;
  return `${minutes} 分`;
}

function runStatusBadge(status) {
  const map = {
    running: ['进行中', 'badge-info badge-running'],
    success: ['成功', 'badge-success'],
    partial: ['部分完成', 'badge-warning'],
    failed: ['失败', 'badge-danger'],
    skipped: ['已跳过', 'badge-neutral'],
  };
  const [label, cls] = map[status] || [status || '未知', 'badge-neutral'];
  const dot = status === 'running' ? '<span class="status-dot" aria-hidden="true"></span>' : '';
  return `<span class="badge ${cls}">${dot}${esc(label)}</span>`;
}

function keyStatusBadge(status) {
  return status === 'active'
    ? '<span class="badge badge-success">有效</span>'
    : '<span class="badge badge-neutral">已作废</span>';
}

function triggerBadge(trigger) {
  return trigger === 'schedule'
    ? '<span class="badge badge-info">定时</span>'
    : '<span class="badge badge-neutral">手动</span>';
}

function esc(value) {
  return String(value ?? '')
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
    .replaceAll("'", '&#39;');
}

function escAttr(value) {
  return esc(value);
}

/* ---------- Static event bindings ---------- */

function bindStaticEvents() {
  $('#login-form').addEventListener('submit', handleLoginSubmit);
  $('#login-toggle').addEventListener('click', toggleLoginPassword);
  $('#login-theme-toggle').addEventListener('click', toggleTheme);
  $('#theme-toggle').addEventListener('click', toggleTheme);
  $('#logout-btn').addEventListener('click', requestLogout);
  $('#settings-logout').addEventListener('click', requestLogout);
  $('#newapi-save').addEventListener('click', saveNewapiSettings);
  $('#newapi-test').addEventListener('click', () => testNewapiConnection());
  $('#newapi-token-toggle').addEventListener('click', toggleNewapiToken);
  $('#retention-save').addEventListener('click', saveRetentionSettings);
  $('#retention-prune').addEventListener('click', pruneRuns);
  $('#collect-settings-enabled').addEventListener('click', toggleCollectSettings);
  const collectAllowNew = $('#collect-settings-allow-new');
  if (collectAllowNew) {
    collectAllowNew.addEventListener('click', toggleCollectAllowNew);
  }
  $('#collect-settings-save').addEventListener('click', saveCollectSettings);
  COLLECT_SETTINGS_RULES.forEach((rule) => {
    const input = $(rule.input);
    if (!input) return;
    input.addEventListener('input', () => {
      input.removeAttribute('aria-invalid');
      const fieldError = $(rule.error);
      if (fieldError) {
        fieldError.textContent = '';
        fieldError.hidden = true;
      }
    });
  });
  const collectDeadlineInput = $('#collect-settings-deadline');
  if (collectDeadlineInput) {
    collectDeadlineInput.addEventListener('input', updateCollectTimingSummary);
  }
  ['#newapi-host', '#newapi-token'].forEach((selector) => {
    $(selector).addEventListener('input', () => {
      clearNewapiTokenError();
      setNewapiTestResult(NEWAPI_TEST_HINT);
    });
  });
  $('#ingest-token-reveal').addEventListener('click', () => {
    state.ingestRevealed = !state.ingestRevealed;
    $('#setting-ingest-token').type = state.ingestRevealed ? 'text' : 'pass' + 'word';
    updateIngestRevealButton();
  });
  $('#ingest-token-copy').addEventListener('click', (event) => {
    if (state.settings && state.settings.ingest_token) {
      copyText(state.settings.ingest_token, '上报令牌已复制。', event.currentTarget);
    }
  });
  $('#ingest-token-rotate').addEventListener('click', rotateIngestToken);
  $('#admin-token-save').addEventListener('click', saveAdminToken);
  $('#admin-token-form').addEventListener('submit', (event) => {
    event.preventDefault();
    saveAdminToken();
  });
  ['#admin-new-token', '#admin-confirm-token'].forEach((selector) => {
    $(selector).addEventListener('input', validateAdminTokenFields);
    $(selector).addEventListener('blur', validateAdminTokenFields);
  });

  $('#quick-push').addEventListener('click', startPushFlow);
  $('#preview-push').addEventListener('click', previewPush);
  $('#rules-preview-push').addEventListener('click', previewPush);
  $('#quick-add-key').addEventListener('click', openAddKeyModal);
  $('#copy-curl-btn').addEventListener('click', (event) =>
    copyText(
      state.ingestCommand || $('#ingest-curl').textContent,
      '上报命令已复制。',
      event.currentTarget,
    ),
  );
  $('#copy-settings-curl-btn').addEventListener('click', (event) =>
    copyText(
      state.ingestCommand || $('#settings-curl').textContent,
      '上报命令已复制。',
      event.currentTarget,
    ),
  );

  $('#keys-add-btn').addEventListener('click', openAddKeyModal);
  $('#keys-import-btn').addEventListener('click', openImportKeysModal);
  $('#keys-export-btn').addEventListener('click', openExportKeysModal);
  $('#keys-refresh').addEventListener('click', () =>
    runRefresh($('#keys-refresh'), () => loadKeys(state.viewSeq, true)),
  );
  $('#keys-status').addEventListener('change', (event) => {
    state.keys.status = event.target.value;
    state.keys.offset = 0;
    loadKeys(state.viewSeq).catch((err) => toast(err.message, 'error'));
  });
  let searchTimer = null;
  $('#keys-search').addEventListener('input', (event) => {
    const value = event.target.value.trim();
    window.clearTimeout(searchTimer);
    searchTimer = window.setTimeout(() => {
      state.keys.q = value;
      state.keys.offset = 0;
      loadKeys(state.viewSeq).catch((err) => toast(err.message, 'error'));
    }, 280);
  });
  $('#keys-prev').addEventListener('click', () => {
    state.keys.offset = Math.max(0, state.keys.offset - state.keys.limit);
    loadKeys(state.viewSeq).catch((err) => toast(err.message, 'error'));
  });
  $('#keys-next').addEventListener('click', () => {
    state.keys.offset += state.keys.limit;
    loadKeys(state.viewSeq).catch((err) => toast(err.message, 'error'));
  });
  $('#keys-tbody').addEventListener('click', handleKeysTableClick);
  $('#keys-tbody').addEventListener('pointerover', handleKeyTooltipEnter);
  $('#keys-tbody').addEventListener('pointerout', handleKeyTooltipLeave);
  window.addEventListener('scroll', hideKeyTooltip, true);
  window.addEventListener('resize', hideKeyTooltip);
  document.addEventListener('pointerdown', hideKeyTooltip, true);
  document.addEventListener('keydown', (event) => {
    if (event.key === 'Escape') hideKeyTooltip();
  });
  document.addEventListener('pointerover', (event) => {
    const help = event.target.closest('.field-help');
    if (help) showHelpTooltip(help);
  });
  document.addEventListener('pointerout', (event) => {
    if (event.pointerType === 'touch') return;
    if (event.target.closest('.field-help')) hideHelpTooltip();
  });
  document.addEventListener('focusin', (event) => {
    const help = event.target.closest('.field-help');
    if (help) showHelpTooltip(help);
  });
  document.addEventListener('focusout', (event) => {
    if (event.target.closest('.field-help')) hideHelpTooltip();
  });
  window.addEventListener('scroll', hideHelpTooltip, true);
  window.addEventListener('resize', hideHelpTooltip);
  document.addEventListener(
    'pointerdown',
    (event) => {
      if (event.target.closest && event.target.closest('.field-help')) return;
      hideHelpTooltip();
    },
    true,
  );
  document.addEventListener('keydown', (event) => {
    if (event.key === 'Escape') hideHelpTooltip();
  });

  $('#rules-add-btn').addEventListener('click', () => openRuleModal());
  $('#rules-refresh').addEventListener('click', () =>
    runRefresh($('#rules-refresh'), () => loadRules(state.viewSeq, true)),
  );
  $('#rules-tbody').addEventListener('click', handleRulesTableClick);

  $('#channels-refresh').addEventListener('click', () =>
    runRefresh($('#channels-refresh'), () => loadAuthorizations(state.viewSeq, true)),
  );
  $('#channel-auth-tabs').addEventListener('click', (event) => {
    const tab = event.target.closest('button[data-auth-filter]');
    if (!tab || tab.disabled) return;
    state.channelAuthFilter = tab.dataset.authFilter;
    renderAuthorizations();
  });
  $('#channels-tbody').addEventListener('click', handleChannelsTableClick);

  $('#schedule-add').addEventListener('click', () => addSchedule(''));
  $('#schedules-save').addEventListener('click', saveSchedules);
  $('#schedules-refresh').addEventListener('click', () =>
    runRefresh($('#schedules-refresh'), () => loadSchedules(state.viewSeq, true)),
  );
  $('#schedules-list').addEventListener('input', (event) => {
    if (event.target.classList.contains('schedule-input')) onScheduleInput();
  });
  $('#schedules-list').addEventListener('click', (event) => {
    const button = event.target.closest('button[data-remove-schedule]');
    if (!button) return;
    const index = Number(button.dataset.removeSchedule);
    const values = readAllScheduleInputs();
    values.splice(index, 1);
    state.schedules = values.filter(Boolean);
    renderSchedules(
      values.map((expression) => ({ expression, error: null, next_run_ms: null })),
      $('#schedules-tz').textContent,
    );
    state.schedulesDirty = true;
    setSchedulesDirty(true);
  });
  $$('[data-preset]').forEach((button) => {
    button.addEventListener('click', () => addSchedule(button.dataset.preset));
  });
  $('#schedules-manual-push').addEventListener('click', startPushFlow);

  $('#runs-refresh').addEventListener('click', () =>
    runRefresh($('#runs-refresh'), () => loadRuns(state.viewSeq, true)),
  );
  $('#runs-tbody').addEventListener('click', handleRunsTableClick);
  $('#runs-prev').addEventListener('click', () => {
    state.runs.offset = Math.max(0, state.runs.offset - state.runs.limit);
    loadRuns(state.viewSeq).catch((err) => toast(err.message, 'error'));
  });
  $('#runs-next').addEventListener('click', () => {
    state.runs.offset += state.runs.limit;
    loadRuns(state.viewSeq).catch((err) => toast(err.message, 'error'));
  });

  $('#modal-body').addEventListener('click', (event) => {
    const button = event.target.closest('button[data-preview-auth]');
    if (!button) return;
    const channelId = Number(button.dataset.previewAuth);
    closeModal();
    if (Number.isFinite(channelId) && channelId > 0) {
      window.setTimeout(() => openChannelAuth(channelId), 0);
    }
  });
  $('#modal').addEventListener('cancel', (event) => {
    if (state.modalCloseGuard && !state.modalCloseGuard()) event.preventDefault();
  });
  $('#modal').addEventListener('close', onModalClosed);
  $('#modal').addEventListener('click', (event) => {
    if (event.target === $('#modal')) closeModal();
  });
  $$('[data-modal-close]').forEach((button) =>
    button.addEventListener('click', closeModal),
  );

  window
    .matchMedia('(prefers-color-scheme: dark)')
    .addEventListener('change', () => updateThemeLabel());
}
