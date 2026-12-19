use axum::body::Body;
use axum::http::header::CONTENT_TYPE;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

use newapi_keyhub::api::router;
use newapi_keyhub::assets;
use newapi_keyhub::config::Config;
use newapi_keyhub::state::AppState;
use newapi_keyhub::store::Db;

fn test_app() -> axum::Router {
    let db = Db::in_memory().expect("in-memory db");
    let config = Config {
        bind_addr: "127.0.0.1:0".into(),
        base_path: String::new(),
        database_path: ":memory:".into(),
        push_schedules: vec!["00:00:00".into()],
        newapi_timeout_secs: 5,
        push_max_attempts: 2,
        push_retry_delay_ms: 1,
    };
    let state = AppState::new(config, db).expect("app state");
    router(state)
}

#[test]
fn index_has_collect_nav_and_script() {
    assert!(assets::INDEX_HTML.contains("data-view=\"collect-clients\""));
    assert!(assets::INDEX_HTML.contains("data-view=\"collect-batches\""));
    assert!(assets::INDEX_HTML.contains("static/collect.js"));
    assert!(!assets::INDEX_HTML.contains("/static/"));
}

#[test]
fn collect_js_has_mount_functions() {
    assert!(assets::COLLECT_JS.contains("mountClients"));
    assert!(assets::COLLECT_JS.contains("mountBatches"));
    assert!(assets::COLLECT_JS.contains("mountBatchDetail"));
}

#[test]
fn collect_js_assigns_all_mount_functions() {
    assert!(
        assets::COLLECT_JS
            .contains("window.CollectUI = { mountClients, mountBatches, mountBatchDetail };")
    );
}

#[test]
fn collect_js_has_batch_flow() {
    assert!(assets::COLLECT_JS.contains("mountBatches"));
    assert!(assets::COLLECT_JS.contains("mountBatchDetail"));
    assert!(assets::COLLECT_JS.contains("confirm_partial"));
}

#[test]
fn collect_js_has_push_confirmation_and_push_run_link() {
    assert!(assets::COLLECT_JS.contains("confirm_partial"));
    assert!(assets::COLLECT_JS.contains("push_run_id"));
}

#[test]
fn collect_js_shows_push_preview_before_push() {
    assert!(assets::COLLECT_JS.contains("/push/preview"));
    assert!(assets::COLLECT_JS.contains("matching_key_count"));
    assert!(assets::COLLECT_JS.contains("key_mode"));
}

#[test]
fn collect_js_has_batch_auto_refresh() {
    assert!(assets::COLLECT_JS.contains("setTimeout"));
    assert!(assets::COLLECT_JS.contains("stopBatchTimer"));
}

#[test]
fn collect_js_navigates_to_retry_batch() {
    assert!(assets::COLLECT_JS.contains("#/collect-batches/"));
}

#[test]
fn collect_js_has_no_inner_html_assignment() {
    assert!(!assets::COLLECT_JS.contains(".innerHTML ="));
    assert!(!assets::COLLECT_JS.contains(".innerHTML="));
    let start = assets::APP_JS
        .find("function bindChipInput")
        .expect("shared chip input helper");
    let rest = &assets::APP_JS[start..];
    let end = rest
        .find("function ruleChip")
        .expect("end of chip input helper");
    let helper = &rest[..end];
    assert!(helper.contains("list.replaceChildren()"));
    assert!(!helper.contains("innerHTML"));
}

#[test]
fn collect_subscription_chip_fields_validate_subscription_names() {
    assert!(assets::COLLECT_JS.contains("function collectValidateSubscriptionName"));
    assert_eq!(
        assets::COLLECT_JS
            .matches("validate: collectValidateSubscriptionName")
            .count(),
        3
    );
}

#[test]
fn app_js_route_regex_accepts_collect_views() {
    assert!(assets::APP_JS.contains(r"/^#\/([a-z0-9-]+)(?:\/(\d+))?/"));
    assert!(assets::APP_JS.contains("'collect-clients': {"));
    assert!(assets::APP_JS.contains("'collect-batches': {"));
    assert!(assets::APP_JS.contains("CollectUI.mountClients"));
    assert!(assets::APP_JS.contains("CollectUI.mountBatches"));
    assert!(assets::APP_JS.contains("CollectUI.mountBatchDetail"));
}

