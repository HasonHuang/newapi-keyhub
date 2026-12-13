'use strict';

/* Collect clients UI. Classic script. Defines window.CollectUI. */

const COLLECT_SVG_NS = 'http://www.w3.org/2000/svg';

let collectClientsMount = 0;
let collectDetailMount = 0;
let collectBatchMount = 0;
let collectBatchTimer = null;

const COLLECT_BATCHES_PAGE_SIZE = 20;

const COLLECT_CLIENT_STATUS_LABELS = {
  active: '启用',
  disabled: '停用',
  revoked: '已吊销',
};

const COLLECT_PRESENCE_LABELS = {
  online: '在线',
  stale: '响应变慢',
  offline: '离线',
  collecting: '采集中',
};

const COLLECT_RUN_STATUS_LABELS = {
  queued: '排队中',
  running: '进行中',
  delivered: '已领取',
  success: '成功',
  succeeded: '成功',
  partial: '部分完成',
  failed: '失败',
  canceled: '已取消',
  expired: '已过期',
  skipped: '已跳过',
};

const COLLECT_ITEM_STATUS_LABELS = {
  success: '成功',
  failed: '失败',
  skipped: '已跳过',
};

const COLLECT_ITEM_ERROR_LABELS = {
  not_found: '未找到脚本或 Key',
  permission_denied: '脚本无执行权限',
  command_failed: '脚本执行失败',
  bad_format: '输出格式错误',
  multiple_keys: '输出多个 Key',
  timeout: '执行超时',
  too_large: '输出过大',
  unavailable: '客户端未上报该订阅',
  missing_item: '客户端未返回该订阅',
  internal: '服务端内部错误',
};

const COLLECT_CLIENT_ERROR_LABELS = {
  ...COLLECT_ITEM_ERROR_LABELS,
  subscription_not_configured: '订阅未配置、未启用或缺少模型',
  bad_request: '请求格式错误',
};

const COLLECT_TRIGGER_LABELS = {
  manual: '手动',
  retry: '重试',
  schedule: '定时',
};

const COLLECT_SKIP_REASON_LABELS = {
  not_found: '客户端不存在',
  disabled: '客户端已停用',
  revoked: '客户端已吊销',
  busy: '已有进行中的任务',
  no_subscriptions: '没有已启用的订阅',
  no_selected_subscriptions: '所选订阅没有可执行项',
  previous_batch_running: '上次定时批次仍在运行',
  create_failed: '创建批次失败',
};

const COLLECT_BATCH_NOTE_LABELS = {
  no_eligible_clients: '无可执行客户端',
  no_available_subscriptions: '订阅不在客户端映射中',
  subscription_not_reported: '客户端未上报订阅',
  result_timeout: '结果等待超时',
  server_restart: '服务重启，任务失败',
};

const COLLECT_KEY_MODE_LABELS = {
  replace: '覆盖',
  append: '追加',
};

function collectLabel(map, value, fallback = '—') {
  if (value === null || value === undefined || value === '') return fallback;
  return map[value] || String(value);
}

function collectRunStatusLabel(value) {
  return collectLabel(COLLECT_RUN_STATUS_LABELS, value);
}

function collectItemStatusLabel(value) {
  return collectLabel(COLLECT_ITEM_STATUS_LABELS, value);
}

function collectTriggerLabel(value) {
  return collectLabel(COLLECT_TRIGGER_LABELS, value);
}

function collectSkipReason(value) {
  return collectLabel(COLLECT_SKIP_REASON_LABELS, value);
}

function collectClientErrorLabel(value) {
  if (value === null || value === undefined || value === '') return '—';
  return COLLECT_CLIENT_ERROR_LABELS[value] || String(value);
}

function collectBatchNote(value) {
  if (value === null || value === undefined || value === '') return '—';
  return COLLECT_BATCH_NOTE_LABELS[value] || COLLECT_SKIP_REASON_LABELS[value] || String(value);
}

function collectKeyModeLabel(value) {
  return collectLabel(COLLECT_KEY_MODE_LABELS, value);
}

function collectErrorText(err, fallback = '操作失败。') {
  if (!err) return fallback;
  const fieldLabels = {
    slug: '客户端标识',
    name: '名称',
    subscription_names: '订阅',
    client_ids: '客户端',
    expression: '周期表达式',
    subscription_timeout_ms: '单订阅执行时限',
    budget_ms: '采集总时长',
    job_deadline_secs: '结果等待时限',
    label: '名称',
    models: '模型',
    status: '状态',
  };
  if (err.field && fieldLabels[err.field]) {
    const detail = err.message ? ` ${err.message}` : '';
    return `${fieldLabels[err.field]}格式或取值不正确。${detail}`;
  }
  if (err.status === 429 || err.code === 'rate_limited') {
    return '请求过于频繁，请稍后再试。';
  }
  if (err.code === 'duplicate_record') return '记录已存在。';
  if (err.code === 'confirm_partial_required') return '本批次需要确认后才能推送。';
  if (err.code === 'previous_batch_running') return '上次定时批次仍在运行。';
  if (err.code === 'collect_disabled') return '采集客户端当前已关闭。';
  if (err.code === 'client_busy') return '客户端有进行中的任务。先取消批次再删除。';
  if (err.status === 404) return '记录不存在。';
  return err.message || fallback;
}

function collectBatchParamFields(defaults = {}, values = {}, idPrefix = 'collect-batch') {
  const wrap = collectEl('div', 'collect-batch-params');
  const graceValue = Number(defaults.result_grace_secs);
  const graceSecs = Number.isFinite(graceValue) ? graceValue : 10;
  const definitions = [
    {
      key: 'subscription_timeout_secs',
      label: '单订阅执行时限（秒）',
      hint: '客户端一个订阅脚本最多执行多久。防止一个脚本卡住整个任务。范围 1 到 30 秒。',
      min: 1,
      max: 30,
      fallback: Math.round((Number(defaults.subscription_timeout_ms) || 5000) / 1000),
    },
    {
      key: 'budget_secs',
      label: '采集总时长（秒）',
      hint: '客户端一次任务里所有订阅共用的总时间。用完不再执行剩余订阅。服务端按剩余等待时间截短。范围 1 到 300 秒。',
      min: 1,
      max: 300,
      fallback: Math.round((Number(defaults.budget_ms) || 60000) / 1000),
    },
    {
      key: 'job_deadline_secs',
      label: '结果等待时限（秒）',
      hint: `服务端从创建任务起等待结果的总时限。到点停止重投。已领取的任务再等 ${graceSecs} 秒宽限。范围 60 到 4200 秒（1 到 70 分钟）。`,
      min: 60,
      max: 4200,
      fallback: Number(defaults.job_deadline_secs) || 180,
    },
  ];
  const inputs = {};
  definitions.forEach((definition) => {
    const field = collectEl('div', 'field');
    const label = collectEl('label', '', definition.label);
    const id = `${idPrefix}-${definition.key}`;
    label.htmlFor = id;
    const input = document.createElement('input');
    input.id = id;
    input.name = definition.key;
    input.type = 'number';
    input.min = String(definition.min);
    input.max = String(definition.max);
    input.step = '1';
    input.inputMode = 'numeric';
    input.value = String(values[definition.key] ?? definition.fallback);
    input.setAttribute('aria-describedby', `${id}-hint`);
    const hint = collectEl('p', 'field-hint', definition.hint);
    hint.id = `${id}-hint`;
    field.append(label, input, hint);
    inputs[definition.key] = input;
    wrap.append(field);
  });
  const timing = collectEl('p', 'collect-batch-params-timing');
  timing.id = `${idPrefix}-timing`;
  inputs.job_deadline_secs.setAttribute(
    'aria-describedby',
    `${idPrefix}-job_deadline_secs-hint ${timing.id}`,
  );
  wrap.append(timing);

  function renderTiming() {
    const deadline = Number(inputs.job_deadline_secs.value);
    const safeDeadline = Number.isInteger(deadline) && deadline > 0 ? deadline : 180;
    const queued = safeDeadline + 1;
    const delivered = queued + graceSecs;
    timing.textContent = `最长等待：未领取 ${queued} 秒；已领取 ${delivered} 秒。`;
  }
  inputs.job_deadline_secs.addEventListener('input', renderTiming);
  renderTiming();
  wrap.append(
    collectEl(
      'p',
      'collect-batch-params-hint',
      '本次批次会保存这些值。之后修改全局设置不影响本次批次。',
    ),
  );

  function read() {
    const subscriptionSecs = Number(inputs.subscription_timeout_secs.value);
    const budgetSecs = Number(inputs.budget_secs.value);
    const deadlineSecs = Number(inputs.job_deadline_secs.value);
    if (!Number.isInteger(subscriptionSecs) || subscriptionSecs < 1 || subscriptionSecs > 30) {
      throw new Error('单订阅执行时限必须在 1 到 30 秒之间。');
    }
    if (!Number.isInteger(budgetSecs) || budgetSecs < 1 || budgetSecs > 300) {
      throw new Error('采集总时长必须在 1 到 300 秒之间。');
    }
    if (!Number.isInteger(deadlineSecs) || deadlineSecs < 60 || deadlineSecs > 4200) {
      throw new Error('结果等待时限必须在 60 到 4200 秒之间。');
    }
    return {
      subscription_timeout_ms: subscriptionSecs * 1000,
      budget_ms: budgetSecs * 1000,
      job_deadline_secs: deadlineSecs,
    };
  }

  function setValues(next = {}) {
    definitions.forEach((definition) => {
      if (next[definition.key] !== undefined && next[definition.key] !== null) {
        inputs[definition.key].value = String(next[definition.key]);
      }
    });
    renderTiming();
  }

  function reset() {
    definitions.forEach((definition) => {
      inputs[definition.key].value = String(definition.fallback);
    });
    renderTiming();
  }

  return { node: wrap, read, setValues, reset };
}

function collectClientPicker(clients, selectedIds = [], onChange = null, config = {}) {
  const fieldset = collectEl('fieldset', 'collect-clients-fieldset');
  fieldset.append(collectEl('legend', '', '客户端'));
  const options = collectEl('div', 'collect-client-options');
  const checkboxes = [];
  const selected = new Set(selectedIds.map(String));
  clients.forEach((client) => {
    const option = collectEl('label', 'check-row');
    const input = document.createElement('input');
    input.type = 'checkbox';
    input.value = String(client.id);
    const configuredCount = Number(client.configured_subscription_count) || 0;
    const ready = client.status === 'active' && configuredCount > 0;
    const selectable =
      client.status === 'active' && (ready || config.allowUnreadyActive === true);
    input.checked = selectable && selected.has(String(client.id));
    input.disabled = !selectable;
    checkboxes.push(input);
    if (input.disabled) option.classList.add('is-disabled');
    if (onChange) input.addEventListener('change', onChange);
    const copy = collectEl('span');
    const detail =
      client.status !== 'active'
        ? `${client.slug} · ${collectStatusLabel(client.status)}`
        : ready
          ? `${client.slug} · 已配置订阅 ${configuredCount}`
          : `${client.slug} · 没有已启用的订阅`;
    copy.append(
      collectEl('strong', '', client.name),
      collectEl('small', ready ? '' : 'collect-skip', detail),
    );
    option.append(input, copy);
    options.append(option);
  });
  if (!clients.length) {
    const empty = collectEl('div', 'collect-clients-empty');
    empty.append(
      collectEl('p', 'muted', '还没有采集客户端。'),
      collectEl(
        'p',
        'field-hint',
        config.emptyHint ||
          '先新增客户端。在客户端详情中添加并启用订阅后，才能创建批次。',
      ),
    );
    if (config.onCreateClient) {
      empty.append(
        collectButton('新增采集客户端', 'btn-secondary btn-sm', 'i-plus', config.onCreateClient),
      );
    }
    options.append(empty);
  }
  fieldset.append(options);

  function selectedIdsValue() {
    return checkboxes
      .filter((input) => input.checked && !input.disabled)
      .map((input) => Number(input.value));
  }

  function setSelected(ids = []) {
    const next = new Set(ids.map(String));
    checkboxes.forEach((input) => {
      input.checked = !input.disabled && next.has(input.value);
    });
  }

  return { node: fieldset, checkboxes, selected: selectedIdsValue, setSelected };
}

/* ---------- Helpers ---------- */

function collectEl(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined && text !== null) node.textContent = text;
  return node;
}

