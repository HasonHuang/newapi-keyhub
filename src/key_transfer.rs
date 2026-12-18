use std::collections::HashMap;

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serialize;
use serde_json::Value;

use crate::model::{ApiKey, KeyStatus};
use crate::store::ImportWriteKind;
use crate::validation::{
    NormalizedIngest, ValidationError, validate_ingest, validate_record_only_ingest,
};

pub const MAX_IMPORT_FILE_BYTES: usize = 5 * 1024 * 1024;
pub const MAX_IMPORT_ROWS: usize = 10_000;
/// JSON encoding can expand a file several times, mostly through control escapes.
pub const IMPORT_REQUEST_BODY_LIMIT: usize = MAX_IMPORT_FILE_BYTES * 6 + 64 * 1024;

const JSON_FORMAT: &str = "newapi-keyhub.keys";
const JSON_VERSION: u32 = 1;
const CSV_HEADERS: [&str; 5] = ["subscription", "models", "key", "status", "reported_at"];
const DISPLAY_MODEL_LIMIT: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TransferFormat {
    Csv,
    Json,
}

impl TransferFormat {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "csv" => Some(Self::Csv),
            "json" => Some(Self::Json),
            _ => None,
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Json => "json",
        }
    }
}

/// A problem that prevents reading the file as a whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileError {
    pub code: &'static str,
    pub message: String,
    pub too_large: bool,
}

impl FileError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            too_large: false,
        }
    }

    fn too_large(message: impl Into<String>) -> Self {
        Self {
            code: "file_too_large",
            message: message.into(),
            too_large: true,
        }
    }
}

#[derive(Debug, Clone)]
pub enum RowOutcome {
    /// Fields passed validation. Inactive rows are kept for reporting only.
    Valid {
        input: NormalizedIngest,
        invalidated: bool,
    },
    Invalid {
        reason: String,
    },
}

#[derive(Debug, Clone)]
pub struct ParsedRow {
    pub line: usize,
    pub subscription: String,
    pub models: Vec<String>,
    pub key_hint: String,
    pub outcome: RowOutcome,
}