#[test]
fn app_js_route_regex_has_view_and_id_groups() {
    assert!(assets::APP_JS.contains("([a-z0-9-]+)"));
    assert!(assets::APP_JS.contains(r"(\d+)"));
    assert!(assets::APP_JS.contains(r"(?:\/(\d+))?"));
}

#[test]
fn collect_js_shows_client_presence() {
    assert!(assets::COLLECT_JS.contains("COLLECT_PRESENCE_LABELS"));
    assert!(assets::COLLECT_JS.contains("在线状态"));
    assert!(assets::COLLECT_JS.contains("采集中"));
}

#[test]
fn settings_page_has_collect_panel() {
    assert!(assets::INDEX_HTML.contains("settings-collect-title"));
    assert!(assets::INDEX_HTML.contains("collect-settings-enabled"));
    assert!(assets::INDEX_HTML.contains("collect-settings-allow-new"));
    assert!(assets::INDEX_HTML.contains("collect-settings-allow-new-hint"));
    assert!(assets::APP_JS.contains("renderCollectSettings"));
    assert!(assets::APP_JS.contains("allow_new_subscriptions"));
    assert!(assets::APP_JS.contains("toggleCollectAllowNew"));
    assert!(assets::APP_JS.contains("adminApi('/collect/settings')"));
}

#[test]
fn collect_js_renders_a_compact_client_detail() {
    assert!(assets::COLLECT_JS.contains("collect-client-name-row"));
    assert!(assets::COLLECT_JS.contains("collect-client-subline"));
    assert!(assets::COLLECT_JS.contains("collectClientStat"));
    assert!(assets::COLLECT_JS.contains("collectRelativeTime"));
    assert!(assets::COLLECT_JS.contains("最近上报失败"));
    assert!(assets::COLLECT_JS.contains("令牌指纹只显示哈希前 8 位"));
    assert!(assets::STYLE_CSS.contains(".collect-client-name-row"));
    assert!(assets::STYLE_CSS.contains(".collect-client-subline"));
    assert!(assets::STYLE_CSS.contains(".collect-stat-hint"));
}

#[test]
fn collect_js_edits_a_client_in_a_modal() {
    assert!(assets::COLLECT_JS.contains("collectClientEditDialog"));
    assert!(assets::COLLECT_JS.contains("编辑客户端"));
    assert!(assets::COLLECT_JS.contains("collect-client-edit-host"));
    assert!(assets::COLLECT_JS.contains("collectClientEditForm"));
}

#[test]
fn collect_js_labels_waiting_and_timeout_reasons() {
    assert!(assets::COLLECT_JS.contains("subscription_not_reported: '客户端未上报订阅'"));
    assert!(assets::COLLECT_JS.contains("result_timeout: '结果等待超时'"));
}

#[test]
fn collect_js_labels_all_item_errors() {
    assert!(assets::COLLECT_JS.contains("missing_item: '客户端未返回该订阅'"));
    assert!(assets::COLLECT_JS.contains("internal: '服务端内部错误'"));
}

#[test]
fn collect_js_keeps_revoked_clients_revoked() {
    assert!(assets::COLLECT_JS.contains("client.status === 'revoked'"));
    assert!(assets::COLLECT_JS.contains("revokedOption"));
    assert!(assets::COLLECT_JS.contains("if (client.status !== 'revoked')"));
    assert!(assets::COLLECT_JS.contains("body.status = statusSelect.value;"));
}

#[test]
fn collect_js_does_not_probe_modal_open_for_token_handoff() {
    assert!(!assets::COLLECT_JS.contains("$('#modal').open"));
    assert!(assets::COLLECT_JS.contains("createModalClosed"));
    assert!(assets::COLLECT_JS.contains("showPendingToken"));
}

#[test]
fn index_loads_app_js_before_collect_js_with_defer() {
    let app_tag = "<script src=\"static/app.js\" defer></script>";
    let collect_tag = "<script src=\"static/collect.js\" defer></script>";
    let app_pos = assets::INDEX_HTML.find(app_tag).expect("app.js script tag");
    let collect_pos = assets::INDEX_HTML
        .find(collect_tag)
        .expect("collect.js script tag");
    assert!(app_pos < collect_pos);
}