function collectIcon(id) {
  const svg = document.createElementNS(COLLECT_SVG_NS, 'svg');
  svg.setAttribute('class', 'icon');
  svg.setAttribute('aria-hidden', 'true');
  const use = document.createElementNS(COLLECT_SVG_NS, 'use');
  use.setAttribute('href', `#${id}`);
  svg.append(use);
  return svg;
}

function collectButton(label, variant, iconId, handler) {
  const button = document.createElement('button');
  button.type = 'button';
  button.className = `btn ${variant}`;
  if (iconId) button.append(collectIcon(iconId));
  if (label) button.append(document.createTextNode(label));
  if (handler) button.addEventListener('click', handler);
  return button;
}

function collectTime(value) {
  if (value === null || value === undefined) return '—';
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return '—';
  return date.toLocaleString();
}

function collectRelativeTime(value) {
  if (value === null || value === undefined) return '从未';
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return '—';
  const seconds = Math.floor((Date.now() - date.getTime()) / 1000);
  if (seconds < 45) return '刚刚';
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes} 分钟前`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours} 小时前`;
  const days = Math.floor(hours / 24);
  if (days < 30) return `${days} 天前`;
  return collectTime(value);
}

function collectTextCell(text, className) {
  return collectEl('td', className, text);
}

function collectPlaceholderRow(colspan, text, className = 'table-placeholder') {
  const row = document.createElement('tr');
  const cell = collectEl('td', className, text);
  cell.colSpan = colspan;
  row.append(cell);
  return row;
}

function collectStatusLabel(status) {
  return collectLabel(COLLECT_CLIENT_STATUS_LABELS, status);
}

function collectStatusClass(status) {
  if (status === 'active') return 'badge badge-success';
  if (status === 'disabled') return 'badge badge-warning';
  if (status === 'revoked') return 'badge badge-danger';
  return 'badge badge-neutral';
}

function collectStatusBadge(status) {
  return collectEl('span', collectStatusClass(status), collectStatusLabel(status));
}

function collectPresenceLabel(presence) {
  return collectLabel(COLLECT_PRESENCE_LABELS, presence);
}

function collectPresenceBadge(presence) {
  let className = 'badge badge-neutral';
  if (presence === 'online') {
    className = 'badge badge-success';
  } else if (presence === 'collecting') {
    className = 'badge badge-info';
  } else if (presence === 'stale') {
    className = 'badge badge-warning';
  }
  return collectEl('span', className, collectPresenceLabel(presence));
}

function collectBoolBadge(value, trueLabel, falseLabel) {
  return collectEl(
    'span',
    value ? 'badge badge-success' : 'badge badge-neutral',
    value ? trueLabel : falseLabel,
  );
}

function collectJoin(values, separator = ', ') {
  return Array.isArray(values) && values.length ? values.join(separator) : '—';
}

function collectMillisAsSeconds(value) {
  return typeof value === 'number' && Number.isFinite(value)
    ? `${(value / 1000).toLocaleString()} 秒`
    : '—';
}

function fmtTime(ms) {
  return ms === null || ms === undefined ? '—' : new Date(ms).toLocaleString();
}

function statusClass(status) {
  switch (status) {
    case 'queued':
      return 'badge badge-queued';
    case 'running':
      return 'badge badge-running';
    case 'delivered':
      return 'badge badge-info';
    case 'success':
    case 'succeeded':
      return 'badge badge-success';
    case 'partial':
      return 'badge badge-partial';
    case 'failed':
      return 'badge badge-failed';
    case 'canceled':
      return 'badge badge-canceled';
    case 'expired':
      return 'badge badge-expired';
    default:
      return 'badge badge-muted';
  }
}

function badge(status) {
  return collectEl('span', statusClass(status), collectRunStatusLabel(status));
}

function section(title) {
  const node = collectEl('section', 'panel');
  const head = collectEl('header', 'panel-head');
  head.append(collectEl('h2', '', title));
  node.append(head);
  return node;
}

function button(label, variant, onClick) {
  return collectButton(label, variant || 'btn-secondary', null, onClick);
}

function stopBatchTimer() {
  if (collectBatchTimer !== null) {
    window.clearTimeout(collectBatchTimer);
    collectBatchTimer = null;
  }
  collectBatchMount += 1;
}