#[derive(Debug, Clone)]
pub struct ParsedFile {
    pub format: TransferFormat,
    pub rows: Vec<ParsedRow>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RowCategory {
    New,
    Update,
    Unchanged,
    Conflict,
    Invalidated,
    Invalid,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PreviewCounts {
    pub new: usize,
    pub update: usize,
    pub unchanged: usize,
    pub conflict: usize,
    pub invalidated: usize,
    pub invalid: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct PreviewRow {
    pub line: usize,
    pub subscription: String,
    pub models: Vec<String>,
    pub key_hint: String,
    pub category: RowCategory,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_key_hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_models: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PreviewResponse {
    pub format: TransferFormat,
    pub total_rows: usize,
    pub counts: PreviewCounts,
    pub rows: Vec<PreviewRow>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ImportCounts {
    pub new: usize,
    pub update: usize,
    pub replaced: usize,
    pub unchanged: usize,
    pub skipped_invalidated: usize,
    pub skipped_conflict: usize,
    pub invalid: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct FailureRow {
    pub line: usize,
    pub subscription: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportResult {
    pub total_rows: usize,
    pub counts: ImportCounts,
    pub failures: Vec<FailureRow>,
    pub changed: bool,
}

/// Parse and validate a file without touching the database.
///
/// Row-level problems are reported in the returned rows. Structural problems
/// reject the entire file.
pub fn parse_import_file(
    format: TransferFormat,
    content: &str,
) -> std::result::Result<ParsedFile, FileError> {
    if content.len() > MAX_IMPORT_FILE_BYTES {
        return Err(file_too_large());
    }
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    if content.trim().is_empty() {
        return Err(FileError::new("empty_file", "文件为空。"));
    }
    match format {
        TransferFormat::Csv => parse_csv(content),
        TransferFormat::Json => parse_json(content),
    }
}

fn file_too_large() -> FileError {
    FileError::too_large("文件超过 5 MB 限制，请拆分后导入。")
}

fn too_many_rows() -> FileError {
    FileError::new(
        "too_many_rows",
        format!("文件超过 {MAX_IMPORT_ROWS} 条记录限制，请拆分后导入。"),
    )
}

struct RawRow {
    line: usize,
    subscription: String,
    models: std::result::Result<Vec<String>, String>,
    key: String,
    status: std::result::Result<bool, String>,
    pre_error: Option<String>,
}

fn finish_rows(raw_rows: Vec<RawRow>) -> std::result::Result<Vec<ParsedRow>, FileError> {
    let parsed: Vec<ParsedRow> = raw_rows.into_iter().map(build_parsed_row).collect();
    // Invalidated history is skipped on import, so a full export can contain
    // several rows for one subscription. Only active rows can be written and
    // therefore only they must be unique.
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for row in &parsed {
        let RowOutcome::Valid {
            input,
            invalidated: false,
        } = &row.outcome
        else {
            continue;
        };
        if let Some(first_line) = seen.get(input.subscription.as_str()) {
            return Err(FileError::new(
                "duplicate_subscription",
                format!(
                    "文件内订阅“{}”在第 {first_line} 条记录和第 {} 条记录重复；同一订阅只能有一条有效记录。",
                    display_text(&input.subscription, 80),
                    row.line
                ),
            ));
        }
        seen.insert(input.subscription.as_str(), row.line);
    }
    Ok(parsed)
}

fn build_parsed_row(raw: RawRow) -> ParsedRow {
    let display_subscription = display_text(&raw.subscription, 120);
    let model_labels = display_models(raw.models.as_ref().map(Vec::as_slice).unwrap_or(&[]));
    let key_hint = safe_key_hint(&raw.key);

    let invalid = |reason: String| ParsedRow {
        line: raw.line,
        subscription: display_subscription.clone(),
        models: model_labels.clone(),
        key_hint: key_hint.clone(),
        outcome: RowOutcome::Invalid { reason },
    };

    if let Some(reason) = raw.pre_error {
        return invalid(reason);
    }
    let models = match raw.models {
        Ok(models) => models,
        Err(reason) => return invalid(reason),
    };
    let invalidated = match raw.status {
        Ok(invalidated) => invalidated,
        Err(reason) => return invalid(reason),
    };
    let validation = if models.is_empty() {
        validate_record_only_ingest(&raw.key, &raw.subscription)
    } else {
        validate_ingest(&raw.key, &raw.subscription, models)
    };
    match validation {
        Ok(input) => ParsedRow {
            line: raw.line,
            subscription: input.subscription.clone(),
            models: display_models(&input.models),
            key_hint: mask_key(&input.key),
            outcome: RowOutcome::Valid { input, invalidated },
        },
        Err(error) => invalid(validation_reason(&error)),
    }
}

fn parse_csv(content: &str) -> std::result::Result<ParsedFile, FileError> {
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(true)
        .flexible(true)
        .from_reader(content.as_bytes());
    let headers = reader.headers().map_err(|_| {
        FileError::new("invalid_file", "CSV 表头无法解析，请确认文件是有效的 CSV。")
    })?;

    let mut columns: HashMap<String, usize> = HashMap::new();
    for (index, name) in headers.iter().enumerate() {
        let name = name.trim().to_ascii_lowercase();
        if name.is_empty() {
            continue;
        }
        if columns.contains_key(&name) {
            return Err(FileError::new(
                "invalid_file",
                format!("CSV 表头包含重复列“{}”。", display_text(&name, 40)),
            ));
        }
        columns.insert(name, index);
    }
    let required = ["subscription", "models", "key"];
    let missing: Vec<&str> = required
        .iter()
        .copied()
        .filter(|name| !columns.contains_key(*name))
        .collect();
    if !missing.is_empty() {
        return Err(FileError::new(
            "invalid_file",
            format!("CSV 缺少必需列：{}。", missing.join("、")),
        ));
    }

    let subscription_index = columns["subscription"];
    let models_index = columns["models"];
    let key_index = columns["key"];
    let status_index = columns.get("status").copied();

    let mut raw_rows = Vec::new();
    for record in reader.records() {
        let record = match record {
            Ok(record) => record,
            Err(error) => {
                let line = error
                    .position()
                    .map(|position| position.line())
                    .unwrap_or(0);
                return Err(FileError::new(
                    "invalid_file",
                    format!("CSV 第 {line} 行附近格式错误，请检查引号是否成对。"),
                ));
            }
        };
        if record.iter().all(|value| value.trim().is_empty()) {
            continue;
        }
        if raw_rows.len() >= MAX_IMPORT_ROWS {
            return Err(too_many_rows());
        }
        let line = raw_rows.len() + 1;
        let get = |index: usize| record.get(index).unwrap_or("");
        let subscription = unprotect_spreadsheet_cell(get(subscription_index));
        let models_cell = unprotect_spreadsheet_cell(get(models_index));
        let key = unprotect_spreadsheet_cell(get(key_index));
        let models = if models_cell.trim().is_empty() {
            Ok(Vec::new())
        } else {
            Ok(decode_csv_models(&models_cell))
        };
        let status = status_index
            .map(|index| unprotect_spreadsheet_cell(get(index)))
            .map(|value| parse_status(&value))
            .unwrap_or(Ok(false));
        raw_rows.push(RawRow {
            line,
            subscription,
            models,
            key,
            status,
            pre_error: None,
        });
    }
    if raw_rows.is_empty() {
        return Err(FileError::new("empty_file", "文件中没有 Key 记录。"));
    }
    Ok(ParsedFile {
        format: TransferFormat::Csv,
        rows: finish_rows(raw_rows)?,
    })
}

fn parse_json(content: &str) -> std::result::Result<ParsedFile, FileError> {
    let value: Value = serde_json::from_str(content).map_err(|error| {
        FileError::new(
            "invalid_file",
            format!(
                "JSON 无法解析（第 {} 行，第 {} 列）。",
                error.line(),
                error.column()
            ),
        )
    })?;
    let object = value
        .as_object()
        .ok_or_else(|| FileError::new("invalid_file", "JSON 顶层必须是对象。"))?;
    if object.get("format").and_then(Value::as_str) != Some(JSON_FORMAT) {
        return Err(FileError::new(
            "invalid_file",
            "这不是 KeyHub 导出的 JSON 备份文件。",
        ));
    }
    let version = object
        .get("version")
        .and_then(Value::as_u64)
        .ok_or_else(|| FileError::new("invalid_file", "JSON 备份缺少版本号。"))?;
    if version != u64::from(JSON_VERSION) {
        return Err(FileError::new(
            "invalid_file",
            format!("不支持的备份版本 {version}，当前只支持版本 {JSON_VERSION}。"),
        ));
    }
    let keys = object
        .get("keys")
        .and_then(Value::as_array)
        .ok_or_else(|| FileError::new("invalid_file", "JSON 备份缺少 keys 列表。"))?;
    if keys.is_empty() {
        return Err(FileError::new("empty_file", "文件中没有 Key 记录。"));
    }
    if keys.len() > MAX_IMPORT_ROWS {
        return Err(too_many_rows());
    }

    let mut raw_rows = Vec::with_capacity(keys.len());
    for (index, item) in keys.iter().enumerate() {
        let line = index + 1;
        let Some(object) = item.as_object() else {
            raw_rows.push(RawRow {
                line,
                subscription: String::new(),
                models: Ok(Vec::new()),
                key: String::new(),
                status: Ok(false),
                pre_error: Some("记录必须是 JSON 对象。".into()),
            });
            continue;
        };

        let (subscription, subscription_error) = string_field(object, "subscription", "订阅");
        let (key, key_error) = string_field(object, "key", "Key");
        let (models, models_error) = models_field(object);
        let (status, status_error) = match object.get("status") {
            None | Some(Value::Null) => (Ok(false), None),
            Some(Value::String(value)) => match parse_status(value) {
                Ok(invalidated) => (Ok(invalidated), None),
                Err(reason) => (Ok(false), Some(reason)),
            },
            Some(_) => (Ok(false), Some("状态字段必须是字符串。".to_string())),
        };
        let pre_error = subscription_error
            .or(key_error)
            .or(models_error)
            .or(status_error);
        raw_rows.push(RawRow {
            line,
            subscription,
            models,
            key,
            status,
            pre_error,
        });
    }
    Ok(ParsedFile {
        format: TransferFormat::Json,
        rows: finish_rows(raw_rows)?,
    })
}

fn string_field(
    object: &serde_json::Map<String, Value>,
    name: &str,
    label: &str,
) -> (String, Option<String>) {
    match object.get(name) {
        None | Some(Value::Null) => (String::new(), None),
        Some(Value::String(value)) => (value.clone(), None),
        Some(_) => (String::new(), Some(format!("{label}字段必须是字符串。"))),
    }
}

fn models_field(
    object: &serde_json::Map<String, Value>,
) -> (std::result::Result<Vec<String>, String>, Option<String>) {
    let Some(value) = object.get("models") else {
        return (Ok(Vec::new()), Some("缺少 models 模型列表。".to_string()));
    };
    if value.is_null() {
        return (Ok(Vec::new()), Some("缺少 models 模型列表。".to_string()));
    }
    let Some(items) = value.as_array() else {
        return (
            Ok(Vec::new()),
            Some("models 字段必须是字符串数组。".to_string()),
        );
    };
    let mut models = Vec::with_capacity(items.len());
    for item in items {
        let Some(model) = item.as_str() else {
            return (
                Ok(Vec::new()),
                Some("models 中的每一项都必须是字符串。".to_string()),
            );
        };
        models.push(model.to_string());
    }
    (Ok(models), None)
}

fn parse_status(value: &str) -> std::result::Result<bool, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }
    match KeyStatus::parse(&trimmed.to_ascii_lowercase()) {
        Some(KeyStatus::Active) => Ok(false),
        Some(KeyStatus::Invalidated) => Ok(true),
        None => Err("状态只能是 active 或 invalidated。".into()),
    }
}

/// Classify parsed rows against the current active keys without writing.
pub fn preview_import(parsed: &ParsedFile, active: &[ApiKey]) -> PreviewResponse {
    let active_by_subscription: HashMap<&str, &ApiKey> = active
        .iter()
        .map(|key| (key.subscription.as_str(), key))
        .collect();
    let mut counts = PreviewCounts::default();
    let mut rows = Vec::with_capacity(parsed.rows.len());

    for row in &parsed.rows {
        let mut preview = PreviewRow {
            line: row.line,
            subscription: row.subscription.clone(),
            models: row.models.clone(),
            key_hint: row.key_hint.clone(),
            category: RowCategory::Invalid,
            reason: None,
            current_key_hint: None,
            current_models: None,
        };
        match &row.outcome {
            RowOutcome::Invalid { reason } => {
                counts.invalid += 1;
                preview.category = RowCategory::Invalid;
                preview.reason = Some(reason.clone());
            }
            RowOutcome::Valid {
                invalidated: true, ..
            } => {
                counts.invalidated += 1;
                preview.category = RowCategory::Invalidated;
                preview.reason = Some("已作废记录不会导入。".into());
            }
            RowOutcome::Valid {
                input,
                invalidated: false,
            } => match active_by_subscription.get(input.subscription.as_str()) {
                None => {
                    counts.new += 1;
                    preview.category = RowCategory::New;
                }
                Some(current) if current.key == input.key => {
                    if same_model_set(&current.models, &input.models) {
                        counts.unchanged += 1;
                        preview.category = RowCategory::Unchanged;
                    } else {
                        counts.update += 1;
                        preview.category = RowCategory::Update;
                    }
                }
                Some(current) => {
                    counts.conflict += 1;
                    preview.category = RowCategory::Conflict;
                    preview.current_key_hint = Some(mask_key(&current.key));
                    preview.current_models = Some(display_models(&current.models));
                }
            },
        }
        rows.push(preview);
    }

    PreviewResponse {
        format: parsed.format,
        total_rows: parsed.rows.len(),
        counts,
        rows,
    }
}

/// Build the authoritative result after the store applied the import.
pub fn import_result(parsed: &ParsedFile, kinds: &[ImportWriteKind]) -> ImportResult {
    let mut counts = ImportCounts::default();
    let mut failures = Vec::new();
    let mut kinds = kinds.iter();

    for row in &parsed.rows {
        match &row.outcome {
            RowOutcome::Invalid { reason } => {
                counts.invalid += 1;
                failures.push(FailureRow {
                    line: row.line,
                    subscription: row.subscription.clone(),
                    reason: reason.clone(),
                });
            }
            RowOutcome::Valid {
                invalidated: true, ..
            } => counts.skipped_invalidated += 1,
            RowOutcome::Valid {
                invalidated: false, ..
            } => match kinds.next() {
                Some(ImportWriteKind::New) => counts.new += 1,
                Some(ImportWriteKind::Update) => counts.update += 1,
                Some(ImportWriteKind::Unchanged) => counts.unchanged += 1,
                Some(ImportWriteKind::Replaced) => counts.replaced += 1,
                Some(ImportWriteKind::SkippedConflict) => counts.skipped_conflict += 1,
                None => {
                    // The store returns one result per importable row. Keep the
                    // response consistent if a caller violates that contract.
                    counts.invalid += 1;
                }
            },
        }
    }
    let changed = counts.new + counts.update + counts.replaced > 0;
    ImportResult {
        total_rows: parsed.rows.len(),
        counts,
        failures,
        changed,
    }
}

pub fn encode_csv(keys: &[ApiKey]) -> Result<Vec<u8>> {
    let mut writer = csv::WriterBuilder::new()
        .terminator(csv::Terminator::CRLF)
        .from_writer(Vec::new());
    writer
        .write_record(CSV_HEADERS)
        .context("write CSV header")?;
    for key in keys {
        let models = encode_csv_models(&key.models);
        let reported_at = format_time(key.reported_at_ms);
        let cells = [
            key.subscription.as_str(),
            models.as_str(),
            key.key.as_str(),
            key.status.as_str(),
            reported_at.as_str(),
        ];
        let record: Vec<String> = cells
            .iter()
            .map(|value| protect_spreadsheet_cell(value))
            .collect();
        writer.write_record(record).context("write CSV row")?;
    }
    writer.flush().context("flush CSV export")?;
    let body = writer
        .into_inner()
        .map_err(|_| anyhow!("finalize CSV export"))?;
    let mut output = Vec::with_capacity(body.len() + 3);
    output.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    output.extend(body);
    Ok(output)
}

#[derive(Serialize)]
struct JsonExport<'a> {
    format: &'static str,
    version: u32,
    exported_at_ms: i64,
    keys: Vec<JsonExportKey<'a>>,
}

#[derive(Serialize)]
struct JsonExportKey<'a> {
    id: i64,
    subscription: &'a str,
    model: &'a str,
    models: &'a [String],
    key: &'a str,
    status: KeyStatus,
    reported_at_ms: i64,
    invalidated_at_ms: Option<i64>,
    replaced_by_id: Option<i64>,
}

pub fn encode_json(keys: &[ApiKey], exported_at_ms: i64) -> Result<String> {
    let document = JsonExport {
        format: JSON_FORMAT,
        version: JSON_VERSION,
        exported_at_ms,
        keys: keys
            .iter()
            .map(|key| JsonExportKey {
                id: key.id,
                subscription: &key.subscription,
                model: &key.model,
                models: &key.models,
                key: &key.key,
                status: key.status,
                reported_at_ms: key.reported_at_ms,
                invalidated_at_ms: key.invalidated_at_ms,
                replaced_by_id: key.replaced_by_id,
            })
            .collect(),
    };
    serde_json::to_string_pretty(&document).context("serialize JSON export")
}

fn format_time(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|time| time.to_rfc3339_opts(SecondsFormat::Millis, true))
        .unwrap_or_default()
}

/// Prefix values that a spreadsheet could treat as a formula.
///
/// A leading apostrophe is itself always doubled, which makes removal on
/// import unambiguous even for values that already start with an apostrophe.
fn protect_spreadsheet_cell(value: &str) -> String {
    if starts_formula(value) || value.starts_with('\'') {
        format!("'{value}")
    } else {
        value.to_string()
    }
}

fn unprotect_spreadsheet_cell(value: &str) -> String {
    if let Some(rest) = value.strip_prefix('\'')
        && (rest.starts_with('\'') || starts_formula(rest))
    {
        return rest.to_string();
    }
    value.to_string()
}

fn starts_formula(value: &str) -> bool {
    value
        .chars()
        .next()
        .is_some_and(|first| matches!(first, '=' | '+' | '-' | '@'))
}

fn same_model_set(left: &[String], right: &[String]) -> bool {
    left.len() == right.len() && left.iter().all(|value| right.contains(value))
}

fn mask_key(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    if chars.is_empty() {
        return String::new();
    }
    if chars.len() <= 12 {
        return "…".to_string();
    }
    let suffix: String = chars.iter().skip(chars.len() - 4).collect();
    format!("…{suffix}")
}

fn encode_csv_models(models: &[String]) -> String {
    models
        .iter()
        .map(|model| {
            let mut escaped = String::with_capacity(model.len());
            for character in model.chars() {
                match character {
                    '\\' => escaped.push_str("\\\\"),
                    ',' => escaped.push_str("\\,"),
                    other => escaped.push(other),
                }
            }
            escaped
        })
        .collect::<Vec<_>>()
        .join(",")
}

fn decode_csv_models(cell: &str) -> Vec<String> {
    let mut models = Vec::new();
    let mut current = String::new();
    let mut chars = cell.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '\\' => match chars.next() {
                Some(',') => current.push(','),
                Some('\\') => current.push('\\'),
                Some(other) => {
                    current.push('\\');
                    current.push(other);
                }
                None => current.push('\\'),
            },
            ',' => models.push(std::mem::take(&mut current)),
            other => current.push(other),
        }
    }
    models.push(current);
    models
}