#[test]
fn index_has_collect_view_panels() {
    assert!(assets::INDEX_HTML.contains("data-view-panel=\"collect-clients\""));
    assert!(assets::INDEX_HTML.contains("data-view-panel=\"collect-batches\""));
    assert!(assets::INDEX_HTML.contains("id=\"collect-clients-root\""));
    assert!(assets::INDEX_HTML.contains("id=\"collect-batches-root\""));
}

#[test]
fn collect_js_uses_chinese_labels() {
    for label in [
        "客户端标识",
        "客户端版本",
        "订阅标识",
        "订阅名称",
        "单订阅执行时限",
        "采集总时长",
        "结果等待时限",
        "任务编号",
        "部分完成",
    ] {
        assert!(assets::COLLECT_JS.contains(label), "missing label {label}");
    }
    assert!(assets::COLLECT_JS.contains("COLLECT_TRIGGER_LABELS"));
    assert!(assets::COLLECT_JS.contains("collectErrorText"));
}

#[test]
fn collect_css_fixes_spacing_and_checkboxes() {
    assert!(assets::STYLE_CSS.contains(".collect-view"));
    assert!(assets::STYLE_CSS.contains("input[type=\"checkbox\"]"));
    assert!(assets::STYLE_CSS.contains(".collect-batch-params"));
    assert!(assets::STYLE_CSS.contains(".collect-push-preview"));
    assert!(assets::INDEX_HTML.contains("class=\"collect-view\""));
}

#[test]
fn collect_js_has_batch_parameter_fields() {
    for label in [
        "单订阅执行时限（秒）",
        "采集总时长（秒）",
        "结果等待时限（秒）",
    ] {
        assert!(assets::COLLECT_JS.contains(label), "missing {label}");
    }
    assert!(assets::COLLECT_JS.contains("collectBatchParamFields"));
    assert!(assets::COLLECT_JS.contains("adminApi('/collect/settings')"));
}

#[test]
fn collect_js_shows_batch_start_and_result_grace() {
    assert!(assets::COLLECT_JS.contains("'开始时间'"));
    assert!(assets::COLLECT_JS.contains("'结果宽限'"));
    assert!(assets::COLLECT_JS.contains("'最晚过期时间'"));
    assert!(assets::COLLECT_JS.contains("客户端一个订阅脚本最多执行多久"));
    assert!(assets::COLLECT_JS.contains("客户端一次任务里所有订阅共用的总时间"));
    assert!(assets::INDEX_HTML.contains("collect-settings-grace-value"));
    assert!(assets::INDEX_HTML.contains("客户端一个订阅脚本最多执行多久"));
    assert!(assets::INDEX_HTML.contains("客户端一次任务里所有订阅共用的总时间"));
}

#[test]
fn collect_js_has_schedule_panel() {
    for text in ["定时采集", "新增定时采集", "周期表达式", "上次跳过"] {
        assert!(assets::COLLECT_JS.contains(text), "missing {text}");
    }
    assert!(assets::COLLECT_JS.contains("/collect/schedules"));
    assert!(assets::COLLECT_JS.contains("collectClientPicker"));
}

#[test]
fn collect_js_renders_subscription_cards() {
    assert!(assets::COLLECT_JS.contains("subscription-card"));
    assert!(assets::COLLECT_JS.contains("一个订阅对应一个 Key"));
    assert!(assets::COLLECT_JS.contains("订阅名称创建后不能修改"));
    assert!(!assets::COLLECT_JS.contains("订阅名称由客户端配置决定"));
    assert!(!assets::COLLECT_JS.contains("客户端上报模型"));
    assert!(!assets::COLLECT_JS.contains("reported_models"));
    assert!(assets::STYLE_CSS.contains(".subscription-card"));
    assert!(assets::STYLE_CSS.contains(".subscription-toggle"));
}