function collectConfirm({ title, message, confirmLabel = '确认', danger = false }) {
  return new Promise((resolve) => {
    let settled = false;
    const finish = (value) => {
      if (settled) return;
      settled = true;
      resolve(value);
    };
    openModal({
      title,
      body: '<div class="confirm-copy"><p id="collect-confirm-message"></p><p class="modal-help">此操作立即生效。</p></div>',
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
    const target = $('#collect-confirm-message');
    if (target) target.textContent = message;
  });
}

function collectTokenDialog(token, notice) {
  openModal({
    title: '客户端令牌',
    body: '<div class="modal-form"><div class="field"><label for="collect-token-value">客户端令牌（只显示一次）</label><div class="input-group has-actions"><input id="collect-token-value" type="text" readonly autocomplete="off" spellcheck="false"><button type="button" class="btn btn-icon btn-ghost" id="collect-token-copy" aria-label="复制令牌"><svg class="icon" aria-hidden="true"><use href="#i-copy"></use></svg></button></div><p class="field-hint" id="collect-token-notice"></p></div></div>',
    actions: [{ label: '关闭', variant: 'secondary' }],
    onClose: () => {
      const input = $('#collect-token-value');
      if (input) input.value = '';
    },
  });

  const input = $('#collect-token-value');
  const noticeNode = $('#collect-token-notice');
  if (input) input.value = token;
  if (noticeNode) noticeNode.textContent = notice || '';

  const copyButton = $('#collect-token-copy');
  if (copyButton) {
    copyButton.addEventListener('click', () => {
      const value = input ? input.value : '';
      if (!value) return;
      const fallback = () => {
        if (input) {
          input.focus();
          input.select();
        }
        toast('无法自动复制，请手动复制。', 'warning');
      };
      if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(value).then(
          () => toast('令牌已复制。'),
          fallback,
        );
      } else {
        fallback();
      }
    });
  }
}

/* ---------- Clients view ---------- */

async function mountClients(root) {
  if (!root) return;
  const mountSeq = ++collectClientsMount;
  collectDetailMount += 1;
  root.replaceChildren();

  const toolbar = collectEl('div', 'toolbar');
  const toolbarFields = collectEl('div', 'toolbar-fields');
  const toolbarActions = collectEl('div', 'toolbar-actions');
  const createButton = collectButton('新增客户端', 'btn-primary', 'i-plus', () => {
    collectCreateDialog(refresh);
  });
  const refreshButton = collectButton('刷新', 'btn-secondary', 'i-refresh', () => {
    refresh();
  });
  refreshButton.setAttribute('aria-label', '刷新列表');
  refreshButton.setAttribute('aria-busy', 'false');
  toolbarActions.append(createButton, refreshButton);
  toolbar.append(toolbarFields, toolbarActions);

  const panel = collectEl('section', 'panel');
  const panelHead = collectEl('header', 'panel-head');
  const heading = collectEl('div');
  const countLabel = collectEl('p', '', '加载中…');
  heading.append(collectEl('h2', '', '客户端列表'), countLabel);
  panelHead.append(heading);

  const scroll = collectEl('div', 'table-scroll');
  const table = collectEl('table', 'data-table');
  table.append(collectEl('caption', 'sr-only', '采集客户端'));
  const thead = document.createElement('thead');
  const headRow = document.createElement('tr');
  ['名称', '客户端标识', '状态', '在线状态', '客户端版本', '最近上报', '操作'].forEach((label) => {
    const th = collectEl('th', '', label);
    th.scope = 'col';
    headRow.append(th);
  });
  thead.append(headRow);
  const tbody = document.createElement('tbody');
  tbody.append(collectPlaceholderRow(7, '加载中…'));
  table.append(thead, tbody);
  scroll.append(table);
  panel.append(panelHead, scroll);

  root.append(toolbar, panel);

  async function refresh() {
    if (mountSeq !== collectClientsMount) return;
    setBusy(refreshButton, true);
    refreshButton.setAttribute('aria-busy', 'true');
    tbody.replaceChildren(collectPlaceholderRow(7, '加载中…'));
    let clients;
    try {
      clients = await adminApi('/collect/clients');
    } catch (err) {
      if (mountSeq !== collectClientsMount) return;
      if (err instanceof ApiError && err.status === 401) return;
      tbody.replaceChildren(collectPlaceholderRow(7, collectErrorText(err, '加载失败。'), 'form-error'));
      countLabel.textContent = '加载失败。';
      return;
    } finally {
      if (mountSeq === collectClientsMount) {
        setBusy(refreshButton, false);
        refreshButton.setAttribute('aria-busy', 'false');
      }
    }
    if (mountSeq !== collectClientsMount) return;
    if (!Array.isArray(clients) || clients.length === 0) {
      tbody.replaceChildren(collectPlaceholderRow(7, '暂无采集客户端。'));
      countLabel.textContent = '共 0 个客户端。';
      return;
    }
    countLabel.textContent = `共 ${clients.length} 个客户端。`;
    tbody.replaceChildren(
      ...clients.map((client) => renderClientRow(client, root, refresh)),
    );
  }

  await refresh();
}

function renderClientRow(client, root, refresh) {
  const row = document.createElement('tr');
  row.append(
    collectTextCell(client.name),
    collectTextCell(client.slug, 'mono'),
    (() => {
      const cell = document.createElement('td');
      cell.append(collectStatusBadge(client.status));
      return cell;
    })(),
    (() => {
      const cell = document.createElement('td');
      cell.append(collectPresenceBadge(client.presence));
      return cell;
    })(),
    collectTextCell(client.agent_version || '—'),
    collectTextCell(collectTime(client.last_seen_ms)),
  );

  const actions = document.createElement('td');
  actions.className = 'cell-actions';
  actions.append(
    collectButton('详情', 'btn-ghost btn-sm', null, () => {
      showClientDetail(root, client.id);
    }),
  );

  if (client.status !== 'revoked') {
    actions.append(
      collectButton('轮换令牌', 'btn-ghost btn-sm', null, async () => {
        const confirmed = await collectConfirm({
          title: '轮换令牌',
          message: `确定轮换客户端 “${client.name}” 的令牌吗？旧令牌立即失效。`,
          confirmLabel: '轮换',
        });
        if (!confirmed) return;
        try {
          const data = await adminApi(`/collect/clients/${client.id}/rotate-token`, {
            method: 'POST',
          });
          collectTokenDialog(data.token, data.notice);
          await refresh();
        } catch (err) {
          if (err instanceof ApiError && err.status === 401) return;
          toast(collectErrorText(err, '轮换失败。'), 'error');
        }
      }),
      collectButton('吊销', 'btn-danger-ghost btn-sm', null, async () => {
        const confirmed = await collectConfirm({
          title: '吊销客户端',
          message: `确定吊销客户端 “${client.name}” 吗？吊销后该客户端不能再上报。`,
          confirmLabel: '吊销',
          danger: true,
        });
        if (!confirmed) return;
        try {
          await adminApi(`/collect/clients/${client.id}/revoke`, { method: 'POST' });
          toast('客户端已吊销。');
          await refresh();
        } catch (err) {
          if (err instanceof ApiError && err.status === 401) return;
          toast(collectErrorText(err, '吊销失败。'), 'error');
        }
      }),
    );
  }
  actions.append(
    collectButton('删除', 'btn-danger-ghost btn-sm', null, async () => {
      const confirmed = await collectConfirm({
        title: '删除客户端',
        message: `确定删除客户端 “${client.name}” 吗？该客户端的订阅和采集任务会一起删除；定时采集中会移除这个客户端。有进行中的任务时不能删除。`,
        confirmLabel: '删除',
        danger: true,
      });
      if (!confirmed) return;
      try {
        await adminApi(`/collect/clients/${client.id}`, { method: 'DELETE' });
        toast('客户端已删除。');
        await refresh();
      } catch (err) {
        if (err instanceof ApiError && err.status === 401) return;
        toast(collectErrorText(err, '删除失败。'), 'error');
      }
    }),
  );
  row.append(actions);
  return row;
}

function collectCreateDialog(onCreated = null) {
  let pendingToken = null;
  let createModalClosed = false;

  function showPendingToken() {
    if (!pendingToken) return;
    const data = pendingToken;
    pendingToken = null;
    collectTokenDialog(data.token, data.notice);
  }

  openModal({
    title: '新增采集客户端',
    body: '<div class="modal-form"><div class="form-row"><div class="field"><label for="collect-client-slug">客户端标识</label><input id="collect-client-slug" name="slug" autocomplete="off" spellcheck="false" placeholder="例如：anthropic"><p class="field-hint">小写字母、数字和短横线。</p></div><div class="field"><label for="collect-new-client-name">名称</label><input id="collect-new-client-name" name="name" autocomplete="off" spellcheck="false" placeholder="例如：Anthropic"></div></div><div id="collect-client-subscriptions-host"></div><p class="field-error" id="collect-create-error" role="alert" hidden></p></div>',
    actions: [
      { label: '取消', variant: 'ghost' },
      {
        label: '创建',
        variant: 'primary',
        onClick: async () => {
          const slugInput = $('#collect-client-slug');
          const nameInput = $('#collect-new-client-name');
          const errorNode = $('#collect-create-error');
          if (!subscriptionsChip.commit()) return false;
          const subscriptionKeys = subscriptionsChip.values();
          const payload = {
            slug: slugInput ? slugInput.value.trim() : '',
            name: nameInput ? nameInput.value.trim() : '',
            subscription_names: subscriptionKeys,
          };
          let created;
          try {
            created = await adminApi('/collect/clients', { method: 'POST', body: payload });
          } catch (err) {
            if (err instanceof ApiError && err.status === 401) return false;
            if (errorNode) {
              errorNode.textContent = collectErrorText(err, '创建失败。');
              errorNode.hidden = false;
            }
            return false;
          }
          pendingToken = { token: created.token, notice: created.notice };
          toast('客户端已创建。');
          if (onCreated) await onCreated(created);
          if (createModalClosed) {
            showPendingToken();
            return false;
          }
          return true;
        },
      },
    ],
    onClose: () => {
      createModalClosed = true;
      showPendingToken();
    },
  });
  const host = $('#collect-client-subscriptions-host');
  const subscriptionsChip = collectChipField({
    id: 'collect-client-subscriptions',
    label: '预置订阅（可选）',
    hint: '格式：客户端标识/订阅标识。预置订阅创建后为停用。启用并填写模型后，即可用于批次。',
    placeholder: '输入订阅名称，Enter 添加',
    maxItems: 32,
    maxLen: 97,
  });
  if (host) host.append(subscriptionsChip.field);
}

/* ---------- Client detail ---------- */

async function showClientDetail(root, clientId, options = {}) {
  if (!root) return;
  const preserveScroll = Boolean(options.preserveScroll);
  const scrollY = window.scrollY;
  const mountSeq = ++collectDetailMount;
  collectClientsMount += 1;
  if (!preserveScroll) {
    root.replaceChildren(collectEl('p', 'table-placeholder', '加载中…'));
  }

  let client;
  let subscriptions;
  try {
    const results = await Promise.all([
      adminApi(`/collect/clients/${clientId}`),
      adminApi(`/collect/clients/${clientId}/subscriptions`),
    ]);
    client = results[0];
    subscriptions = results[1];
  } catch (err) {
    if (mountSeq !== collectDetailMount) return;
    if (err instanceof ApiError && err.status === 401) return;
    root.replaceChildren(collectEl('p', 'form-error', collectErrorText(err, '加载失败。')));
    return;
  }

  if (mountSeq !== collectDetailMount) return;
  renderClientDetail(root, client, Array.isArray(subscriptions) ? subscriptions : []);
  if (preserveScroll) {
    window.requestAnimationFrame(() => window.scrollTo(0, scrollY));
  }
}

function renderClientDetail(root, client, subscriptions) {
  root.replaceChildren();

  const toolbar = collectEl('div', 'toolbar');
  const toolbarFields = collectEl('div', 'toolbar-fields');
  toolbarFields.append(
    collectButton('返回列表', 'btn-ghost', 'i-chevron-left', () => {
      mountClients(root);
    }),
  );
  const toolbarActions = collectEl('div', 'toolbar-actions');
  toolbarActions.append(
    collectButton('刷新', 'btn-secondary', 'i-refresh', () => {
      showClientDetail(root, client.id, { preserveScroll: true });
    }),
    collectButton('编辑客户端', 'btn-primary', 'i-edit', () => {
      collectClientEditDialog(root, client);
    }),
  );
  toolbar.append(toolbarFields, toolbarActions);

  const enabledCount = subscriptions.filter((item) => item.enabled).length;
  const reportedCount = subscriptions.filter((item) => item.available).length;
  const presenceKind = ['online', 'collecting', 'stale', 'offline'].includes(client.presence)
    ? client.presence
    : '';

  const infoPanel = collectEl('section', 'panel');
  infoPanel.setAttribute('aria-labelledby', 'collect-client-title');
  const infoHead = collectEl('header', 'panel-head collect-client-head');
  const identity = collectEl('div', 'collect-client-identity');
  const nameRow = collectEl('div', 'collect-client-name-row');
  const name = collectEl('h2', '', client.name);
  name.id = 'collect-client-title';
  nameRow.append(name, collectStatusBadge(client.status), collectPresenceBadge(client.presence));
  const subline = collectEl('p', 'collect-client-subline');
  subline.append(collectCode(client.slug));
  if (client.agent_version) {
    subline.append(
      collectEl('span', 'collect-client-sep', '·'),
      collectEl('span', '', `客户端 ${client.agent_version}`),
    );
  }
  identity.append(nameRow, subline);
  infoHead.append(identity);
  infoPanel.append(infoHead);

  const stats = collectEl('div', 'collect-detail-stats');
  stats.append(
    collectClientStat('在线状态', collectPresenceLabel(client.presence), '', presenceKind),
    collectClientStat(
      '订阅',
      `${enabledCount} / ${subscriptions.length}`,
      `已上报 ${reportedCount} 个`,
    ),
    collectClientStat(
      '最近上报',
      collectRelativeTime(client.last_seen_ms),
      client.last_seen_ms ? collectTime(client.last_seen_ms) : '—',
    ),
    collectClientStat(
      '最近成功',
      collectRelativeTime(client.last_success_ms),
      client.last_success_ms ? collectTime(client.last_success_ms) : '—',
    ),
  );
  infoPanel.append(stats);

  if (client.last_error_code) {
    const notice = collectEl('div', 'notice notice-warning collect-client-error');
    notice.append(collectIcon('i-alert'));
    const lines = collectEl('div', 'notice-lines');
    const title = collectEl('p');
    title.append(
      collectEl('strong', '', '最近上报失败'),
      document.createTextNode(` · ${collectClientErrorLabel(client.last_error_code)}`),
    );
    lines.append(title);
    if (client.last_error) lines.append(collectEl('p', '', client.last_error));
    lines.append(
      collectEl('code', 'mono collect-client-error-code', client.last_error_code),
    );
    notice.append(lines);
    infoPanel.append(notice);
  }

  const facts = collectEl('dl', 'collect-detail-meta collect-client-facts');
  collectDefinition(facts, '客户端标识', collectCode(client.slug));
  collectDefinition(facts, '客户端版本', client.agent_version || '—');
  collectDefinition(facts, '状态', collectStatusLabel(client.status));
  collectDefinition(
    facts,
    '令牌指纹',
    client.token_fingerprint ? collectCode(client.token_fingerprint) : '—',
  );
  collectDefinition(facts, '创建时间', collectTime(client.created_at_ms));
  collectDefinition(facts, '最近更新', collectTime(client.updated_at_ms));
  infoPanel.append(
    facts,
    collectEl(
      'p',
      'panel-note',
      '令牌指纹只显示哈希前 8 位，用于核对；不显示完整令牌。',
    ),
  );

  const subscriptionsPanel = collectEl('section', 'panel');
  subscriptionsPanel.setAttribute('aria-labelledby', 'collect-subscriptions-title');
  const subscriptionsHead = collectEl('header', 'panel-head');
  const subscriptionsHeading = collectEl('div');
  const subscriptionsTitle = collectEl('h2', '', '订阅');
  subscriptionsTitle.id = 'collect-subscriptions-title';
  subscriptionsHeading.append(
    subscriptionsTitle,
    collectEl('p', '', '一个订阅对应一个 Key。一个订阅可以包含多个模型。'),
  );
  const subscriptionsActions = collectEl('div', 'panel-actions');
  subscriptionsActions.append(
    collectEl(
      'span',
      'subscription-summary',
      `已启用 ${enabledCount} / 共 ${subscriptions.length}`,
    ),
    collectEl(
      'span',
      `subscription-summary${reportedCount < subscriptions.length ? ' is-warning' : ''}`,
      `已上报 ${reportedCount} / 共 ${subscriptions.length}`,
    ),
    collectButton('新增订阅', 'btn-secondary btn-sm', 'i-plus', () =>
      collectSubscriptionCreateDialog(root, client),
    ),
  );
  subscriptionsHead.append(subscriptionsHeading, subscriptionsActions);
  subscriptionsPanel.append(
    subscriptionsHead,
    collectSubscriptionsList(root, client, subscriptions),
  );

  root.append(toolbar, infoPanel, subscriptionsPanel);
}

function collectDefinition(list, term, value) {
  const row = document.createElement('div');
  const valueNode = collectEl('dd');
  if (value instanceof Node) {
    valueNode.append(value);
  } else {
    valueNode.textContent = value === null || value === undefined ? '—' : String(value);
  }
  row.append(collectEl('dt', '', term), valueNode);
  list.append(row);
}

function collectCode(text) {
  return collectEl('code', 'mono', text);
}

function collectClientStat(label, value, hint, kind = '') {
  const stat = collectEl('div', `collect-stat${kind ? ` is-${kind}` : ''}`);
  stat.append(
    collectEl('span', 'collect-stat-label', label),
    collectEl('strong', 'collect-stat-value', value),
  );
  if (hint) stat.append(collectEl('span', 'collect-stat-hint', hint));
  return stat;
}

function collectClientEditDialog(root, client) {
  let form = null;
  let saved = false;
  openModal({
    title: `编辑客户端 · ${client.name}`,
    body: '<div id="collect-client-edit-host"></div>',
    actions: [
      { label: '取消', variant: 'ghost' },
      {
        label: '保存',
        variant: 'primary',
        onClick: async () => {
          saved = form ? await form.submit() : false;
          return saved;
        },
      },
    ],
    onClose: () => {
      if (!saved) return;
      showClientDetail(root, client.id, { preserveScroll: true }).then(() => {
        const button = [...root.querySelectorAll('button')].find(
          (node) => node.textContent.trim() === '编辑客户端',
        );
        if (button) button.focus();
      });
    },
  });
  const host = $('#collect-client-edit-host');
  form = collectClientEditForm(client);
  if (host) host.append(form.node);
}

function collectClientEditForm(client) {
  const form = collectEl('div', 'modal-form');

  const row = collectEl('div', 'form-row');
  const nameField = collectEl('div', 'field');
  const nameLabel = collectEl('label', '', '名称');
  nameLabel.htmlFor = 'collect-client-name';
  const nameInput = document.createElement('input');
  nameInput.id = 'collect-client-name';
  nameInput.name = 'name';
  nameInput.autocomplete = 'off';
  nameInput.spellcheck = false;
  nameInput.value = client.name;
  nameField.append(nameLabel, nameInput);

  const statusField = collectEl('div', 'field');
  const statusLabel = collectEl('label', '', '状态');
  statusLabel.htmlFor = 'collect-client-status';
  const statusSelect = document.createElement('select');
  statusSelect.id = 'collect-client-status';
  statusSelect.name = 'status';
  const activeOption = document.createElement('option');
  activeOption.value = 'active';
  activeOption.textContent = '启用';
  const disabledOption = document.createElement('option');
  disabledOption.value = 'disabled';
  disabledOption.textContent = '停用';
  statusSelect.append(activeOption, disabledOption);

  if (client.status === 'revoked') {
    const revokedOption = document.createElement('option');
    revokedOption.value = 'revoked';
    revokedOption.textContent = '已吊销';
    revokedOption.disabled = true;
    statusSelect.append(revokedOption);
    statusSelect.value = 'revoked';
    statusSelect.disabled = true;
    statusField.append(statusLabel, statusSelect);
    statusField.append(
      collectEl('p', 'field-hint', '已吊销的客户端不能改为启用或停用。'),
    );
  } else {
    statusSelect.value = client.status === 'disabled' ? 'disabled' : 'active';
    statusField.append(statusLabel, statusSelect);
  }

  row.append(nameField, statusField);

  const errorNode = collectEl('p', 'field-error', '');
  errorNode.id = 'collect-client-edit-error';
  errorNode.setAttribute('role', 'alert');
  errorNode.hidden = true;

  form.append(row, errorNode);

  async function submit() {
    errorNode.hidden = true;
    const body = {
      name: nameInput.value.trim(),
    };
    if (client.status !== 'revoked') {
      body.status = statusSelect.value;
    }
    try {
      await adminApi(`/collect/clients/${client.id}`, {
        method: 'PATCH',
        body,
      });
      toast('客户端已保存。');
      return true;
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) return false;
      errorNode.textContent = collectErrorText(err, '保存失败。');
      errorNode.hidden = false;
      return false;
    }
  }

  return { node: form, submit };
}