fn safe_key_hint(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return String::new();
    }
    mask_key(trimmed)
}

fn display_text(value: &str, max_chars: usize) -> String {
    let cleaned: String = value
        .trim()
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    if cleaned.chars().count() > max_chars {
        let mut truncated: String = cleaned.chars().take(max_chars).collect();
        truncated.push('…');
        truncated
    } else {
        cleaned
    }
}

fn display_models(models: &[String]) -> Vec<String> {
    let mut shown: Vec<String> = models
        .iter()
        .take(DISPLAY_MODEL_LIMIT)
        .map(|model| display_text(model, 80))
        .collect();
    if models.len() > DISPLAY_MODEL_LIMIT {
        shown.push(format!("…另 {} 个", models.len() - DISPLAY_MODEL_LIMIT));
    }
    shown
}

fn validation_reason(error: &ValidationError) -> String {
    let subject = match error.field {
        "key" => "Key",
        "subscription" => "订阅",
        "model" | "models" => "模型",
        _ => "内容",
    };
    let message = error.message.as_str();
    match message {
        "must not be empty" => format!("{subject}不能为空。"),
        "must not contain control characters" => {
            format!("{subject}不能包含控制字符。")
        }
        "must contain at least one model" => "至少需要一个模型。".into(),
        "must contain at most 32 models" => {
            format!("模型不能超过 {} 个。", crate::validation::MAX_MODELS)
        }
        _ => {
            if let Some(limit) = message
                .strip_prefix("must be at most ")
                .and_then(|rest| rest.strip_suffix(" characters"))
                && let Ok(limit) = limit.parse::<usize>()
            {
                return format!("{subject}长度不能超过 {limit} 个字符。");
            }
            format!("{subject}格式无效。")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(id: i64, subscription: &str, models: &[&str], value: &str, status: KeyStatus) -> ApiKey {
        ApiKey {
            id,
            subscription: subscription.into(),
            model: models.first().copied().unwrap_or_default().into(),
            models: models.iter().map(|model| (*model).to_string()).collect(),
            key: value.into(),
            status,
            reported_at_ms: 1_700_000_000_000,
            invalidated_at_ms: None,
            replaced_by_id: None,
        }
    }

    fn parse(format: TransferFormat, content: &str) -> ParsedFile {
        parse_import_file(format, content).unwrap()
    }

    #[test]
    fn csv_export_round_trips_quotes_commas_and_text_prefixes() {
        let keys = vec![key(
            1,
            "=SUM(A1), \"quoted\"",
            &["model-a", "model-b"],
            "'sk-,+@\"key\"",
            KeyStatus::Active,
        )];
        let bytes = encode_csv(&keys).unwrap();
        assert_eq!(&bytes[..3], &[0xEF, 0xBB, 0xBF]);
        let text = std::str::from_utf8(&bytes[3..]).unwrap();

        let parsed = parse(TransferFormat::Csv, text);
        let RowOutcome::Valid { input, .. } = &parsed.rows[0].outcome else {
            panic!("expected valid row");
        };
        assert_eq!(input.subscription, keys[0].subscription);
        assert_eq!(input.models, keys[0].models);
        assert_eq!(input.key, keys[0].key);
    }

    #[test]
    fn csv_round_trips_escaped_model_names_and_record_only_keys() {
        let keys = vec![
            key(
                1,
                "sub",
                &["vendor/model,beta", "back\\slash"],
                "sk-model-secret",
                KeyStatus::Active,
            ),
            key(2, "record-only", &[], "sk-record-secret", KeyStatus::Active),
        ];
        let bytes = encode_csv(&keys).unwrap();
        let text = std::str::from_utf8(&bytes[3..]).unwrap();
        let parsed = parse(TransferFormat::Csv, text);
        let RowOutcome::Valid { input, .. } = &parsed.rows[0].outcome else {
            panic!("expected valid row");
        };
        assert_eq!(input.models, keys[0].models);
        let RowOutcome::Valid { input, .. } = &parsed.rows[1].outcome else {
            panic!("expected valid record-only row");
        };
        assert!(input.models.is_empty());
    }

    #[test]
    fn preview_hints_hide_short_keys_and_reveal_only_a_suffix() {
        assert_eq!(mask_key("short-key"), "…");
        assert_eq!(mask_key("123456789012"), "…");
        assert_eq!(mask_key("1234567890123"), "…0123");
    }

    #[test]
    fn spreadsheet_protection_is_reversible() {
        for original in [
            "=1+1", "+cmd", "-cmd", "@cmd", "'=1+1", "''=1+1", "'text", "''text", "plain",
        ] {
            let protected = protect_spreadsheet_cell(original);
            assert_eq!(unprotect_spreadsheet_cell(&protected), original);
        }
        assert_eq!(protect_spreadsheet_cell("=1+1"), "'=1+1");
    }

    #[test]
    fn csv_requires_required_headers() {
        let error = parse_import_file(TransferFormat::Csv, "subscription,key\ns,k\n").unwrap_err();
        assert_eq!(error.code, "invalid_file");
        assert!(error.message.contains("models"));
    }

    #[test]
    fn csv_reports_invalid_rows_without_echoing_keys() {
        let content =
            "subscription,models,key,status\nsub,model-a,,active\nsub-two,model-a,=secret,active\n";
        let parsed = parse(TransferFormat::Csv, content);
        assert!(matches!(parsed.rows[0].outcome, RowOutcome::Invalid { .. }));
        let reason = match &parsed.rows[0].outcome {
            RowOutcome::Invalid { reason } => reason,
            _ => unreachable!(),
        };
        assert!(!reason.contains("secret"));
        let RowOutcome::Valid { input, .. } = &parsed.rows[1].outcome else {
            panic!("expected valid key");
        };
        assert_eq!(input.key, "=secret");
    }

    #[test]
    fn duplicate_subscriptions_reject_the_whole_file() {
        let content = "subscription,models,key\nsame,model-a,key-one\nsame,model-b,key-two\n";
        let error = parse_import_file(TransferFormat::Csv, content).unwrap_err();
        assert_eq!(error.code, "duplicate_subscription");
    }

    #[test]
    fn json_export_round_trips_and_checks_version() {
        let mut invalidated = key(2, "sub", &["model-a"], "key-two", KeyStatus::Invalidated);
        invalidated.invalidated_at_ms = Some(1_700_000_001_000);
        invalidated.replaced_by_id = Some(3);
        let keys = vec![
            key(1, "other", &["model-b"], "key-one", KeyStatus::Active),
            invalidated,
        ];
        let json = encode_json(&keys, 1_700_000_002_000).unwrap();
        let parsed = parse(TransferFormat::Json, &json);
        assert!(matches!(
            parsed.rows[0].outcome,
            RowOutcome::Valid {
                invalidated: false,
                ..
            }
        ));
        assert!(matches!(
            parsed.rows[1].outcome,
            RowOutcome::Valid {
                invalidated: true,
                ..
            }
        ));

        let wrong_version = json.replace("\"version\": 1", "\"version\": 2");
        let error = parse_import_file(TransferFormat::Json, &wrong_version).unwrap_err();
        assert!(error.message.contains("版本"));
    }

    #[test]
    fn full_export_with_invalidated_history_can_be_imported() {
        let mut old = key(1, "sub", &["model-a"], "old-key", KeyStatus::Invalidated);
        old.invalidated_at_ms = Some(1_700_000_001_000);
        let keys = vec![
            old,
            key(2, "sub", &["model-a"], "current-key", KeyStatus::Active),
            key(3, "sub", &["model-a"], "older-key", KeyStatus::Invalidated),
        ];
        let json = encode_json(&keys, 1_700_000_002_000).unwrap();
        let parsed = parse(TransferFormat::Json, &json);
        let preview = preview_import(&parsed, &[]);
        assert_eq!(preview.counts.new, 1);
        assert_eq!(preview.counts.invalidated, 2);
        assert_eq!(preview.rows[0].category, RowCategory::Invalidated);
        assert_eq!(preview.rows[1].category, RowCategory::New);
    }

    #[test]
    fn preview_classifies_rows_against_active_keys() {
        let content = "subscription,models,key,status\nnew,model-a,key-new,active\nsame,model-a,key-same,active\nupdate,model-b,key-update,active\nconflict,model-a,key-other,active\nold,model-a,key-old,invalidated\n,model-a,key-bad,active\n";
        let parsed = parse(TransferFormat::Csv, content);
        let active = vec![
            key(1, "same", &["model-a"], "key-same", KeyStatus::Active),
            key(2, "update", &["model-a"], "key-update", KeyStatus::Active),
            key(
                3,
                "conflict",
                &["model-a"],
                "key-current",
                KeyStatus::Active,
            ),
            key(4, "old", &["model-a"], "key-old", KeyStatus::Invalidated),
        ];
        let preview = preview_import(&parsed, &active);
        assert_eq!(preview.counts.new, 1);
        assert_eq!(preview.counts.unchanged, 1);
        assert_eq!(preview.counts.update, 1);
        assert_eq!(preview.counts.conflict, 1);
        assert_eq!(preview.counts.invalidated, 1);
        assert_eq!(preview.counts.invalid, 1);
        let conflict = &preview.rows[3];
        assert_eq!(conflict.category, RowCategory::Conflict);
        assert_eq!(conflict.current_key_hint.as_deref(), Some("…"));
        assert!(!format!("{conflict:?}").contains("key-other"));
    }
}