#[test]
fn collect_js_has_predeclared_subscriptions_and_fingerprint() {
    assert!(assets::COLLECT_JS.contains("预置订阅"));
    assert!(assets::COLLECT_JS.contains("令牌指纹"));
    assert!(assets::COLLECT_JS.contains("subscription_names"));
}

#[test]
fn collect_js_clears_picker_after_batch_create() {
    assert!(assets::COLLECT_JS.contains("clientPicker.setSelected([])"));
}

#[test]
fn collect_js_links_batches_to_schedule_rows() {
    assert!(assets::COLLECT_JS.contains("schedule_id"));
    assert!(assets::COLLECT_JS.contains("collectScheduleName"));
    assert!(assets::COLLECT_JS.contains("collect-schedule-link"));
    assert!(assets::COLLECT_JS.contains("focusScheduleRow"));
}

#[test]
fn collect_js_creates_clients_from_picker_empty_state() {
    assert!(assets::COLLECT_JS.contains("onCreateClient"));
    assert!(assets::COLLECT_JS.contains("createClientInline"));
    assert!(assets::COLLECT_JS.contains("input.checked = selectable && selected.has"));
    assert!(assets::COLLECT_JS.contains("allowUnreadyActive: true"));
    assert!(assets::COLLECT_JS.contains("emptyHint: '先新增客户端并勾选，才能保存定时采集。'"));
    let selectable = assets::COLLECT_JS.find("const selectable").unwrap();
    let checked = assets::COLLECT_JS
        .find("input.checked = selectable")
        .unwrap();
    assert!(selectable < checked);
    assert!(assets::COLLECT_JS.contains("新增采集客户端"));
}