function collectChipField({
  id,
  label,
  hint,
  placeholder,
  values = [],
  maxItems = 32,
  maxLen = 256,
  validate = null,
}) {
  const field = collectEl('div', 'field');
  const labelEl = collectEl('label', '', label);
  labelEl.htmlFor = id;
  const box = collectEl('div', 'chip-input');
  const list = collectEl('div', 'chip-list');
  list.setAttribute('role', 'list');
  const input = document.createElement('input');
  input.id = id;
  input.autocomplete = 'off';
  input.spellcheck = false;
  input.placeholder = placeholder;
  input.setAttribute('aria-describedby', `${id}-hint ${id}-error`);
  box.append(list, input);
  const hintEl = collectEl('p', 'field-hint', hint);
  hintEl.id = `${id}-hint`;
  const errorEl = collectEl('p', 'field-error', '');
  errorEl.id = `${id}-error`;
  errorEl.setAttribute('role', 'alert');
  errorEl.hidden = true;
  field.append(labelEl, box, hintEl, errorEl);

  let items = [];
  values.forEach((value) => {
    const text = String(value).trim();
    if (text && !items.includes(text)) items.push(text);
  });

  function setError(message) {
    errorEl.textContent = message || '';
    errorEl.hidden = !message;
    box.classList.toggle('is-invalid', Boolean(message));
    if (message) input.setAttribute('aria-invalid', 'true');
    else input.removeAttribute('aria-invalid');
  }

  function render() {
    list.replaceChildren();
    items.forEach((value, index) => {
      const chip = collectEl('span', 'chip');
      chip.setAttribute('role', 'listitem');
      chip.append(collectEl('span', 'chip-label', value));
      const remove = collectEl('button', 'chip-remove', '×');
      remove.type = 'button';
      remove.dataset.index = String(index);
      remove.setAttribute('aria-label', `移除 ${value}`);
      chip.append(remove);
      list.append(chip);
    });
  }

  function commit() {
    const raw = input.value;
    if (!raw.trim()) {
      setError('');
      return true;
    }
    const parts = raw
      .split(/[,，、\r\n]+/)
      .map((value) => value.trim())
      .filter((value) => value.length > 0);
    const additions = [];
    let message = '';
    for (const value of parts) {
      if (value.length > maxLen) {
        message = `每项不能超过 ${maxLen} 个字符。`;
        continue;
      }
      if (/[\u0000-\u001f\u007f]/.test(value)) {
        message = '内容不能包含控制字符。';
        continue;
      }
      if (validate) {
        const invalid = validate(value);
        if (invalid) {
          message = invalid;
          continue;
        }
      }
      if (items.includes(value) || additions.includes(value)) continue;
      if (items.length + additions.length >= maxItems) {
        message = `最多添加 ${maxItems} 项。`;
        continue;
      }
      additions.push(value);
    }
    if (message) {
      setError(message);
      return false;
    }
    items.push(...additions);
    input.value = '';
    setError('');
    render();
    return true;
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
    setError('');
    render();
    input.focus();
  });
  box.addEventListener('click', (event) => {
    if (event.target === box || event.target === list) input.focus();
  });
  input.addEventListener('keydown', (event) => {
    if (event.isComposing || event.keyCode === 229) return;
    if (['Enter', ',', '，', '、'].includes(event.key)) {
      event.preventDefault();
      commit();
    } else if (event.key === 'Backspace' && !input.value && items.length) {
      event.preventDefault();
      items.pop();
      setError('');
      render();
    }
  });
  input.addEventListener('blur', (event) => {
    const next = event.relatedTarget;
    if (next && next.nodeType === 1 && box.contains(next)) return;
    commit();
  });
  input.addEventListener('input', () => {
    if (!input.value.trim()) setError('');
  });
  input.addEventListener('paste', (event) => {
    const text = event.clipboardData ? event.clipboardData.getData('text') : '';
    if (!text || !/[,，、\n]/.test(text)) return;
    event.preventDefault();
    input.value = input.value + text.replace(/\r?\n+/g, '，');
    commit();
  });

  render();
  return {
    field,
    input,
    values: () => [...items],
    setValues(next = []) {
      items = [];
      next.forEach((value) => {
        const text = String(value).trim();
        if (text && !items.includes(text)) items.push(text);
      });
      input.value = '';
      setError('');
      render();
    },
    commit,
    focus: () => input.focus(),
  };
}

function collectSubscriptionCreateDialog(root, client) {
  openModal({
    title: '新增订阅',
    body: '<div class="modal-form"><div class="field"><label for="collect-new-subscription-name">订阅名称</label><input id="collect-new-subscription-name" autocomplete="off" spellcheck="false" placeholder="例如：cli_a/console"><p class="field-hint">格式：客户端标识/订阅标识。客户端配置文件必须使用同名条目。</p></div><div id="collect-new-subscription-models"></div><label class="check-row"><input type="checkbox" id="collect-new-subscription-enabled"><span>添加后立即启用</span></label><p class="field-error" id="collect-new-subscription-error" role="alert" hidden></p></div>',
    actions: [
      { label: '取消', variant: 'ghost' },
      {
        label: '添加',
        variant: 'primary',
        onClick: async () => {
          const nameInput = $('#collect-new-subscription-name');
          const enabledInput = $('#collect-new-subscription-enabled');
          const errorNode = $('#collect-new-subscription-error');
          if (!modelsField.commit()) return false;
          const models = modelsField.values();
          const name = nameInput ? nameInput.value.trim() : '';
          if (enabledInput && enabledInput.checked && models.length === 0) {
            if (errorNode) {
              errorNode.textContent = '启用订阅前必须填写至少一个模型。';
              errorNode.hidden = false;
            }
            return false;
          }
          if (errorNode) errorNode.hidden = true;
          try {
            await adminApi(`/collect/clients/${client.id}/subscriptions`, {
              method: 'POST',
              body: {
                name,
                models,
                enabled: Boolean(enabledInput && enabledInput.checked),
              },
            });
          } catch (err) {
            if (err instanceof ApiError && err.status === 401) return false;
            if (errorNode) {
              errorNode.textContent = collectErrorText(err, '添加失败。');
              errorNode.hidden = false;
            }
            return false;
          }
          closeModal();
          toast('订阅已添加。');
          await showClientDetail(root, client.id, { preserveScroll: true });
          return true;
        },
      },
    ],
  });
  const host = $('#collect-new-subscription-models');
  const modelsField = collectChipField({
    id: 'collect-new-subscription-models-input',
    label: '模型',
    hint: '这个订阅包含的模型。服务端写入 Key，并用于匹配推送规则。启用前必须填写至少一个模型。',
    placeholder: '输入模型，Enter 添加',
    maxItems: 32,
    maxLen: 256,
  });
  if (host) host.append(modelsField.field);
}

function collectSubscriptionsList(root, client, subscriptions) {
  const list = collectEl('div', 'subscription-list');
  if (!subscriptions.length) {
    list.append(
      collectEl('p', 'table-placeholder', '暂无订阅。点击“新增订阅”添加。开启“允许上报新订阅”后，客户端上报的未知订阅会自动新增。'),
    );
    return list;
  }
  subscriptions.forEach((subscription, index) => {
    list.append(collectSubscriptionCard(root, client, subscription, index));
  });
  return list;
}

function collectSubscriptionCard(root, client, subscription, index) {
  const enabled = Boolean(subscription.enabled);
  const card = collectEl(
    'article',
    `subscription-card${enabled ? ' is-enabled' : ''}`,
  );

  const head = collectEl('header', 'subscription-card-head');
  const titleWrap = collectEl('div', 'subscription-card-title');
  const title = collectEl('h3', 'mono', subscription.name);
  const meta = collectEl('p', 'subscription-card-meta');
  meta.append(
    collectBoolBadge(subscription.available, '客户端已上报', '客户端未上报'),
    collectBoolBadge(subscription.enabled, '已启用', '已停用'),
  );
  titleWrap.append(title, meta);

  const toggleLabel = collectEl('label', 'subscription-toggle');
  const enabledInput = document.createElement('input');
  enabledInput.type = 'checkbox';
  enabledInput.id = `collect-subscription-${index}-enabled`;
  enabledInput.checked = enabled;
  toggleLabel.append(enabledInput, collectEl('span', '', '启用'));

  head.append(titleWrap, toggleLabel);

  const body = collectEl('div', 'subscription-card-body');
  const modelsField = collectChipField({
    id: `collect-subscription-${index}-models`,
    label: '模型',
    hint: '这个订阅包含的模型。服务端写入 Key，并用于匹配推送规则。启用前必须填写至少一个模型。',
    placeholder: '输入模型，Enter 添加',
    values: Array.isArray(subscription.models) ? subscription.models : [],
    maxItems: 32,
    maxLen: 256,
  });
  body.append(modelsField.field);

  const foot = collectEl('footer', 'subscription-card-foot');
  const nameHint = collectEl(
    'p',
    'field-hint subscription-reported',
    '订阅名称创建后不能修改。要改名请删除后重新添加。',
  );
  const saveButton = collectButton('保存订阅', 'btn-primary btn-sm', null, save);
  const deleteButton = collectButton('删除', 'btn-danger-ghost btn-sm', null, remove);
  foot.append(nameHint, saveButton, deleteButton);

  const errorNode = collectEl('p', 'field-error', '');
  errorNode.setAttribute('role', 'alert');
  errorNode.hidden = true;

  card.append(head, body, foot, errorNode);

  async function save() {
    errorNode.hidden = true;
    if (!modelsField.commit()) return;
    const models = modelsField.values();
    if (enabledInput.checked && models.length === 0) {
      errorNode.textContent = '启用订阅前必须填写至少一个模型。';
      errorNode.hidden = false;
      modelsField.focus();
      return;
    }
    setBusy(saveButton, true);
    try {
      await adminApi(
        `/collect/clients/${client.id}/subscriptions/${subscription.id}`,
        {
          method: 'PUT',
          body: {
            enabled: enabledInput.checked,
            models,
          },
        },
      );
      toast('订阅已保存。');
      await showClientDetail(root, client.id, { preserveScroll: true });
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) return;
      errorNode.textContent = collectErrorText(err, '保存失败。');
      errorNode.hidden = false;
    } finally {
      setBusy(saveButton, false);
    }
  }

  async function remove() {
    const confirmed = await collectConfirm({
      title: '删除订阅',
      message: `确定删除订阅 “${subscription.name}” 吗？如果客户端仍上报这个订阅，且开启了“允许上报新订阅”，下次轮询会重新添加。`,
      confirmLabel: '删除',
      danger: true,
    });
    if (!confirmed) return;
    setBusy(deleteButton, true);
    try {
      await adminApi(`/collect/clients/${client.id}/subscriptions/${subscription.id}`, {
        method: 'DELETE',
      });
      toast('订阅已删除。');
      await showClientDetail(root, client.id, { preserveScroll: true });
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) return;
      toast(collectErrorText(err, '删除失败。'), 'error');
    } finally {
      setBusy(deleteButton, false);
    }
  }

  return card;
}

/* ---------- Batches view ---------- */

/* ---------- Batch page building blocks ---------- */

function collectPanel(title, description = '', actions = []) {
  const node = collectEl('section', 'panel');
  const head = collectEl('header', 'panel-head');
  const heading = collectEl('div', 'panel-heading');
  const copy = collectEl('div', 'panel-heading-copy');
  copy.append(collectEl('h2', '', title));
  if (description) copy.append(collectEl('p', '', description));
  heading.append(copy);
  const actionWrap = collectEl('div', 'panel-actions');
  actions.forEach((action) => actionWrap.append(action));
  head.append(heading, actionWrap);
  node.append(head);
  return { node, copy, titleNode: copy.querySelector('h2'), actions: actionWrap };
}

