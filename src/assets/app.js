'use strict';

/* NewAPI KeyHub admin console. Vanilla JS, no build step, no external requests. */

const TOKEN_KEY = 'kb_admin_token';
const THEME_KEY = 'kb_theme';
const PAGE_SIZE = 50;
const RUNS_PAGE_SIZE = 20;

const VIEWS = {
  overview: {
    title: '概览',
    subtitle: '服务状态与最近推送。',
  },
  keys: {
    title: 'API Keys',
    subtitle: '来源只保留最新 Key。旧 Key 自动作废并保留记录。',
  },
  rules: {
    title: '推送规则',
    subtitle: '把来源与模型映射到 NewAPI 渠道。',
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
    subtitle: '管理主动采集客户端、令牌与来源。',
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
  const button = $('#theme-toggle');
  if (!button) return;
  const label = effectiveTheme() === 'dark' ? '切换为浅色主题' : '切换为深色主题';
  button.setAttribute('aria-label', label);
  button.title = label;
}

/* ---------- Auth ---------- */

async function verifySession() {
  const response = await fetch('/api/admin/me', {
    headers: { Authorization: `Bearer ${state.token}`, Accept: 'application/json' },
  });
  if (!response.ok) {
    throw new ApiError(response.status, 'unauthorized', '令牌无效或已过期');
  }
  return readJson(response);
}

function showLogin(message = '') {
  const app = $('#app');
  const login = $('#login-view');
  const boot = $('#boot-screen');
  if (boot) boot.hidden = true;
  app.hidden = true;
  login.hidden = false;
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
  if (boot) boot.hidden = true;
  $('#login-view').hidden = true;
  $('#app').hidden = false;
  if (!location.hash.startsWith('#/')) {
    location.hash = '#/overview';
  }
  routeFromHash();
  if (state.view !== 'channels' && state.view !== 'rules') {
    loadAuthorizations().catch(() => {});
  }
}

function logout(message = '') {
  closeModal();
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
  const { method = 'GET', body, auth = true } = options;
  const headers = { Accept: 'application/json' };
  if (auth && state.token) headers.Authorization = `Bearer ${state.token}`;
  if (body !== undefined) headers['Content-Type'] = 'application/json';

  let response;
  try {
    response = await fetch(`/api/admin${path}`, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
  } catch {
    throw new ApiError(0, 'network_error', '网络错误，无法连接服务。');
  }

  if (response.status === 401 && auth) {
    logout('会话已失效，请重新输入管理员令牌。');
    throw new ApiError(401, 'unauthorized', '会话已失效。');
  }
  return parseApiResponse(response);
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
  $('#stat-sources').textContent = '–';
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
  $('#stat-sources').textContent = formatNumber(stats.sources);
  $('#stat-rules').textContent = `${formatNumber(stats.rules_enabled)} / ${formatNumber(stats.rules_total)}`;
  $('#stat-rules-hint').textContent =
    stats.rules_total > 0 ? '启用 / 全部规则' : '来源 + 模型 → 渠道';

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

function shellCommand(origin) {
  return `curl -X POST ${origin}/api/v1/keys \\\n  -H 'Authorization: Bearer <INGEST_TOKEN>' \\\n  -H 'Content-Type: application/json' \\\n  -d '{"key":"sk-...","source":"src","model":["gpt-4o","gpt-4o-mini"]}'`;
}

function updateIngestSnippet() {
  state.ingestCommand = shellCommand(location.origin);
  const display = shellCommand('<origin>');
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
  const { items, total, limit, offset, status, q, revealed } = state.keys;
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
        <td><div class="row-primary"><strong>${esc(item.source)}</strong><small>#${item.id}</small></div></td>
        <td>${modelChips(item.models, item.model)}</td>
        <td>
          <span class="key-value ${isRevealed ? 'is-revealed' : ''}" data-key-display="${item.id}">${esc(keyText)}</span>
          <span class="row-actions">
            <button type="button" class="btn btn-icon btn-ghost btn-sm" data-action="reveal" data-id="${item.id}" aria-label="${isRevealed ? '隐藏 Key' : '显示 Key'}" title="${isRevealed ? '隐藏 Key' : '显示 Key'}">
              <svg class="icon" aria-hidden="true"><use href="#${isRevealed ? 'i-eye-off' : 'i-eye'}"></use></svg>
            </button>
            <button type="button" class="btn btn-icon btn-ghost btn-sm" data-action="copy" data-id="${item.id}" aria-label="复制 Key" title="复制 Key">
              <svg class="icon" aria-hidden="true"><use href="#i-copy"></use></svg>
            </button>
          </span>
        </td>
        <td class="nowrap">${esc(formatDateTime(item.reported_at_ms))}</td>
        <td>${keyStatusBadge(item.status)}</td>
        <td class="cell-actions">
          ${
            status !== 'invalidated' && item.status === 'active'
              ? `<button type="button" class="btn btn-sm btn-danger-ghost" data-action="invalidate" data-id="${item.id}">作废</button>`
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

function handleKeysTableClick(event) {  const button = event.target.closest('button[data-action]');
  if (!button) return;
  const id = Number(button.dataset.id);
  const item = state.keys.items.find((key) => key.id === id);
  if (!item) return;
  const action = button.dataset.action;

  if (action === 'reveal') {
    if (state.keys.revealed.has(id)) state.keys.revealed.delete(id);
    else state.keys.revealed.add(id);
    renderKeys();
    return;
  }
  if (action === 'copy') {
    copyText(item.key, 'Key 已复制。');
    return;
  }
  if (action === 'invalidate') {
    confirmAction({
      title: '作废这个 Key？',
      message: `来源 <strong>${esc(item.source)}</strong> 将可以上报新 Key。本操作不会清空 NewAPI 渠道。`,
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

function openAddKeyModal() {
  const body = `<form id="add-key-form" class="modal-form" novalidate>
    <div class="field">
      <label for="add-key-value">API Key <span class="required">*</span></label>
      <input id="add-key-value" name="key" autocomplete="off" spellcheck="false" placeholder="sk-..." required>
      <p class="field-hint">不能包含换行或控制字符。</p>
    </div>
    <div class="form-row">
      <div class="field">
        <label for="add-key-source">来源 <span class="required">*</span></label>
        <input id="add-key-source" name="source" autocomplete="off" placeholder="例如 github-repo" required>
        <p class="field-hint">来源是身份。区分大小写。同一来源只保留最新 Key。</p>
      </div>
      <div class="field">
        <label for="add-key-model">模型 <span class="required">*</span></label>
        <input id="add-key-model" name="model" autocomplete="off" placeholder="例如 gpt-4o, gpt-4o-mini" required>
        <p class="field-hint">可填多个模型，用逗号分隔。任意一个模型匹配规则即可推送。</p>
      </div>
    </div>
    <p id="add-key-error" class="form-error" role="alert" hidden></p>
    <div class="notice notice-warning">
      <svg class="icon" aria-hidden="true"><use href="#i-alert"></use></svg>
      <p>同一来源上报新 Key 时，旧 Key 立即作废。请确认来源名正确。</p>
    </div>
  </form>`;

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
          const models = form.model.value
            .split(',')
            .map((value) => value.trim())
            .filter(Boolean)
            .filter((value, index, list) => list.indexOf(value) === index);
          const payload = {
            key: form.key.value,
            source: form.source.value,
            model: models.length === 1 ? models[0] : models,
          };
          const error = $('#add-key-error');
          error.hidden = true;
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
            error.textContent = err.message;
            error.hidden = false;
            const field = err.field;
            if (field && form[field]) form[field].focus();
            return false;
          }
        },
      },
    ],
  });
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
        <td><div class="rule-mapping">${ruleChip(rule.source)}<span class="rule-mapping-arrow" aria-hidden="true">→</span>${ruleChip(rule.model)}</div></td>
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

function ruleChip(value) {
  return value === '*'
    ? '<span class="badge badge-info">任意 *</span>'
    : `<span class="mono">${esc(value)}</span>`;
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
      message: `删除后，匹配 <strong>${esc(rule.source)}</strong> / <strong>${esc(rule.model)}</strong> 的 Key 不再进入渠道 <strong>#${rule.channel_id}</strong>。远端已有 Key 不会自动清除。`,
      confirmLabel: '删除规则',
      danger: true,
    }).then(async (confirmed) => {
      if (!confirmed) return;
      try {
        await adminApi(`/rules/${id}`, { method: 'DELETE' });
        toast('规则已删除。');
        await loadRules(state.viewSeq);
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
    adminApi(`/rules/${id}`, {
      method: 'PUT',
      body: {
        source: rule.source,
        model: rule.model,
        channel_id: rule.channel_id,
        enabled: next,
        key_mode: rule.key_mode,
      },
    })
      .then(async () => {
        toast(next ? '规则已启用。' : '规则已停用。');
        await loadRules(state.viewSeq);
        loadStatsQuietly();
      })
      .catch((err) => {
        button.disabled = false;
        toast(err.message, 'error');
      });
  }
}

const RULE_MODE_WARNING = [
  '推送按渠道汇总全部启用规则，然后写入一次。',
  '覆盖是重置触发器：本渠道任一覆盖规则命中 Key 时，整渠道按覆盖写入；追加命中的 Key 也写入。',
  '追加只在没有覆盖命中时保留旧 Key。有覆盖命中时，旧 Key 仍会丢失。',
  '保存规则不会授权渠道。请到“渠道授权”页完成授权。',
];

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
  const channelNotice = metadataFresh
    ? ''
    : `<p class="field-hint">${
        state.channelMetaStale
          ? '渠道列表可能不是最新。请手动输入渠道 ID。'
          : '无法从 NewAPI 读取渠道列表。请手动输入渠道 ID。'
      }</p>`;

  const body = `<form id="rule-form" class="modal-form" novalidate>
    ${editing ? `<input type="hidden" id="rule-id" value="${rule.id}">` : ''}
    <div class="form-row">
      <div class="field">
        <label for="rule-source">来源 <span class="required">*</span></label>
        <input id="rule-source" name="source" autocomplete="off" value="${escAttr(rule ? rule.source : '*')}" placeholder="例如 github-repo 或 gpt*" required>
        <p class="field-hint"><code>*</code> 匹配任意字符。可与文本组合，例如 <code>repo-*</code>。</p>
      </div>
      <div class="field">
        <label for="rule-model">模型 <span class="required">*</span></label>
        <input id="rule-model" name="model" autocomplete="off" value="${escAttr(rule ? rule.model : '*')}" placeholder="例如 gpt-4o 或 gpt*" required>
        <p class="field-hint"><code>*</code> 可与文本组合，例如 <code>gpt*</code>。Key 有多个模型时，任意一个匹配即可。</p>
      </div>
    </div>
    <div class="form-row">
      <div class="field">
        <label for="rule-channel-select">从 NewAPI 选择渠道</label>
        <select id="rule-channel-select" ${metadataFresh && state.channels.length ? '' : 'disabled'}>
          <option value="">手动输入渠道 ID</option>
          ${channelOptions}
        </select>
        ${channelNotice}
      </div>
      <div class="field">
        <label for="rule-channel">渠道 ID <span class="required">*</span></label>
        <input id="rule-channel" name="channel_id" type="number" min="1" step="1" inputmode="numeric" value="${rule ? rule.channel_id : ''}" placeholder="例如 2" required>
        <p class="field-hint" id="rule-channel-capability">模式未知</p>
      </div>
    </div>
    <fieldset class="mode-fieldset" id="rule-mode-fieldset">
      <legend>写入方式 <span class="required">*</span></legend>
      <div class="mode-options">
        <label class="mode-option" id="rule-mode-replace-option">
          <input type="radio" name="key_mode" value="replace" ${initialMode === 'replace' ? 'checked' : ''} required>
          <span class="mode-option-copy">
            <span class="mode-option-title"><strong>覆盖</strong>：本渠道任一启用覆盖规则命中 Key，就整渠道替换；追加命中的 Key 也写入</span>
          </span>
        </label>
        <label class="mode-option" id="rule-mode-append-option">
          <input type="radio" name="key_mode" value="append" ${initialMode === 'append' ? 'checked' : ''} required>
          <span class="mode-option-copy">
            <span class="mode-option-title"><strong>追加</strong>：仅当本渠道无覆盖规则命中时保留旧 Key；有覆盖命中时旧 Key 仍会丢失</span>
            <small class="mode-option-note">单 Key 渠道不可选</small>
            <small class="mode-option-note" id="rule-mode-append-note" hidden></small>
          </span>
        </label>
      </div>
      <div id="rule-mode-preserved" class="notice notice-warning" hidden>
        <svg class="icon" aria-hidden="true"><use href="#i-alert"></use></svg>
        <div class="notice-lines">
          <p><strong>这条规则已保存为“追加”。</strong></p>
          <p id="rule-mode-preserved-reason"></p>
          <p>保留“追加”可以继续保存，但推送预检会拒绝这个渠道。请确认渠道模式，或改为“覆盖”。</p>
        </div>
      </div>
      <div id="rule-mode-conflict" class="notice notice-info" hidden>
        <svg class="icon" aria-hidden="true"><use href="#i-info"></use></svg>
        <p id="rule-mode-conflict-text"></p>
      </div>
      <div id="rule-mode-replace-confirm" class="notice notice-warning" hidden>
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
    <label class="check-row">
      <input type="checkbox" id="rule-enabled" ${!rule || rule.enabled ? 'checked' : ''}>
      <span><strong>启用这条规则</strong><small>停用的规则不参与推送。</small></span>
    </label>
    <p id="rule-error" class="form-error" role="alert" hidden></p>
    ${warningNotice(RULE_MODE_WARNING)}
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
          const payload = {
            source: form.source.value,
            model: form.model.value,
            channel_id: Number(form.channel_id.value),
            enabled: $('#rule-enabled').checked,
            key_mode: keyMode,
          };
          try {
            if (editing) {
              await adminApi(`/rules/${rule.id}`, { method: 'PUT', body: payload });
              toast('规则已更新。');
            } else {
              await adminApi('/rules', { method: 'POST', body: payload });
              const auth = state.channelAuth.get(payload.channel_id);
              const needsAuth = state.channelAuthLoaded && auth && !auth.approved;
              toast(
                needsAuth ? '规则已创建。请到“渠道授权”页完成授权。' : '规则已创建。',
                needsAuth ? 'warning' : 'success',
              );
            }
            await loadRules(state.viewSeq);
            loadStatsQuietly();
            return true;
          } catch (err) {
            error.textContent = err.message;
            error.hidden = false;
            const field = err.field;
            if (field === 'channel_id') form.channel_id.focus();
            else if (field === 'key_mode') {
              const target = form.querySelector('input[name="key_mode"]:not(:disabled)');
              if (target) target.focus();
            } else if (field && form[field]) form[field].focus();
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

    const note = $('#rule-mode-append-note');
    if (!availability.allowed && validChannel) {
      note.textContent = availability.reason;
      note.hidden = false;
    } else {
      note.hidden = true;
    }

    const preserved = $('#rule-mode-preserved');
    if (
      preserveAppend &&
      selected === 'append' &&
      !availability.allowed &&
      validChannel
    ) {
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
        } else {
          resultText.textContent = '当前没有已保存的渠道结果。上报 Key 后显示。';
        }
        resultBlock.hidden = false;
      }
    }

    const confirming = editing && initialMode === 'append' && selected === 'replace';
    const confirmBlock = $('#rule-mode-replace-confirm');
    confirmBlock.hidden = !confirming;
    if (!confirming) $('#rule-mode-replace-confirmed').checked = false;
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
    window.setTimeout(() => $('#rule-source').focus(), 40);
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
      const nextText = item.error
        ? `无效：${esc(item.error)}`
        : item.next_run_ms
          ? `下次：${esc(formatDateTime(item.next_run_ms))}（${esc(relativeTime(item.next_run_ms))}）`
          : '尚未计算下一次执行';
      return `<div class="schedule-item${invalid}" data-index="${index}">
        <div class="schedule-main">
          <label class="sr-only" for="schedule-input-${index}">推送时间 ${index + 1}</label>
          <input id="schedule-input-${index}" class="schedule-input" value="${escAttr(item.expression)}" spellcheck="false" autocomplete="off" data-index="${index}" placeholder="00:00:00 或 cron">
          <span class="schedule-next ${item.error ? 'is-error' : ''}">${nextText}</span>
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
                  ${attempt.error ? `<div class="attempt-error">${esc(attempt.error)}</div>` : ''}
                  ${attempt.response ? `<pre class="attempt-response">${esc(attempt.response)}</pre>` : ''}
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
  const [stats, settings] = await Promise.all([adminApi('/stats'), adminApi('/settings')]);
  if (seq !== state.viewSeq || state.view !== 'settings') return;
  state.stats = stats;
  state.settings = settings;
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
  renderStats();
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
      message: '修改 NewAPI Host 会清除全部渠道授权。是否继续？',
      confirmLabel: '继续保存',
      danger: true,
    });
    if (!confirmed) return;
  }

  const body = { newapi_host: host };
  if (token) body.newapi_token = token;

  try {
    state.settings = await adminApi('/settings', { method: 'PUT', body });
    toast(token ? 'NewAPI 令牌已替换。' : 'NewAPI 连接设置已保存。');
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

async function saveAdminToken() {
  const input = $('#admin-new-token');
  const confirm = $('#admin-confirm-token');
  const error = $('#admin-token-error');
  const token = input.value.trim();
  error.hidden = true;
  if (token.length < 6) {
    error.textContent = '管理员令牌至少需要 6 个字符，建议使用 32 位以上随机字符。';
    error.hidden = false;
    input.focus();
    return;
  }
  if (token !== confirm.value.trim()) {
    error.textContent = '两次输入不一致。';
    error.hidden = false;
    confirm.focus();
    return;
  }
  try {
    const result = await adminApi('/admin-token', { method: 'POST', body: { new_token: token } });
    state.token = token;
    localStorage.setItem(TOKEN_KEY, token);
    input.value = '';
    confirm.value = '';
    if (result.credentials_file_errors && result.credentials_file_errors.length) {
      toast('管理员令牌已修改，但初始凭据文件未删除。请手动删除。', 'warning');
    } else {
      toast('管理员令牌已修改。旧令牌已失效。');
    }
  } catch (err) {
    error.textContent = err.message;
    error.hidden = false;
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
  const [authResult, channelsResult] = await Promise.allSettled([
    adminApi('/channels/authorizations'),
    adminApi('/newapi/channels'),
  ]);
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
  const disabledRules =
    Number(item.disabled_rule_count) > 0
      ? `<small>${formatNumber(item.disabled_rule_count)} 停用</small>`
      : '';
  return `<tr>
    <td><div class="row-primary"><strong>#${esc(item.channel_id)}${name}</strong><small class="channel-capability">${esc(channelCapabilityLabel(meta))}</small></div></td>
    <td><div class="row-primary"><strong>${formatNumber(item.enabled_rule_count)} 启用</strong>${disabledRules}</div></td>
    <td><div class="row-primary"><strong>${formatNumber(item.matching_key_count)}</strong>${item.key_mode ? `<small>${esc(channelSourceCounts(item))}</small>` : ''}</div></td>
    <td><div class="row-primary">${keyModeChip(item.key_mode)}${!item.key_mode && item.preauthorize_key_mode ? `<small>预授权 ${keyModeText(item.preauthorize_key_mode)}</small>` : ''}</div></td>
    <td>${keyModeChip(item.approved_key_mode)}</td>
    <td>${authStatusChip(item.state)}</td>
    <td class="cell-actions">${authorizationActions(item)}</td>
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
  if (item.approved) {
    const pushability = authorizationPushability(item);
    if (!pushability.pushable && item.key_mode && pushability.reason) {
      return `<div class="auth-actions">
        <span class="auth-reason">${esc(pushability.reason)}</span>
        <span class="auth-action-pair"><a class="btn btn-sm btn-ghost" href="#/rules">查看规则</a>${revoke}</span>
      </div>`;
    }
    return revoke;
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

function channelCapabilityLabel(meta) {
  if (!channelMetadataFresh() || !meta) return '模式未知';
  if (meta.is_multi_key === true) {
    const size = Number(meta.multi_key_size);
    return Number.isFinite(size) && size > 0 ? `多 Key · ${formatNumber(size)} 个 Key` : '多 Key';
  }
  if (meta.is_multi_key === false) return '单 Key';
  return '模式未知';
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
    tab.setAttribute('aria-selected', String(active));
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

async function openChannelAuth(channelId) {
  let preview;
  try {
    preview = await adminApi('/push/preview');
  } catch (err) {
    toast(err.message, 'error');
    return;
  }
  const item = state.channelAuth.get(channelId) || null;
  const previewChannel = (preview.channels || []).find((entry) => entry.channel_id === channelId);
  const preauthorization = !previewChannel;
  const mode = previewChannel ? previewChannel.key_mode : item && item.preauthorize_key_mode;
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
  const host = (preview.host || '').trim();
  const hostMissing = !state.channelAuthConfigured || !host;
  const enabledRules = (item ? item.rules || [] : []).filter((rule) => rule.enabled);
  const warningBlocks = [];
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

  const ruleItems = enabledRules
    .map(
      (rule) =>
        `<li><span class="mono">${esc(rule.source)} / ${esc(rule.model)}</span>${keyModeChip(rule.key_mode)}</li>`,
    )
    .join('');
  const keys = previewChannel ? previewChannel.keys || [] : [];
  const visible = keys.slice(0, 5);
  const more = keys.length - visible.length;
  const keyItems = visible
    .map(
      (key) =>
        `<li><span class="mono">${esc(key.source)} / ${esc((key.models && key.models.length ? key.models : [key.model]).join(', '))}</span><code>${esc(maskKey(key.key))}</code></li>`,
    )
    .join('');

  const body = `<div class="notice notice-info">
      <svg class="icon" aria-hidden="true"><use href="#i-shield"></use></svg>
      <p><strong>${
        preauthorization
          ? '提前授权后，服务可以在后续推送中写入这个渠道的 Key。'
          : '授权后，服务可以在推送中写入这个渠道的 Key。'
      }</strong>授权按 Host + 渠道记录，长期有效，直到撤销或 Host 变更。授权不会立即推送。</p>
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
      <div><dt>${preauthorization ? '预授权方式' : '当前写入方式'}</dt><dd>${keyModeChip(mode)}</dd></div>
      ${item && item.approved_key_mode ? `<div><dt>已授权方式</dt><dd>${keyModeChip(item.approved_key_mode)}</dd></div>` : ''}
      <div><dt>授权范围</dt><dd class="mono">${esc(host || '未配置')} + 渠道 #${esc(channelId)}</dd></div>
    </dl>
    ${
      previewChannel
        ? `<p class="modal-help">${esc(channelLedgerText(previewChannel))}</p>`
        : '<p class="modal-help">当前没有匹配 Key。提前授权不会立即推送；后续匹配 Key 到达后，按预授权方式参与推送。</p>'
    }
    ${warningBlocks.map(warningNotice).join('')}
    <h3 class="section-title">启用规则</h3>
    ${
      enabledRules.length
        ? `<ul class="auth-rule-list">${ruleItems}</ul>`
        : '<p class="modal-help">没有启用的规则。</p>'
    }
    <h3 class="section-title">${preauthorization ? '匹配 Key' : '写入 Key'}（${formatNumber(keys.length)} 个）</h3>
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
      label: preauthorization
        ? '提前授权'
        : previewChannel.requires_reauthorization
          ? '重新授权'
          : '授权渠道',
      variant: 'primary',
      onClick: async () => {
        try {
          await adminApi(`/channels/${channelId}/approval`, {
            method: 'PUT',
            body: { expected_host: host, expected_key_mode: mode },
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
        const saved = preauthorization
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
    title: preauthorization
      ? `渠道 #${channelId} 提前授权`
      : `渠道 #${channelId}${channelName} 授权`,
    body,
    actions,
  });
}

/* ---------- Push preview and trigger ---------- */

function keyModeText(mode) {
  if (mode === 'replace') return '覆盖';
  if (mode === 'append') return '追加';
  return '未知';
}

function channelSourceCounts(item) {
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

function previewKeyCount(channels) {
  return channels.reduce((sum, channel) => sum + ((channel.keys || []).length), 0);
}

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
  return `<li><span class="mono">${esc(key.source)} / ${esc((key.models && key.models.length ? key.models : [key.model]).join(', '))}</span><code>${esc(maskKey(key.key))}</code></li>`;
}

function previewChannelCard(channel, authLabel = '', reason = '') {
  const keys = channel.keys || [];
  const visible = keys.slice(0, 5);
  const remaining = keys.slice(visible.length);
  const name = channelDisplayName(channel.channel_id);
  const nameSuffix = name ? ` · ${esc(name)}` : '';
  const reauthNote = channel.requires_reauthorization
    ? `<span class="preview-mode-note">当前${keyModeText(channel.key_mode)}，已授权${keyModeText(channel.approved_key_mode)}</span>`
    : '';
  const reasonNote = reason
    ? `<span class="preview-mode-note">${esc(reason)}</span>`
    : '';
  const authAction = authLabel
    ? `<button type="button" class="btn btn-sm btn-secondary" data-preview-auth="${channel.channel_id}">${authLabel}</button>`
    : '';
  const ledger = channelLedgerText(channel);
  return `<div class="preview-channel">
    <div class="preview-channel-head">
      <div class="preview-channel-title">
        <strong>#${channel.channel_id}${nameSuffix}</strong>
        ${keyModeChip(channel.key_mode)}
        ${reauthNote}
        ${reasonNote}
      </div>
      <div class="preview-channel-actions">
        <span class="badge badge-info">${formatNumber(keys.length)} 个 Key</span>
        ${authAction}
      </div>
    </div>
    ${ledger ? `<p class="channel-ledger">${esc(ledger)}</p>` : ''}
    ${
      keys.length
        ? `<ul class="preview-keys">${visible.map(previewKeyItem).join('')}</ul>
          ${
            remaining.length
              ? `<details class="preview-more">
                  <summary>展开其余 ${formatNumber(remaining.length)} 个 Key，共 ${formatNumber(keys.length)} 个</summary>
                  <ul class="preview-keys">${remaining.map(previewKeyItem).join('')}</ul>
                </details>`
              : ''
          }`
        : '<p class="preview-group-empty">没有匹配 Key。</p>'
    }
  </div>`;
}

function previewGroup(title, hint, channels, authLabel = '', reasonFor = null) {
  return `<section class="preview-group" aria-label="${escAttr(title)}">
    <div class="preview-group-head">
      <strong>${title}</strong>
      <span>${hint}</span>
    </div>
    ${
      channels.length
        ? `<div class="preview-group-list">${channels
            .map((channel) =>
              previewChannelCard(
                channel,
                authLabel,
                reasonFor ? reasonFor(channel) : '',
              ),
            )
            .join('')}</div>`
        : '<p class="preview-group-empty">没有渠道。</p>'
    }
  </section>`;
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
  try {
    preview = await adminApi('/push/preview');
  } catch (err) {
    toast(err.message, 'error');
    return;
  }
  const channels = preview.channels || [];
  if (!channels.length) {
    openModal({
      title: '没有可推送的 Key',
      body: `<div class="empty-state"><svg class="icon" aria-hidden="true"><use href="#i-route"></use></svg><h3>本次没有可推送的 Key</h3><p>没有有效 Key 匹配已启用的规则。服务不会向任何渠道发送空列表。</p><p>请先上报 Key，或检查规则匹配。</p></div>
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

  const body = `${
    allowPush
      ? ''
      : `<div class="notice notice-info">
          <svg class="icon" aria-hidden="true"><use href="#i-info"></use></svg>
          <p><strong>只读预览。</strong>此操作不会写入 NewAPI。核对 Key 和渠道结果后，请使用“立即推送”执行写入。</p>
        </div>`
  }
    <div class="preview-summary">
      <span>有效 Key：<strong>${formatNumber(preview.total_active_keys)}</strong></span>
      <span>未匹配：<strong>${formatNumber(unmatched.length)}</strong></span>
      <span>涉及渠道：<strong>${formatNumber(channels.length)}</strong></span>
      <span>将写入 Key（按渠道）：<strong>${formatNumber(pushTotals.write)}</strong></span>
    </div>
    <div class="preview-summary preview-summary-secondary">
      <span>可推送渠道：<strong>${formatNumber(pushChannels.length)}</strong></span>
      <span>待授权：<strong>${formatNumber(skipChannels.length)}</strong></span>
      <span>需重新授权：<strong>${formatNumber(reauthChannels.length)}</strong></span>
      <span>不可推送：<strong>${formatNumber(unpushableChannels.length)}</strong></span>
    </div>
    ${
      pushChannels.length
        ? `<p class="preview-rollup">将推送渠道合计：覆盖命中 ${formatNumber(pushTotals.replace)} + 追加命中 ${formatNumber(pushTotals.append)} → 写入 ${formatNumber(pushTotals.write)}（去重 ${formatNumber(pushTotals.duplicate)}）。</p>`
        : ''
    }
    ${
      pushChannels.length
        ? ''
        : '<div class="notice notice-info"><svg class="icon" aria-hidden="true"><use href="#i-info"></use></svg><p>没有可推送渠道。请先处理“不可推送”“待授权”或“需要重新授权”中的渠道。</p></div>'
    }
    ${warningBlocks.map(warningNotice).join('')}
    <div class="preview-groups">
      ${previewGroup(
        '将推送',
        `${formatNumber(pushChannels.length)} 个渠道，${formatNumber(previewKeyCount(pushChannels))} 个 Key`,
        pushChannels,
      )}
      ${previewGroup(
        '不可推送',
        `${formatNumber(unpushableChannels.length)} 个渠道，${formatNumber(previewKeyCount(unpushableChannels))} 个 Key，不会写入`,
        unpushableChannels,
        '',
        (channel) => previewChannelPushability(channel).reason,
      )}
      ${previewGroup(
        '待授权',
        `${formatNumber(skipChannels.length)} 个渠道，${formatNumber(previewKeyCount(skipChannels))} 个 Key`,
        skipChannels,
        '去授权',
      )}
      ${previewGroup(
        '需要重新授权',
        `${formatNumber(reauthChannels.length)} 个渠道，${formatNumber(previewKeyCount(reauthChannels))} 个 Key`,
        reauthChannels,
        '重新授权',
      )}
    </div>
    ${
      unmatched.length
        ? `<details class="preview-unmatched">
            <summary>未匹配 Key（${formatNumber(unmatched.length)} 个），不会写入</summary>
            <div class="preview-channel">
              <ul class="preview-keys">${unmatched.map(previewKeyItem).join('')}</ul>
            </div>
          </details>`
        : ''
    }`;

  const actions = [
    { label: allowPush ? '取消' : '关闭', variant: allowPush ? 'ghost' : 'secondary' },
  ];
  if (allowPush) {
    actions.push({
      label: '推送已授权渠道',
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

function openModal({ title, body, actions = [], onClose = null }) {
  const dialog = $('#modal');
  state.modalOnClose = onClose;
  if (!dialog.open) {
    state.modalReturnFocus = document.activeElement;
  }
  $('#modal-title').textContent = title;
  $('#modal-body').innerHTML = body;
  const footer = $('#modal-actions');
  footer.innerHTML = '';

  const list = actions.length ? actions : [{ label: '关闭', variant: 'secondary' }];
  list.forEach((action) => {
    const button = document.createElement('button');
    button.type = 'button';
    button.className = `btn ${action.variant || 'secondary'}`;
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
    footer.append(button);
  });

  if (!dialog.open) dialog.showModal();
  window.setTimeout(() => {
    const focusable =
      $('#modal-body').querySelector(
        'input:not([type="hidden"]):not([disabled]), select:not([disabled]), textarea:not([disabled]), button:not([disabled])',
      ) || dialog.querySelector('[data-modal-close]');
    if (focusable) focusable.focus();
  }, 30);
}

function closeModal() {
  const dialog = $('#modal');
  if (dialog.open) dialog.close();
}

function onModalClosed() {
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
  body.innerHTML = `<tr><td colspan="${columns}" class="table-placeholder"><span class="spinner"></span> 加载中…</td></tr>`;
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

async function copyText(text, successMessage) {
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
  $('#theme-toggle').addEventListener('click', toggleTheme);
  $('#logout-btn').addEventListener('click', () =>
    confirmAction({
      title: '退出登录？',
      message: '浏览器中的管理员令牌会被清除。',
      confirmLabel: '退出',
      danger: false,
    }).then((confirmed) => {
      if (confirmed) logout();
    }),
  );
  $('#settings-logout').addEventListener('click', () => logout());
  $('#newapi-save').addEventListener('click', saveNewapiSettings);
  $('#newapi-test').addEventListener('click', () => testNewapiConnection());
  $('#newapi-token-toggle').addEventListener('click', toggleNewapiToken);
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
  $('#ingest-token-copy').addEventListener('click', () => {
    if (state.settings && state.settings.ingest_token) {
      copyText(state.settings.ingest_token, '上报令牌已复制。');
    }
  });
  $('#ingest-token-rotate').addEventListener('click', rotateIngestToken);
  $('#admin-token-save').addEventListener('click', saveAdminToken);
  $('#admin-token-form').addEventListener('submit', (event) => {
    event.preventDefault();
    saveAdminToken();
  });

  $('#quick-push').addEventListener('click', startPushFlow);
  $('#preview-push').addEventListener('click', previewPush);
  $('#rules-preview-push').addEventListener('click', previewPush);
  $('#quick-add-key').addEventListener('click', openAddKeyModal);
  $('#copy-curl-btn').addEventListener('click', () =>
    copyText(state.ingestCommand || $('#ingest-curl').textContent, '上报命令已复制。'),
  );
  $('#copy-settings-curl-btn').addEventListener('click', () =>
    copyText(state.ingestCommand || $('#settings-curl').textContent, '上报命令已复制。'),
  );

  $('#keys-add-btn').addEventListener('click', openAddKeyModal);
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