#[tokio::test]
async fn collect_js_is_served() {
    let response = test_app()
        .oneshot(
            Request::builder()
                .uri("/static/collect.js")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .expect("content type")
        .to_str()
        .expect("content type text");
    assert!(content_type.starts_with("text/javascript"));

    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let text = std::str::from_utf8(&body).expect("utf-8 body");
    assert!(text.contains("mountClients"));
}

#[test]
fn app_js_has_enable_all_key_control() {
    assert!(assets::APP_JS.contains("推送后启用全部密钥"));
    assert!(assets::APP_JS.contains("enable_all_after_push"));
    assert!(assets::APP_JS.contains("auth-enable-all"));
    assert!(assets::APP_JS.contains("查看授权"));
}

#[test]
fn style_css_has_enable_all_control_styles() {
    assert!(assets::STYLE_CSS.contains(".auth-enable-all"));
    assert!(assets::STYLE_CSS.contains(".auth-enable-all-warning"));
}

#[test]
fn index_html_uses_help_icons_for_long_explanations() {
    assert!(assets::INDEX_HTML.contains("规则只决定写入方式，不授权渠道。"));
    assert!(assets::INDEX_HTML.contains("授权不按规则记录。授权不会立即推送。"));
    assert!(assets::INDEX_HTML.contains("规则说明"));
    assert!(assets::INDEX_HTML.contains("授权说明"));
}

#[test]
fn collect_js_supports_add_and_delete() {
    assert!(assets::COLLECT_JS.contains("新增订阅"));
    assert!(assets::COLLECT_JS.contains("删除订阅"));
    assert!(assets::COLLECT_JS.contains("删除客户端"));
    assert!(assets::COLLECT_JS.contains("client_busy"));
    assert!(assets::COLLECT_JS.contains("/subscriptions/${subscription.id}"));
}

#[test]
fn collect_js_uses_chip_inputs_for_models_and_subscription_names() {
    assert!(assets::COLLECT_JS.contains("function collectChipField"));
    assert!(assets::COLLECT_JS.contains("bindChipInput({"));
    assert!(assets::COLLECT_JS.contains("输入模型，Enter 添加"));
    assert!(assets::COLLECT_JS.contains("输入订阅名称，Enter 添加"));
    assert!(assets::COLLECT_JS.contains("chip-input"));
    assert!(assets::STYLE_CSS.contains(".chip-input"));
}

#[test]
fn add_key_modal_uses_enter_chip_input() {
    assert!(assets::APP_JS.contains("add-key-model-chips-box"));
    assert!(assets::APP_JS.contains("输入模型，Enter 添加"));
    assert!(assets::APP_JS.contains("输入模型后按 Enter 添加"));
    assert!(assets::APP_JS.contains("请至少添加一个模型。"));
    assert!(!assets::APP_JS.contains("可填多个模型，用逗号分隔"));
    assert!(!assets::APP_JS.contains(".split(',')"));
}

#[test]
fn edit_key_modal_masks_original_key_and_uses_readonly_chips() {
    assert!(assets::APP_JS.contains("原 Key 不回显"));
    assert!(assets::APP_JS.contains("请输入新的 API Key。"));
    assert!(assets::APP_JS.contains("chip-input is-readonly"));
    assert!(assets::STYLE_CSS.contains("input[readonly]"));
    assert!(assets::STYLE_CSS.contains(".chip-input.is-readonly"));
    assert!(!assets::APP_JS.contains("escAttr(item.key)"));
}

#[test]
fn rule_model_uses_enter_chip_input_without_delimiter_warning() {
    assert!(assets::APP_JS.contains("editing && rule.model ? [rule.model] : []"));
    assert!(assets::APP_JS.contains("按 Enter 添加"));
    assert!(!assets::APP_JS.contains("用逗号、顿号或 Enter 分隔"));
    assert!(!assets::APP_JS.contains("hasModelDelimiter"));
    assert!(!assets::APP_JS.contains("rule-model-warning"));
    assert!(!assets::STYLE_CSS.contains(".rule-model-warning"));
}

#[test]
fn collect_time_hints_explain_meaning_and_why() {
    assert!(assets::COLLECT_JS.contains("一个订阅脚本最多执行多久"));
    assert!(assets::COLLECT_JS.contains("一次任务里所有订阅共用的总时间"));
    assert!(assets::COLLECT_JS.contains("服务端从创建任务起等待结果的总时限"));
    assert!(assets::INDEX_HTML.contains("一个订阅脚本最多执行多久"));
    assert!(assets::INDEX_HTML.contains("一次任务里所有订阅共用的总时间"));
    assert!(assets::INDEX_HTML.contains("服务端从创建任务起等待结果的总时限"));
}

#[test]
fn collect_settings_show_longest_wait_formula_and_range_reasons() {
    assert!(assets::INDEX_HTML.contains("采集最长等待时间"));
    assert!(assets::INDEX_HTML.contains("collect-timing-result"));
    assert!(assets::INDEX_HTML.contains("collect-timing-invalid"));
    assert!(assets::INDEX_HTML.contains("collect-timing-total"));
    assert!(assets::INDEX_HTML.contains("collect-timing-queued"));
    assert!(assets::INDEX_HTML.contains("collect-timing-human"));
    assert!(assets::INDEX_HTML.contains("id=\"collect-timing-total\">191<"));
    assert!(assets::INDEX_HTML.contains("后台检查"));
    assert!(assets::INDEX_HTML.contains("为什么范围是这样"));
    assert!(assets::INDEX_HTML.contains("客户端最慢 60 分钟领取一次"));
    assert!(assets::APP_JS.contains("function updateCollectTimingSummary"));
    assert!(assets::APP_JS.contains("COLLECT_SETTINGS_RULES"));
    assert!(assets::APP_JS.contains("COLLECT_TIMING_EXPIRER_SECS = 1"));
    assert!(assets::APP_JS.contains("addEventListener('input', updateCollectTimingSummary)"));
    assert!(assets::APP_JS.contains("function collectWaitAsText"));
    assert!(assets::STYLE_CSS.contains(".collect-timing"));
    assert!(assets::STYLE_CSS.contains(".collect-batch-params-timing"));
    assert!(assets::COLLECT_JS.contains("最长等待：未领取"));
    assert!(assets::COLLECT_JS.contains("addEventListener('input', renderTiming)"));
    assert!(assets::COLLECT_JS.contains("delivered: '已领取'"));
}

#[test]
fn collect_batches_page_uses_pagination_and_quiet_row_actions() {
    assert!(assets::COLLECT_JS.contains("COLLECT_BATCHES_PAGE_SIZE = 20"));
    assert!(assets::COLLECT_JS.contains("function loadBatchPage"));
    assert!(assets::COLLECT_JS.contains("function changeBatchPage"));
    assert!(assets::COLLECT_JS.contains("setAttribute('aria-label', '上一页')"));
    assert!(assets::COLLECT_JS.contains("setAttribute('aria-label', '下一页')"));
    assert!(assets::COLLECT_JS.contains("第 ${page} / ${pages} 页"));
    assert!(assets::COLLECT_JS.contains("limit=${batchLimit}&offset=${offset}"));
    assert!(!assets::COLLECT_JS.contains("显示最近 50 个"));
    assert!(assets::COLLECT_JS.contains("collectButton('新增定时采集', 'btn-secondary'"));
    assert!(
        assets::COLLECT_JS.contains("collectButton('立即运行', 'btn-secondary btn-sm', 'i-play'")
    );
    assert!(assets::COLLECT_JS.contains("collectEl('div', 'row-actions')"));
    assert!(assets::STYLE_CSS.contains(".table-scroll.is-loading"));
}

#[test]
fn chip_input_splits_only_on_newlines_and_commits_atomically() {
    assert!(assets::APP_JS.contains("function splitChipLines(text)"));
    assert!(assets::APP_JS.contains(".split(/\\r\\n|\\r|\\n/)"));
    assert!(assets::APP_JS.contains("function bindChipInput({"));
    assert!(assets::APP_JS.contains("const additions = [];"));
    assert!(assets::APP_JS.contains("items.push(...additions);"));
    assert!(!assets::APP_JS.contains("/[\\n\\r,，、]/"));
    assert!(!assets::COLLECT_JS.contains(".split(/[,，、\\r\\n]+/)"));
    assert!(!assets::COLLECT_JS.contains("text.replace(/\\r?\\n+/g, '，')"));
}

#[test]
fn collect_ui_keeps_scroll_and_shows_batch_failure_reason() {
    assert!(assets::COLLECT_JS.contains("preserveScroll"));
    assert!(assets::COLLECT_JS.contains("collectBatchNote(batch.note)"));
    assert!(assets::COLLECT_JS.contains("collectSkipReason(item.reason)"));
    assert!(assets::COLLECT_JS.contains("configured_subscription_count"));
    assert!(assets::COLLECT_JS.contains("没有可采集客户端。先在客户端详情中添加订阅并启用。"));
    assert!(assets::COLLECT_JS.contains("请启用客户端；已吊销的客户端需新建。"));
    assert!(assets::COLLECT_JS.contains("所选订阅没有可执行项"));
    assert!(assets::COLLECT_JS.contains("订阅不在客户端映射中"));
}

#[test]
fn app_js_skips_newapi_channels_until_configured() {
    assert!(assets::APP_JS.contains("newapi_configured"));
    let gate = assets::APP_JS
        .find("authResult.value && authResult.value.newapi_configured")
        .expect("newapi configured gate");
    let call = assets::APP_JS
        .find("adminApi('/newapi/channels')")
        .expect("channels call");
    assert!(gate < call);
}

#[test]
fn collect_js_closes_batch_form_after_create() {
    assert!(assets::COLLECT_JS.contains("batchParams.reset()"));
    assert!(assets::COLLECT_JS.contains("closeBatchForm();"));
}

#[test]
fn collect_js_keeps_batch_detail_scroll() {
    assert!(assets::COLLECT_JS.contains("mountBatchDetail(root, id, { preserveScroll: true })"));
    assert!(assets::COLLECT_JS.contains("window.scrollTo(0, scrollY)"));
}

#[test]
fn collect_js_renders_job_cards() {
    assert!(assets::COLLECT_JS.contains("renderJobCard"));
    assert!(assets::COLLECT_JS.contains("collect-job-card"));
    assert!(!assets::COLLECT_JS.contains("collect-job-items-row"));
    assert!(assets::COLLECT_JS.contains("detailClients"));
}

#[test]
fn style_css_has_batch_detail_cards() {
    assert!(assets::STYLE_CSS.contains(".collect-detail-stats"));
    assert!(assets::STYLE_CSS.contains(".collect-job-card"));
    assert!(!assets::STYLE_CSS.contains(".collect-job-items-row"));
}