function collectFormHeading(title, description, onClose) {
  const wrap = collectEl('div', 'collect-form-head');
  const copy = collectEl('div', 'collect-form-head-copy');
  copy.append(collectEl('h3', '', title));
  if (description) copy.append(collectEl('p', 'field-hint', description));
  wrap.append(copy, collectButton('取消', 'btn-ghost btn-sm', null, onClose));
  return { node: wrap, titleNode: copy.querySelector('h3') };
}

function collectEmptyRow(colspan, text, actionLabel, onAction) {
  const row = document.createElement('tr');
  const cell = collectEl('td', 'table-placeholder');
  cell.colSpan = colspan;
  const wrap = collectEl('div', 'table-empty');
  wrap.append(collectEl('p', '', text));
  if (actionLabel && onAction) {
    wrap.append(collectButton(actionLabel, 'btn-secondary btn-sm', 'i-plus', onAction));
  }
  cell.append(wrap);
  row.append(cell);
  return row;
}

function collectTriggerBadge(trigger) {
  let className = 'badge badge-neutral';
  if (trigger === 'schedule') className = 'badge badge-info';
  else if (trigger === 'retry') className = 'badge badge-warning';
  return collectEl('span', className, collectTriggerLabel(trigger));
}

function collectScheduleName(schedule) {
  if (schedule && schedule.label) return schedule.label;
  if (schedule && schedule.id) return `定时采集 #${schedule.id}`;
  return '—';
}

function collectScheduleScope(schedule) {
  const clientCount = Array.isArray(schedule.client_ids) ? schedule.client_ids.length : 0;
  const subscriptions =
    Array.isArray(schedule.subscription_names) && schedule.subscription_names.length
      ? schedule.subscription_names.join(', ')
      : '全部订阅';
  return `客户端 ${clientCount} · ${subscriptions}`;
}

function collectClientCountsCell(batch) {
  const cell = document.createElement('td');
  cell.className = 'collect-counts';
  cell.setAttribute(
    'aria-label',
    `成功 ${batch.clients_ok}，失败 ${batch.clients_failed}，跳过 ${batch.clients_skipped}，总数 ${batch.clients_total}`,
  );
  const part = (value, className) =>
    collectEl('span', `collect-count ${className}`, String(value));
  const separator = () => collectEl('span', 'collect-count-sep', '/');
  cell.append(
    part(batch.clients_ok, 'is-ok'),
    separator(),
    part(batch.clients_failed, 'is-failed'),
    separator(),
    part(batch.clients_skipped, 'is-skipped'),
    separator(),
    part(batch.clients_total, 'is-total'),
  );
  return cell;
}

async function mountBatches(root) {
  if (!root) return;
  stopBatchTimer();
  const mountSeq = collectBatchMount;
  root.replaceChildren(collectEl('p', 'table-placeholder', '加载中…'));

  let clients = [];
  let batches = [];
  let schedules = [];
  let batchTotal = 0;
  let batchOffset = 0;
  const batchLimit = COLLECT_BATCHES_PAGE_SIZE;
  let collectSettings = {};
  try {
    const results = await Promise.all([
      adminApi('/collect/clients'),
      adminApi(`/collect/batches?limit=${batchLimit}&offset=${batchOffset}`),
      adminApi('/collect/settings'),
      adminApi('/collect/schedules'),
    ]);
    clients = Array.isArray(results[0]) ? results[0].slice() : [];
    const batchPage = results[1] && typeof results[1] === 'object' ? results[1] : {};
    batches = Array.isArray(batchPage.items) ? batchPage.items : [];
    batchTotal = typeof batchPage.total === 'number' ? batchPage.total : batches.length;
    collectSettings = results[2] && typeof results[2] === 'object' ? results[2] : {};
    schedules = results[3] && Array.isArray(results[3].items) ? results[3].items.slice() : [];
  } catch (err) {
    if (mountSeq !== collectBatchMount) return;
    if (err instanceof ApiError && err.status === 401) return;
    root.replaceChildren(collectEl('p', 'form-error', collectErrorText(err, '加载失败。')));
    return;
  }
  if (mountSeq !== collectBatchMount) return;
  root.replaceChildren();

  const scheduleById = new Map();
  const scheduleRows = new Map();

  function setScheduleItems(items) {
    schedules = Array.isArray(items) ? items.slice() : [];
    scheduleById.clear();
    schedules.forEach((schedule) => scheduleById.set(schedule.id, schedule));
  }

  setScheduleItems(schedules);

  /* ----- Page toolbar: one refresh for all lists ----- */

  const toolbar = collectEl('div', 'toolbar');
  const toolbarFields = collectEl('div', 'toolbar-fields');
  const batchTotalNode = collectEl('p', 'muted', '');
  toolbarFields.append(batchTotalNode);
  const toolbarActions = collectEl('div', 'toolbar-actions');
  const refreshButton = collectButton('刷新', 'btn-secondary', 'i-refresh', () => refreshAll());
  toolbarActions.append(refreshButton);
  toolbar.append(toolbarFields, toolbarActions);

  function updateBatchTotal() {
    const text = `共 ${batchTotal} 个批次`;
    batchTotalNode.textContent = `${text}。`;
    listFootTotal.textContent = text;
    listFoot.hidden = batchTotal === 0;
  }

  function updateBatchPager() {
    const pages = Math.max(1, Math.ceil(batchTotal / batchLimit));
    const page = Math.floor(batchOffset / batchLimit) + 1;
    batchPageLabel.textContent = `第 ${page} / ${pages} 页`;
    batchPrevButton.disabled = batchOffset <= 0;
    batchNextButton.disabled = batchOffset + batchLimit >= batchTotal;
  }

  /* ----- Scheduled collection panel ----- */

  const schedulePanel = collectPanel('定时采集', '按周期自动创建采集批次。', [
    collectButton('新增定时采集', 'btn-secondary', 'i-plus', () => openScheduleForm(null)),
  ]);

  let editingScheduleId = null;
  const scheduleFormPanel = collectEl('div', 'collect-inline-form');
  scheduleFormPanel.hidden = true;
  const scheduleFormHeading = collectFormHeading(
    '新增定时采集',
    '设置周期、参数和客户端。保存后到点自动创建批次。',
    closeScheduleForm,
  );
  const scheduleForm = collectEl('div', 'collect-schedule-form');
  const scheduleGrid = collectEl('div', 'form-row');

  const scheduleLabelField = collectEl('div', 'field');
  const scheduleLabel = collectEl('label', '', '名称');
  scheduleLabel.htmlFor = 'collect-schedule-label';
  const scheduleLabelInput = document.createElement('input');
  scheduleLabelInput.id = 'collect-schedule-label';
  scheduleLabelInput.name = 'label';
  scheduleLabelInput.maxLength = 100;
  scheduleLabelInput.autocomplete = 'off';
  scheduleLabelInput.spellcheck = false;
  scheduleLabelField.append(scheduleLabel, scheduleLabelInput);
  scheduleLabelField.append(collectEl('p', 'field-hint', '可选，最多 100 个字符。'));

  const scheduleExpressionField = collectEl('div', 'field');
  const scheduleExpressionLabel = collectEl('label', '', '周期表达式');
  scheduleExpressionLabel.append(collectEl('span', 'required', '*'));
  scheduleExpressionLabel.htmlFor = 'collect-schedule-expression';
  const scheduleExpressionInput = document.createElement('input');
  scheduleExpressionInput.id = 'collect-schedule-expression';
  scheduleExpressionInput.name = 'expression';
  scheduleExpressionInput.autocomplete = 'off';
  scheduleExpressionInput.spellcheck = false;
  scheduleExpressionInput.placeholder = '0 */30 * * * *';
  scheduleExpressionInput.setAttribute('aria-describedby', 'collect-schedule-expression-hint');
  scheduleExpressionField.append(scheduleExpressionLabel, scheduleExpressionInput);
  const scheduleExpressionHint = collectEl(
    'p',
    'field-hint',
    '使用 Cron 写法，6 段含秒。例如每 30 分钟：0 */30 * * * *。',
  );
  scheduleExpressionHint.id = 'collect-schedule-expression-hint';
  scheduleExpressionField.append(scheduleExpressionHint);

  const scheduleSubscriptionField = collectChipField({
    id: 'collect-schedule-subscriptions',
    label: '订阅',
    hint: '可选。留空表示全部订阅。',
    placeholder: '输入订阅名称，Enter 添加',
    maxItems: 32,
    maxLen: 97,
  });

  scheduleGrid.append(scheduleLabelField, scheduleExpressionField, scheduleSubscriptionField.field);

  const scheduleParams = collectBatchParamFields(collectSettings, {}, 'collect-schedule');
  const schedulePickerSlot = collectEl('div', 'collect-picker-slot');
  let schedulePicker = null;

  const scheduleEnabledField = collectEl('label', 'check-row');
  const scheduleEnabledInput = document.createElement('input');
  scheduleEnabledInput.type = 'checkbox';
  scheduleEnabledInput.id = 'collect-schedule-enabled';
  scheduleEnabledInput.checked = true;
  const scheduleEnabledCopy = collectEl('span');
  scheduleEnabledCopy.append(
    collectEl('strong', '', '启用定时采集'),
    collectEl('small', '', '停用后不会按周期创建批次。'),
  );
  scheduleEnabledField.append(scheduleEnabledInput, scheduleEnabledCopy);

  const scheduleErrorNode = collectEl('p', 'field-error', '');
  scheduleErrorNode.setAttribute('role', 'alert');
  scheduleErrorNode.hidden = true;
  const scheduleActions = collectEl('div', 'form-actions');
  const scheduleSaveButton = button('保存定时采集', 'btn-primary', saveSchedule);
  const scheduleSubmitHint = collectEl('p', 'field-hint', '');
  scheduleSubmitHint.hidden = true;
  scheduleActions.append(scheduleSaveButton, scheduleSubmitHint);
  scheduleForm.append(
    scheduleGrid,
    scheduleParams.node,
    schedulePickerSlot,
    scheduleEnabledField,
    scheduleErrorNode,
    scheduleActions,
  );
  scheduleFormPanel.append(scheduleFormHeading.node, scheduleForm);

  const scheduleScroll = collectEl('div', 'table-scroll');
  const scheduleTable = collectEl('table', 'data-table');
  scheduleTable.append(collectEl('caption', 'sr-only', '定时采集'));
  const scheduleHead = document.createElement('thead');
  const scheduleHeadRow = document.createElement('tr');
  ['名称', '周期', '下次运行', '状态', '上次批次', '上次跳过', '操作'].forEach((label) => {
    const th = collectEl('th', '', label);
    th.scope = 'col';
    scheduleHeadRow.append(th);
  });
  scheduleHead.append(scheduleHeadRow);
  const scheduleBody = document.createElement('tbody');
  scheduleTable.append(scheduleHead, scheduleBody);
  scheduleScroll.append(scheduleTable);
  schedulePanel.node.append(scheduleFormPanel, scheduleScroll);

  /* ----- Collection batch panel ----- */

  const batchPanel = collectPanel('批次记录', '显示手动发起和定时采集创建的批次。', [
    collectButton('新增批次', 'btn-primary', 'i-plus', openBatchForm),
  ]);

  const batchFormPanel = collectEl('div', 'collect-inline-form');
  batchFormPanel.hidden = true;
  const batchFormHeading = collectFormHeading(
    '新增采集批次',
    '选择客户端和订阅，立即创建一次采集。',
    closeBatchForm,
  );
  const form = collectEl('div', 'collect-form');
  const grid = collectEl('div', 'collect-grid');

  const labelField = collectEl('div', 'field');
  const labelLabel = collectEl('label', '', '标签');
  labelLabel.htmlFor = 'collect-batch-label';
  const labelInput = document.createElement('input');
  labelInput.id = 'collect-batch-label';
  labelInput.name = 'label';
  labelInput.maxLength = 100;
  labelInput.autocomplete = 'off';
  labelInput.spellcheck = false;
  labelField.append(labelLabel, labelInput);
  labelField.append(collectEl('p', 'field-hint', '可选，最多 100 个字符。'));

  const subscriptionField = collectChipField({
    id: 'collect-batch-subscriptions',
    label: '订阅',
    hint: '可选。留空表示全部订阅。',
    placeholder: '输入订阅名称，Enter 添加',
    maxItems: 32,
    maxLen: 97,
  });

  grid.append(labelField, subscriptionField.field);

  const batchParams = collectBatchParamFields(collectSettings, {}, 'collect-batch');
  const batchPickerSlot = collectEl('div', 'collect-picker-slot');
  let clientPicker = null;

  const errorNode = collectEl('p', 'field-error', '');
  errorNode.setAttribute('role', 'alert');
  errorNode.hidden = true;

  const formActions = collectEl('div', 'form-actions');
  const submitButton = button('创建批次', 'btn-primary', createBatch);
  const batchSubmitHint = collectEl('p', 'field-hint', '');
  batchSubmitHint.hidden = true;
  formActions.append(submitButton, batchSubmitHint);

  form.append(grid, batchParams.node, batchPickerSlot, errorNode, formActions);
  batchFormPanel.append(batchFormHeading.node, form);

  const listScroll = collectEl('div', 'table-scroll');
  const listTable = collectEl('table', 'data-table');
  listTable.append(collectEl('caption', 'sr-only', '采集批次'));
  const listHead = document.createElement('thead');
  const listHeadRow = document.createElement('tr');
  [
    '批次',
    '触发方式',
    '状态',
    '客户端（成功/失败/跳过/总数）',
    '创建时间',
    '开始时间',
    '完成时间',
    '推送',
  ].forEach((label) => {
    const th = collectEl('th', '', label);
    th.scope = 'col';
    listHeadRow.append(th);
  });
  listHead.append(listHeadRow);
  const listBody = document.createElement('tbody');
  listTable.append(listHead, listBody);
  listScroll.append(listTable);

  const listFoot = collectEl('footer', 'table-foot');
  const listFootTotal = collectEl('span', '', '共 0 个批次');
  const batchPager = document.createElement('nav');
  batchPager.className = 'pagination';
  batchPager.setAttribute('aria-label', '批次分页');
  const batchPrevButton = collectButton('', 'btn-icon btn-ghost', 'i-chevron-left', () => {
    changeBatchPage(-1);
  });
  batchPrevButton.setAttribute('aria-label', '上一页');
  batchPrevButton.title = '上一页';
  const batchPageLabel = collectEl('span', '', '第 1 / 1 页');
  batchPageLabel.setAttribute('aria-live', 'polite');
  const batchNextButton = collectButton('', 'btn-icon btn-ghost', 'i-chevron-right', () => {
    changeBatchPage(1);
  });
  batchNextButton.setAttribute('aria-label', '下一页');
  batchNextButton.title = '下一页';
  batchPager.append(batchPrevButton, batchPageLabel, batchNextButton);
  listFoot.append(listFootTotal, batchPager);
  batchPanel.node.append(batchFormPanel, listScroll, listFoot);

  root.append(toolbar, schedulePanel.node, batchPanel.node);

  /* ----- Client pickers and inline client creation ----- */

  function makeSchedulePicker(selectedIds) {
    return collectClientPicker(clients, selectedIds, updateScheduleSubmit, {
      onCreateClient: () => createClientInline(),
      allowUnreadyActive: true,
      emptyHint: '先新增客户端并勾选，才能保存定时采集。',
    });
  }

  function makeBatchPicker(selectedIds) {
    return collectClientPicker(clients, selectedIds, updateSubmit, {
      onCreateClient: () => createClientInline(),
    });
  }

  function installSchedulePicker(selectedIds) {
    schedulePicker = makeSchedulePicker(selectedIds);
    schedulePickerSlot.replaceChildren(schedulePicker.node);
  }

  function installBatchPicker(selectedIds) {
    clientPicker = makeBatchPicker(selectedIds);
    batchPickerSlot.replaceChildren(clientPicker.node);
  }

  function createClientInline() {
    collectCreateDialog(async (created) => {
      const client = created && created.client ? created.client : null;
      if (!client) return;
      clients.push(client);
      installSchedulePicker(schedulePicker.selected());
      installBatchPicker(clientPicker.selected());
      updateScheduleSubmit();
      updateSubmit();
    });
  }

  installSchedulePicker([]);
  installBatchPicker([]);

  function readyClientCount() {
    return clients.filter(
      (client) =>
        client.status === 'active' && (Number(client.configured_subscription_count) || 0) > 0,
    ).length;
  }

  function activeClientCount() {
    return clients.filter((client) => client.status === 'active').length;
  }

  function submitHintText(action, allowUnready = false) {
    if (!clients.length) return `先新增采集客户端并勾选，才能${action}。`;
    if (!activeClientCount()) {
      return '没有启用状态的客户端。请启用客户端；已吊销的客户端需新建。';
    }
    if (!allowUnready && !readyClientCount()) {
      return '没有可采集客户端。先在客户端详情中添加订阅并启用。';
    }
    return `勾选至少一个客户端后才能${action}。`;
  }

  function updateScheduleSubmit() {
    const selectedCount = schedulePicker ? schedulePicker.selected().length : 0;
    scheduleSaveButton.disabled = selectedCount === 0;
    scheduleSubmitHint.hidden = selectedCount > 0;
    scheduleSubmitHint.textContent = submitHintText('保存', true);
  }

  function updateSubmit() {
    const selectedCount = clientPicker ? clientPicker.selected().length : 0;
    submitButton.disabled = selectedCount === 0;
    batchSubmitHint.hidden = selectedCount > 0;
    batchSubmitHint.textContent = submitHintText('创建批次');
  }

  /* ----- Schedule form and list ----- */

  function openScheduleForm(schedule) {
    editingScheduleId = schedule ? schedule.id : null;
    scheduleFormHeading.titleNode.textContent = schedule ? '编辑定时采集' : '新增定时采集';
    scheduleLabelInput.value = schedule && schedule.label ? schedule.label : '';
    scheduleExpressionInput.value =
      schedule && schedule.expression ? schedule.expression : '0 */30 * * * *';
    scheduleSubscriptionField.setValues(
      schedule && Array.isArray(schedule.subscription_names) ? schedule.subscription_names : [],
    );
    scheduleParams.setValues(
      schedule
        ? {
            subscription_timeout_secs: Math.round(schedule.subscription_timeout_ms / 1000),
            budget_secs: Math.round(schedule.budget_ms / 1000),
            job_deadline_secs: schedule.job_deadline_secs,
          }
        : {
            subscription_timeout_secs: Math.round((Number(collectSettings.subscription_timeout_ms) || 5000) / 1000),
            budget_secs: Math.round((Number(collectSettings.budget_ms) || 60000) / 1000),
            job_deadline_secs: Number(collectSettings.job_deadline_secs) || 180,
          },
    );
    schedulePicker.setSelected(schedule ? schedule.client_ids : []);
    scheduleEnabledInput.checked = schedule ? Boolean(schedule.enabled) : true;
    scheduleErrorNode.hidden = true;
    scheduleFormPanel.hidden = false;
    updateScheduleSubmit();
    scheduleFormPanel.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
    window.setTimeout(() => scheduleLabelInput.focus(), 30);
  }

  function closeScheduleForm() {
    scheduleFormPanel.hidden = true;
    editingScheduleId = null;
    scheduleErrorNode.hidden = true;
  }

  async function saveSchedule() {
    const clientIds = schedulePicker.selected();
    if (!clientIds.length) {
      scheduleErrorNode.textContent = '请至少选择一个客户端。';
      scheduleErrorNode.hidden = false;
      return;
    }
    let params;
    try {
      params = scheduleParams.read();
    } catch (validationError) {
      scheduleErrorNode.textContent = validationError.message;
      scheduleErrorNode.hidden = false;
      return;
    }
    const expression = scheduleExpressionInput.value.trim();
    if (!expression) {
      scheduleErrorNode.textContent = '请填写周期表达式。';
      scheduleErrorNode.hidden = false;
      return;
    }
    if (!scheduleSubscriptionField.commit()) {
      scheduleErrorNode.textContent = '订阅输入有误。';
      scheduleErrorNode.hidden = false;
      return;
    }
    const subscriptionKeys = scheduleSubscriptionField.values();
    const body = {
      label: scheduleLabelInput.value.trim() || null,
      client_ids: clientIds,
      subscription_names: subscriptionKeys.length ? subscriptionKeys : null,
      ...params,
      expression,
      enabled: scheduleEnabledInput.checked,
    };
    scheduleErrorNode.hidden = true;
    setBusy(scheduleSaveButton, true);
    try {
      await adminApi(
        editingScheduleId
          ? `/collect/schedules/${editingScheduleId}`
          : '/collect/schedules',
        { method: editingScheduleId ? 'PATCH' : 'POST', body },
      );
      toast(editingScheduleId ? '定时采集已保存。' : '定时采集已创建。');
      const wasEditing = Boolean(editingScheduleId);
      if (!wasEditing) {
        scheduleLabelInput.value = '';
        scheduleExpressionInput.value = '0 */30 * * * *';
        scheduleSubscriptionField.setValues([]);
        schedulePicker.setSelected([]);
        scheduleEnabledInput.checked = true;
      }
      closeScheduleForm();
      await refreshSchedules();
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) return;
      scheduleErrorNode.textContent = collectErrorText(err, '保存失败。');
      scheduleErrorNode.hidden = false;
    } finally {
      setBusy(scheduleSaveButton, false);
      updateScheduleSubmit();
    }
  }

  async function refreshSchedules() {
    try {
      const data = await adminApi('/collect/schedules');
      setScheduleItems(data && Array.isArray(data.items) ? data.items : []);
      renderSchedules();
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) return;
      toast(collectErrorText(err, '刷新失败。'), 'error');
    }
  }

  function focusScheduleRow(scheduleId) {
    const row = scheduleRows.get(scheduleId);
    if (!row) {
      toast('该定时采集已删除。', 'error');
      return;
    }
    schedulePanel.node.scrollIntoView({ behavior: 'smooth', block: 'center' });
    row.classList.remove('is-highlighted');
    void row.offsetWidth;
    row.classList.add('is-highlighted');
    window.setTimeout(() => row.classList.remove('is-highlighted'), 1800);
  }

  function renderSchedules() {
    scheduleBody.replaceChildren();
    scheduleRows.clear();
    if (!schedules.length) {
      scheduleBody.append(
        collectEmptyRow(7, '还没有定时采集。', '新增定时采集', () => openScheduleForm(null)),
      );
      return;
    }
    schedules.forEach((schedule) => {
      const row = document.createElement('tr');
      row.dataset.scheduleId = String(schedule.id);
      scheduleRows.set(schedule.id, row);

      const nameCell = document.createElement('td');
      const nameWrap = collectEl('div', 'collect-schedule-name');
      nameWrap.append(
        collectEl('strong', '', schedule.label || '未命名'),
        collectEl('small', '', collectScheduleScope(schedule)),
      );
      nameCell.append(nameWrap);

      const lastBatchCell = document.createElement('td');
      if (schedule.last_batch_id) {
        const link = collectEl('a', 'mono', `批次 #${schedule.last_batch_id}`);
        link.href = `#/collect-batches/${schedule.last_batch_id}`;
        lastBatchCell.append(link);
      } else {
        lastBatchCell.append(document.createTextNode('—'));
      }
      const skipText = schedule.last_skip_reason
        ? `${collectSkipReason(schedule.last_skip_reason)} · ${fmtTime(schedule.last_skipped_at_ms)}`
        : '—';
      const skipCell = collectTextCell(skipText);
      if (schedule.last_skip_reason) skipCell.className = 'collect-skip';
      const actions = document.createElement('td');
      actions.className = 'cell-actions';
      const actionWrap = collectEl('div', 'row-actions');
      actionWrap.append(
        collectButton('立即运行', 'btn-secondary btn-sm', 'i-play', async () => {
          try {
            const created = await adminApi(`/collect/schedules/${schedule.id}/run`, {
              method: 'POST',
            });
            toast(`已创建批次 #${created.batch.id}。`);
            location.hash = `#/collect-batches/${created.batch.id}`;
          } catch (err) {
            if (err instanceof ApiError && err.status === 401) return;
            toast(collectErrorText(err, '运行失败。'), 'error');
          }
        }),
        collectButton('编辑', 'btn-ghost btn-sm', null, () => openScheduleForm(schedule)),
        collectButton(
          schedule.enabled ? '停用' : '启用',
          'btn-ghost btn-sm',
          null,
          async () => {
            try {
              await adminApi(`/collect/schedules/${schedule.id}`, {
                method: 'PATCH',
                body: {
                  label: schedule.label,
                  client_ids: schedule.client_ids,
                  subscription_names: schedule.subscription_names,
                  subscription_timeout_ms: schedule.subscription_timeout_ms,
                  budget_ms: schedule.budget_ms,
                  job_deadline_secs: schedule.job_deadline_secs,
                  expression: schedule.expression,
                  enabled: !schedule.enabled,
                },
              });
              toast(schedule.enabled ? '定时采集已停用。' : '定时采集已启用。');
              await refreshSchedules();
            } catch (err) {
              if (err instanceof ApiError && err.status === 401) return;
              toast(collectErrorText(err, '保存失败。'), 'error');
            }
          },
        ),
        collectButton('删除', 'btn-danger-ghost btn-sm', null, async () => {
          const confirmed = await collectConfirm({
            title: '删除定时采集',
            message: `确定删除定时采集 “${schedule.label || `#${schedule.id}`}” 吗？`,
            confirmLabel: '删除',
            danger: true,
          });
          if (!confirmed) return;
          try {
            await adminApi(`/collect/schedules/${schedule.id}`, { method: 'DELETE' });
            toast('定时采集已删除。');
            await refreshSchedules();
          } catch (err) {
            if (err instanceof ApiError && err.status === 401) return;
            toast(collectErrorText(err, '删除失败。'), 'error');
          }
        }),
      );
      actions.append(actionWrap);
      const statusCell = document.createElement('td');
      statusCell.append(collectBoolBadge(schedule.enabled, '启用', '已停用'));
      row.append(
        nameCell,
        collectTextCell(schedule.expression, 'mono'),
        collectTextCell(fmtTime(schedule.next_run_ms)),
        statusCell,
        lastBatchCell,
        skipCell,
        actions,
      );
      scheduleBody.append(row);
    });
  }

  /* ----- Batch form and list ----- */

  function openBatchForm() {
    batchFormPanel.hidden = false;
    errorNode.hidden = true;
    updateSubmit();
    batchFormPanel.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
    window.setTimeout(() => labelInput.focus(), 30);
  }

  function closeBatchForm() {
    batchFormPanel.hidden = true;
    errorNode.hidden = true;
  }

  function collectTriggerCell(batch) {
    const cell = document.createElement('td');
    cell.className = 'collect-trigger-cell';
    cell.append(collectTriggerBadge(batch.trigger));
    if (batch.schedule_id) {
      const schedule = scheduleById.get(batch.schedule_id);
      const link = collectEl(
        'a',
        'collect-schedule-link',
        collectScheduleName(schedule || { id: batch.schedule_id }),
      );
      link.href = '#/collect-batches';
      link.addEventListener('click', (event) => {
        event.preventDefault();
        focusScheduleRow(batch.schedule_id);
      });
      cell.append(link);
    }
    return cell;
  }

  function renderList(items) {
    listBody.replaceChildren();
    if (!items.length) {
      listBody.append(collectEmptyRow(8, '还没有采集批次。', '新增批次', openBatchForm));
      return;
    }
    items.forEach((batch) => {
      const row = document.createElement('tr');
      const batchCell = document.createElement('td');
      const link = collectEl('a', 'mono', `#${batch.id}`);
      link.href = `#/collect-batches/${batch.id}`;
      batchCell.append(link);
      if (batch.label) batchCell.append(collectEl('small', 'collect-batch-label', batch.label));
      const statusCell = document.createElement('td');
      statusCell.append(badge(batch.status));
      if (batch.status === 'failed' && batch.note) {
        statusCell.append(
          collectEl('small', 'collect-batch-label', collectBatchNote(batch.note)),
        );
      }
      row.append(
        batchCell,
        collectTriggerCell(batch),
        statusCell,
        collectClientCountsCell(batch),
        collectTextCell(fmtTime(batch.created_at_ms)),
        collectTextCell(fmtTime(batch.started_at_ms)),
        collectTextCell(fmtTime(batch.finished_at_ms)),
        collectTextCell(
          batch.push_run_id === null || batch.push_run_id === undefined
            ? '—'
            : `#${batch.push_run_id}`,
        ),
      );
      listBody.append(row);
    });
  }

  function applyBatchPage(data, offset) {
    const items = data && Array.isArray(data.items) ? data.items : [];
    batchTotal = data && typeof data.total === 'number' ? data.total : items.length;
    if (batchTotal > 0) {
      const lastOffset = Math.floor((batchTotal - 1) / batchLimit) * batchLimit;
      if (offset > lastOffset) return lastOffset;
    }
    batchOffset = batchTotal > 0 ? offset : 0;
    renderList(items);
    updateBatchTotal();
    updateBatchPager();
    return null;
  }

  async function loadBatchPage(offset) {
    const data = await adminApi(`/collect/batches?limit=${batchLimit}&offset=${offset}`);
    if (mountSeq !== collectBatchMount) return;
    const clamped = applyBatchPage(data, offset);
    if (clamped !== null) await loadBatchPage(clamped);
  }

  async function changeBatchPage(delta) {
    if (mountSeq !== collectBatchMount) return;
    const next = batchOffset + delta * batchLimit;
    if (next < 0 || next >= batchTotal) return;
    batchPrevButton.disabled = true;
    batchNextButton.disabled = true;
    listScroll.classList.add('is-loading');
    listScroll.setAttribute('aria-busy', 'true');
    try {
      await loadBatchPage(next);
      if (mountSeq !== collectBatchMount) return;
      listScroll.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
    } catch (err) {
      if (mountSeq !== collectBatchMount) return;
      if (err instanceof ApiError && err.status === 401) return;
      toast(collectErrorText(err, '加载失败。'), 'error');
    } finally {
      if (mountSeq === collectBatchMount) {
        listScroll.classList.remove('is-loading');
        listScroll.removeAttribute('aria-busy');
        updateBatchPager();
      }
    }
  }

  async function refresh() {
    if (mountSeq !== collectBatchMount) return;
    try {
      await loadBatchPage(batchOffset);
    } catch (err) {
      if (mountSeq !== collectBatchMount) return;
      if (err instanceof ApiError && err.status === 401) return;
      toast(collectErrorText(err, '刷新失败。'), 'error');
    }
  }

  async function refreshAll() {
    if (mountSeq !== collectBatchMount) return;
    const scheduleSelection = schedulePicker.selected();
    const batchSelection = clientPicker.selected();
    setRefreshBusy(refreshButton, true);
    try {
      const results = await Promise.all([
        adminApi(`/collect/batches?limit=${batchLimit}&offset=${batchOffset}`),
        adminApi('/collect/schedules'),
        adminApi('/collect/clients'),
      ]);
      if (mountSeq !== collectBatchMount) return;
      const batchPage = results[0] && typeof results[0] === 'object' ? results[0] : {};
      const clamped = applyBatchPage(batchPage, batchOffset);
      if (clamped !== null) await loadBatchPage(clamped);
      setScheduleItems(
        results[1] && Array.isArray(results[1].items) ? results[1].items : [],
      );
      renderSchedules();
      const nextClients = Array.isArray(results[2]) ? results[2].slice() : clients;
      clients = nextClients;
      installSchedulePicker(scheduleSelection);
      installBatchPicker(batchSelection);
      updateScheduleSubmit();
      updateSubmit();
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) return;
      toast(collectErrorText(err, '刷新失败。'), 'error');
    } finally {
      if (mountSeq === collectBatchMount) setRefreshBusy(refreshButton, false);
    }
  }

  async function createBatch() {
    errorNode.hidden = true;
    const clientIds = clientPicker.selected();
    if (!clientIds.length) {
      errorNode.textContent = '请至少选择一个客户端。';
      errorNode.hidden = false;
      return;
    }
    const label = labelInput.value.trim();
    if (!subscriptionField.commit()) {
      errorNode.textContent = '订阅输入有误。';
      errorNode.hidden = false;
      return;
    }
    const subscriptionKeys = subscriptionField.values();
    let overrides;
    try {
      overrides = batchParams.read();
    } catch (validationError) {
      errorNode.textContent = validationError.message;
      errorNode.hidden = false;
      return;
    }
    setBusy(submitButton, true);
    try {
      const created = await adminApi('/collect/batches', {
        method: 'POST',
        body: {
          label: label || null,
          client_ids: clientIds,
          subscription_names: subscriptionKeys.length ? subscriptionKeys : null,
          ...overrides,
        },
      });
      const jobs = Array.isArray(created.jobs) ? created.jobs : [];
      const skipped = Array.isArray(created.skipped) ? created.skipped : [];
      const summary = `已创建 #${created.batch.id}：任务 ${jobs.length}，跳过 ${skipped.length}。`;
      if (skipped.length) {
        const reasons = skipped.map((item) => {
          const client = clients.find((known) => known.id === item.client_id);
          return `${client ? client.name : item.client_id} ${collectSkipReason(item.reason)}`;
        });
        toast(`${summary} ${reasons.join('；')}`, 'warning');
      } else {
        toast(summary);
      }
      labelInput.value = '';
      subscriptionField.setValues([]);
      clientPicker.setSelected([]);
      batchParams.reset();
      closeBatchForm();
      batchOffset = 0;
      await refresh();
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) return;
      errorNode.textContent = collectErrorText(err, '创建失败。');
      errorNode.hidden = false;
    } finally {
      setBusy(submitButton, false);
      updateSubmit();
    }
  }

  renderSchedules();
  updateBatchTotal();
  updateBatchPager();
  renderList(batches);
  updateScheduleSubmit();
  updateSubmit();
}

/* ---------- Batch detail ---------- */

async function mountBatchDetail(root, id, options = {}) {
  if (!root) return;
  stopBatchTimer();
  const preserveScroll = Boolean(options.preserveScroll);
  const mountSeq = collectBatchMount;
  if (!preserveScroll) {
    root.replaceChildren(collectEl('p', 'table-placeholder', '加载中…'));
  }

  let detail;
  let detailSchedules = [];
  let detailClients = [];
  let detailSettings = null;
  try {
    const results = await Promise.all([
      adminApi(`/collect/batches/${id}`),
      adminApi('/collect/schedules').catch(() => null),
      adminApi('/collect/clients').catch(() => []),
      adminApi('/collect/settings').catch(() => null),
    ]);
    detail = results[0];
    detailSchedules =
      results[1] && Array.isArray(results[1].items) ? results[1].items : [];
    detailClients = Array.isArray(results[2]) ? results[2] : [];
    detailSettings =
      results[3] && typeof results[3] === 'object' ? results[3] : null;
  } catch (err) {
    if (mountSeq !== collectBatchMount) return;
    if (err instanceof ApiError && err.status === 401) return;
    root.replaceChildren();
    if (err instanceof ApiError && err.status === 404) {
      root.append(collectEl('p', 'table-placeholder', '批次不存在。'));
    } else {
      root.append(collectEl('p', 'form-error', collectErrorText(err, '加载失败。')));
    }
    return;
  }
  if (mountSeq !== collectBatchMount) return;

  const batch = detail.batch;
  const jobs = Array.isArray(detail.jobs) ? detail.jobs : [];
  const graceRaw = detailSettings ? Number(detailSettings.result_grace_secs) : NaN;
  const graceSecs = Number.isFinite(graceRaw) ? graceRaw : null;
  const subscriptionSchedule =
    batch.schedule_id === null || batch.schedule_id === undefined
      ? null
      : detailSchedules.find((item) => item.id === batch.schedule_id) || null;
  // Capture the position after the request but before the old content is
  // removed. Reading scrollY after clearing the root forces layout and
  // clamps the position to the top.
  const scrollY = window.scrollY;
  root.replaceChildren();

  const toolbar = collectEl('div', 'toolbar');
  const toolbarFields = collectEl('div', 'toolbar-fields');
  toolbarFields.append(
    button('返回列表', 'btn-ghost', () => {
      location.hash = '#/collect-batches';
    }),
  );
  toolbar.append(toolbarFields);

  const infoPanel = collectEl('section', 'panel');
  const infoHead = collectEl('header', 'panel-head');
  const infoHeading = collectEl('div');
  const title = batch.label ? `批次 #${batch.id} · ${batch.label}` : `批次 #${batch.id}`;
  const triggerParts = [`触发方式 ${collectTriggerLabel(batch.trigger)}`];
  if (batch.schedule_id) {
    triggerParts.push(
      `定时采集 ${collectScheduleName(subscriptionSchedule || { id: batch.schedule_id })}`,
    );
  } else if (batch.requested_by) {
    triggerParts.push(`发起人 ${batch.requested_by}`);
  }
  infoHeading.append(
    collectEl('h2', '', title),
    collectEl('p', '', triggerParts.join(' · ')),
  );
  const clientById = new Map(detailClients.map((client) => [client.id, client]));
  infoHead.append(infoHeading, badge(batch.status));
  const stats = collectEl('div', 'collect-detail-stats');
  [
    ['成功', batch.clients_ok, 'ok'],
    ['失败', batch.clients_failed, 'failed'],
    ['跳过', batch.clients_skipped, 'skipped'],
    ['总数', batch.clients_total, 'total'],
  ].forEach(([label, value, kind]) => {
    const stat = collectEl('div', `collect-stat is-${kind}`);
    stat.append(
      collectEl('span', 'collect-stat-label', label),
      collectEl('strong', 'collect-stat-value', String(value)),
    );
    stats.append(stat);
  });
  const infoList = collectEl('dl', 'collect-detail-meta');
  if (batch.schedule_id) {
    collectDefinition(
      infoList,
      '定时采集',
      collectScheduleName(subscriptionSchedule || { id: batch.schedule_id }),
    );
  }
  collectDefinition(infoList, '单订阅执行时限', collectMillisAsSeconds(batch.subscription_timeout_ms));
  collectDefinition(infoList, '采集总时长', collectMillisAsSeconds(batch.budget_ms));
  collectDefinition(
    infoList,
    '结果等待时限',
    typeof batch.job_deadline_secs === 'number'
      ? `${batch.job_deadline_secs} 秒`
      : '—',
  );
  if (graceSecs !== null) {
    collectDefinition(infoList, '结果宽限', `${graceSecs} 秒`);
    if (typeof batch.job_deadline_secs === 'number') {
      collectDefinition(
        infoList,
        '最晚过期时间',
        fmtTime(batch.created_at_ms + (batch.job_deadline_secs + graceSecs) * 1000),
      );
    }
  }
  collectDefinition(infoList, '创建时间', fmtTime(batch.created_at_ms));
  collectDefinition(infoList, '开始时间', fmtTime(batch.started_at_ms));
  collectDefinition(infoList, '完成时间', fmtTime(batch.finished_at_ms));
  if (batch.note) collectDefinition(infoList, '备注', collectBatchNote(batch.note));
  infoPanel.append(infoHead, stats, infoList);

  const actionBar = collectEl('div', 'toolbar');
  const actionFields = collectEl('div', 'toolbar-fields');
  const statusNode = collectEl('p', 'muted', '');
  actionFields.append(statusNode);
  const actionButtons = collectEl('div', 'toolbar-actions');
  actionBar.append(actionFields, actionButtons);

  const jobsPanel = section('任务结果');
  const jobList = collectEl('div', 'collect-job-list');
  if (!jobs.length) {
    jobList.append(collectEl('p', 'table-placeholder', '没有任务。'));
  } else {
    jobs.forEach((entry) => {
      jobList.append(renderJobCard(entry, clientById));
    });
  }
  jobsPanel.append(jobList);

  root.replaceChildren(toolbar, infoPanel, actionBar, jobsPanel);
  const restoreScroll = () => {
    const html = document.documentElement;
    const behavior = html.style.scrollBehavior;
    html.style.scrollBehavior = 'auto';
    window.scrollTo(0, scrollY);
    html.style.scrollBehavior = behavior;
  };
  if (preserveScroll) {
    restoreScroll();
    window.requestAnimationFrame(restoreScroll);
  }
  renderActions();

  if (
    (batch.status === 'queued' || batch.status === 'running') &&
    !document.hidden
  ) {
    collectBatchTimer = window.setTimeout(() => {
      collectBatchTimer = null;
      if (mountSeq !== collectBatchMount) return;
      mountBatchDetail(root, id, { preserveScroll: true });
    }, 3000);
  }

  function reload() {
    return mountBatchDetail(root, id, { preserveScroll: true });
  }

  function renderPushSuccess(summary) {
    const message = `推送完成：推送记录 #${summary.run.id}，状态 ${collectRunStatusLabel(summary.run.status)}。`;
    toast(message);
    reload();
  }

  async function showPushPreview(triggerButton, isPartial) {
    const existing = actionBar.querySelector('.collect-push-preview');
    if (existing) existing.remove();
    setBusy(triggerButton, true);
    let preview;
    try {
      preview = await adminApi('/push/preview');
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) return;
      toast(collectErrorText(err, '无法加载推送预览。'), 'error');
      return;
    } finally {
      setBusy(triggerButton, false);
    }
    renderPushPreview(preview, isPartial);
  }

  function renderPushPreview(preview, isPartial) {
    const block = collectEl('div', 'collect-push-preview');
    block.append(collectEl('p', '', '推送预览'));
    const channels = Array.isArray(preview.channels) ? preview.channels : [];
    const channelList = document.createElement('ul');
    if (!channels.length) {
      channelList.append(collectEl('li', '', '没有匹配的渠道。'));
    }
    channels.forEach((channel) => {
      const name = channel.name ? ` · ${channel.name}` : '';
      channelList.append(
        collectEl(
          'li',
          '',
          `渠道 ${channel.channel_id}${name} · 匹配 Key ${channel.matching_key_count} · 写入模式 ${collectKeyModeLabel(channel.key_mode)}`,
        ),
      );
    });
    const unmatched = Array.isArray(preview.unmatched) ? preview.unmatched.length : 0;
    block.append(channelList, collectEl('p', '', `未匹配 Key 数量：${unmatched}`));

    let checkInput = null;
    if (isPartial) {
      const checkLabel = document.createElement('label');
      checkLabel.className = 'check-row';
      checkInput = document.createElement('input');
      checkInput.type = 'checkbox';
      checkLabel.append(
        checkInput,
        document.createTextNode(
          '本批次存在未完成或跳过的客户端，仍要推送当前全部有效 Key？',
        ),
      );
      block.append(checkLabel);
    }

    const confirmButton = button('确认推送', 'btn-primary', async () => {
      if (checkInput && !checkInput.checked) return;
      await push({ confirm_partial: isPartial }, confirmButton);
    });
    if (checkInput) {
      confirmButton.disabled = true;
      checkInput.addEventListener('change', () => {
        confirmButton.disabled = !checkInput.checked;
      });
    }
    block.append(confirmButton);
    actionBar.append(block);
  }

  async function push(payload, triggerButton) {
    setBusy(triggerButton, true);
    try {
      const summary = await adminApi(`/collect/batches/${id}/push`, {
        method: 'POST',
        body: payload,
      });
      renderPushSuccess(summary);
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) return;
      if (err instanceof ApiError && err.code === 'confirm_partial_required') {
        await showPushPreview(triggerButton, true);
        statusNode.textContent = '本批次需要确认后才能推送。';
        return;
      }
      toast(collectErrorText(err, '推送失败。'), 'error');
    } finally {
      setBusy(triggerButton, false);
    }
  }

  function renderActions() {
    const hasRetryable = jobs.some(
      (entry) =>
        entry.job &&
        (entry.job.status === 'failed' ||
          entry.job.status === 'expired' ||
          entry.job.status === 'partial'),
    );
    if (hasRetryable) {
      const retryButton = button('重试失败客户端', 'btn-secondary', async () => {
        setBusy(retryButton, true);
        try {
          const created = await adminApi(`/collect/batches/${id}/retry`, {
            method: 'POST',
          });
          toast(`已创建重试批次 #${created.batch.id}。`);
          location.hash = `#/collect-batches/${created.batch.id}`;
        } catch (err) {
          if (err instanceof ApiError && err.status === 401) return;
          toast(collectErrorText(err, '重试失败。'), 'error');
        } finally {
          setBusy(retryButton, false);
        }
      });
      actionButtons.append(retryButton);
    }

    if (batch.status === 'queued' || batch.status === 'running') {
      const cancelButton = button('取消批次', 'btn-danger-ghost', async () => {
        if (!window.confirm('确定取消这个批次吗？')) return;
        setBusy(cancelButton, true);
        try {
          await adminApi(`/collect/batches/${id}/cancel`, { method: 'POST' });
          toast('批次已取消。');
          await reload();
        } catch (err) {
          if (err instanceof ApiError && err.status === 401) return;
          toast(collectErrorText(err, '取消失败。'), 'error');
        } finally {
          setBusy(cancelButton, false);
        }
      });
      actionButtons.append(cancelButton);
    }

    if (batch.status === 'success' || batch.status === 'partial') {
      const pushButton = button('推送到 NewAPI', 'btn-primary', async () => {
        await showPushPreview(pushButton, batch.status === 'partial');
      });
      actionButtons.append(pushButton);
    } else {
      const disabledPush = button('推送到 NewAPI', 'btn-secondary', null);
      disabledPush.disabled = true;
      disabledPush.title =
        batch.status === 'queued' || batch.status === 'running'
          ? '批次尚未完成，完成后再推送。'
          : '该批次的最终状态不能推送。';
      disabledPush.setAttribute('aria-label', disabledPush.title);
      actionButtons.append(disabledPush);
    }
  }
}

function renderJobCard(entry, clientById) {
  const job = entry.job || {};
  const items = Array.isArray(entry.items) ? entry.items : [];
  const card = collectEl('article', 'collect-job-card');
  const head = collectEl('header', 'collect-job-head');
  const title = collectEl('div', 'collect-job-title');
  const client = clientById.get(job.client_id);
  title.append(
    collectEl('strong', '', client ? client.name : `客户端 ${job.client_id}`),
    collectEl('span', 'collect-job-uid-label', '任务编号'),
    collectEl('code', 'mono', job.job_uid || '—'),
  );
  head.append(title, badge(job.status));

  const meta = collectEl('dl', 'collect-job-meta');
  const facts = [
    ['尝试', String(job.attempt)],
    ['领取', fmtTime(job.delivered_at_ms)],
    ['结果截止', fmtTime(job.deadline_at_ms)],
    ['完成', fmtTime(job.finished_at_ms)],
  ];
  if (job.error_code) facts.push(['原因', collectBatchNote(job.error_code)]);
  if (job.error) facts.push(['详情', job.error]);
  facts.forEach(([label, value]) => collectDefinition(meta, label, value));

  card.append(head, meta, renderJobItems(items, job));
  return card;
}

function renderJobItems(items, job = {}) {
  const table = collectEl('table', 'data-table collect-items-table');
  table.append(collectEl('caption', 'sr-only', '采集结果'));
  const thead = document.createElement('thead');
  const headRow = document.createElement('tr');
  ['订阅', '状态', '模型', 'KEY 指纹', '错误'].forEach((label) => {
    const th = collectEl('th', '', label);
    th.scope = 'col';
    headRow.append(th);
  });
  thead.append(headRow);
  const tbody = document.createElement('tbody');
  if (!items.length) {
    const waitingText =
      job.status === 'queued'
        ? '等待客户端上报订阅。客户端上报后，下次轮询会领取任务。'
        : job.status === 'delivered'
          ? '等待客户端返回结果。'
          : '没有结果项。';
    tbody.append(collectPlaceholderRow(5, waitingText));
  } else {
    items.forEach((item) => {
      const row = document.createElement('tr');
      const statusCell = document.createElement('td');
      statusCell.append(badge(item.status));
      const errorCell = document.createElement('td');
      errorCell.append(
        collectEl(
          'span',
          '',
          item.error_code
            ? collectLabel(COLLECT_ITEM_ERROR_LABELS, item.error_code)
            : '—',
        ),
      );
      if (item.error) {
        errorCell.append(collectEl('small', 'collect-error-text', item.error));
      }
      row.append(
        collectTextCell(item.name || '—', 'mono'),
        statusCell,
        collectTextCell(collectJoin(item.models) || '—'),
        collectTextCell(item.key_fingerprint || '—', 'mono'),
        errorCell,
      );
      tbody.append(row);
    });
  }
  table.append(thead, tbody);
  return table;
}

window.addEventListener('hashchange', stopBatchTimer);
window.CollectUI = { mountClients, mountBatches, mountBatchDetail };
