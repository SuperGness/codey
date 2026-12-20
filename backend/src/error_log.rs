use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

use crate::chrono::{DateTime, FixedOffset, NaiveDate, SecondsFormat, Utc};
use anyhow::Context;
use codey_runtime_core::app_paths::{codex_app_version, resolve_codex_app_dir_with_saved};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const ERROR_LOG_FILE: &str = "codey-errors.log";
const ERROR_LOG_HELPER_ARGUMENT: &str = "--codey-record-error";
const MAX_HELPER_INPUT_BYTES: u64 = 1024 * 1024;
const MAX_HELPER_RECORDS: usize = 64;
const MAX_LOG_FIELD_BYTES: usize = 8 * 1024;
const MAX_LOG_ERROR_BYTES: usize = 16 * 1024;
const MAX_LOG_CONTEXT_BYTES: usize = 64 * 1024;
const MAX_LOG_CONTEXT_DEPTH: usize = 12;
const MAX_LOG_COLLECTION_ITEMS: usize = 128;
const MAX_LOG_FILE_BYTES: u64 = 16 * 1024 * 1024;
const REDACTED_VALUE: &str = "[REDACTED]";
const TRUNCATED_VALUE: &str = "[TRUNCATED]";
const BEIJING_OFFSET_SECONDS: i32 = 8 * 60 * 60;
const FAILURE_DEDUP_WINDOW: Duration = Duration::from_secs(600);
const FAILURE_DEDUP_MAX_KEYS: usize = 64;
static PANIC_LOG_HOOK: OnceLock<()> = OnceLock::new();
static FAILURE_DEDUP: OnceLock<Mutex<FailureDedupCache>> = OnceLock::new();
static CODEX_APP_VERSION: OnceLock<RwLock<Option<String>>> = OnceLock::new();

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ErrorVersions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    codey: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    codex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    electron: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    chrome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    node: Option<String>,
}

impl ErrorVersions {
    fn current() -> Self {
        Self {
            codey: Some(env!("CARGO_PKG_VERSION").to_string()),
            codex: cached_codex_app_version(),
            ..Self::default()
        }
    }
}

fn cached_codex_app_version() -> Option<String> {
    CODEX_APP_VERSION
        .get_or_init(|| RwLock::new(None))
        .read()
        .ok()?
        .clone()
}

/// 读取启动阶段探测到的 Codex 版本，供发布管理上报使用。
pub fn cached_codex_version() -> Option<String> {
    cached_codex_app_version()
}

pub fn refresh_codex_app_version(
    app_dir: Option<&Path>,
    saved_app_path: Option<&str>,
) -> Option<String> {
    let version = resolve_codex_app_dir_with_saved(app_dir, saved_app_path)
        .as_deref()
        .and_then(codex_app_version);
    if let Ok(mut cached) = CODEX_APP_VERSION.get_or_init(|| RwLock::new(None)).write() {
        *cached = version.clone();
    }
    version
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ErrorRecord {
    timestamp: String,
    platform: String,
    #[serde(default)]
    versions: ErrorVersions,
    event: String,
    operation: String,
    error: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recoverable: Option<bool>,
    #[serde(default, skip_serializing_if = "is_empty_context")]
    context: Value,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum ErrorHelperInput {
    Record(Box<ErrorRecord>),
    Batch(Vec<ErrorRecord>),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FailureMetadata {
    pub stage: Option<String>,
    pub recoverable: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FailureDedupKey {
    event: String,
    operation: String,
    error: String,
}

#[derive(Debug)]
struct FailureDedupEntry {
    last_emitted: Instant,
    suppressed: u64,
}

#[derive(Debug, Default)]
struct FailureDedupCache {
    entries: HashMap<FailureDedupKey, FailureDedupEntry>,
}

#[derive(Debug, PartialEq, Eq)]
enum FailureDedupDecision {
    Emit { suppressed: u64 },
    Suppress,
}

impl FailureDedupCache {
    // A watchdog on a stuck renderer otherwise appends the identical record
    // every cycle for the whole session. Repeats inside the window are counted
    // and folded into the next emitted record as `suppressedRepeats`.
    fn decide(&mut self, key: FailureDedupKey, now: Instant) -> FailureDedupDecision {
        if let Some(entry) = self.entries.get_mut(&key) {
            if now.duration_since(entry.last_emitted) < FAILURE_DEDUP_WINDOW {
                entry.suppressed = entry.suppressed.saturating_add(1);
                return FailureDedupDecision::Suppress;
            }
            let suppressed = entry.suppressed;
            entry.last_emitted = now;
            entry.suppressed = 0;
            return FailureDedupDecision::Emit { suppressed };
        }
        if self.entries.len() >= FAILURE_DEDUP_MAX_KEYS {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_emitted)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                self.entries.remove(&oldest);
            }
        }
        self.entries.insert(
            key,
            FailureDedupEntry {
                last_emitted: now,
                suppressed: 0,
            },
        );
        FailureDedupDecision::Emit { suppressed: 0 }
    }
}

fn failure_dedup_decide(key: FailureDedupKey) -> FailureDedupDecision {
    FAILURE_DEDUP
        .get_or_init(|| Mutex::new(FailureDedupCache::default()))
        .lock()
        .map(|mut cache| cache.decide(key, Instant::now()))
        // Logging must never be lost just because the dedup lock is poisoned.
        .unwrap_or(FailureDedupDecision::Emit { suppressed: 0 })
}

fn beijing_offset() -> FixedOffset {
    FixedOffset::east_opt(BEIJING_OFFSET_SECONDS).expect("valid Beijing UTC offset")
}

fn beijing_now() -> DateTime<FixedOffset> {
    Utc::now().with_timezone(&beijing_offset())
}

fn format_beijing_timestamp(timestamp: DateTime<FixedOffset>) -> String {
    timestamp.to_rfc3339_opts(SecondsFormat::Secs, false)
}

fn normalize_beijing_timestamp(timestamp: &str) -> String {
    DateTime::parse_from_rfc3339(timestamp)
        .map(|timestamp| format_beijing_timestamp(timestamp.with_timezone(&beijing_offset())))
        .unwrap_or_else(|_| format_beijing_timestamp(beijing_now()))
}

fn is_empty_context(context: &Value) -> bool {
    match context {
        Value::Null => true,
        Value::Object(values) => values.is_empty(),
        Value::Array(values) => values.is_empty(),
        _ => false,
    }
}

fn take_context_version(context: &mut Value, key: &str) -> Option<String> {
    let values = context.as_object_mut()?;
    let version = values
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|version| !version.is_empty())?
        .to_string();
    values.remove(key);
    Some(version)
}

fn normalize_record(record: &mut ErrorRecord) {
    record.timestamp = normalize_beijing_timestamp(&record.timestamp);
    if record.platform.trim().is_empty() {
        record.platform = std::env::consts::OS.to_string();
    }
    record.versions.codey = Some(env!("CARGO_PKG_VERSION").to_string());
    record.versions.codex = record
        .versions
        .codex
        .take()
        .or_else(|| take_context_version(&mut record.context, "codexVersion"))
        .or_else(cached_codex_app_version);
    record.versions.electron = record
        .versions
        .electron
        .take()
        .or_else(|| take_context_version(&mut record.context, "electronVersion"));
    record.versions.chrome = record
        .versions
        .chrome
        .take()
        .or_else(|| take_context_version(&mut record.context, "chromeVersion"));
    record.versions.node = record
        .versions
        .node
        .take()
        .or_else(|| take_context_version(&mut record.context, "nodeVersion"));
    sanitize_record_fields(record);
    sanitize_context(&mut record.context);
}

fn sanitize_record_fields(record: &mut ErrorRecord) {
    sanitize_log_text(&mut record.platform, 256);
    sanitize_log_text(&mut record.event, MAX_LOG_FIELD_BYTES);
    sanitize_log_text(&mut record.operation, MAX_LOG_FIELD_BYTES);
    sanitize_log_text(&mut record.error, MAX_LOG_ERROR_BYTES);
    if let Some(stage) = &mut record.stage {
        sanitize_log_text(stage, MAX_LOG_FIELD_BYTES);
    }
    for version in [
        &mut record.versions.codey,
        &mut record.versions.codex,
        &mut record.versions.electron,
        &mut record.versions.chrome,
        &mut record.versions.node,
    ]
    .into_iter()
    .flatten()
    {
        sanitize_log_text(version, 256);
    }
}

fn sanitize_context(context: &mut Value) {
    sanitize_json_value(context, 0);
    let serialized_bytes = serde_json::to_vec(context)
        .map(|bytes| bytes.len())
        .unwrap_or(usize::MAX);
    if serialized_bytes > MAX_LOG_CONTEXT_BYTES {
        *context = serde_json::json!({
            "contextTruncated": true,
            "originalBytes": serialized_bytes,
        });
    }
}

fn sanitize_json_value(value: &mut Value, depth: usize) {
    if depth >= MAX_LOG_CONTEXT_DEPTH {
        *value = Value::String(TRUNCATED_VALUE.to_string());
        return;
    }
    match value {
        Value::Object(values) => {
            if values.len() > MAX_LOG_COLLECTION_ITEMS {
                let original_len = values.len();
                let retained = std::mem::take(values)
                    .into_iter()
                    .take(MAX_LOG_COLLECTION_ITEMS)
                    .collect();
                *values = retained;
                values.insert(
                    "__codeyTruncatedItems".to_string(),
                    Value::from(original_len - MAX_LOG_COLLECTION_ITEMS),
                );
            }
            for (key, value) in values.iter_mut() {
                if is_sensitive_key(key) {
                    *value = Value::String(REDACTED_VALUE.to_string());
                } else {
                    sanitize_json_value(value, depth + 1);
                }
            }
        }
        Value::Array(values) => {
            if values.len() > MAX_LOG_COLLECTION_ITEMS {
                values.truncate(MAX_LOG_COLLECTION_ITEMS);
                values.push(serde_json::json!({ "__codeyTruncatedItems": true }));
            }
            for value in values {
                sanitize_json_value(value, depth + 1);
            }
        }
        Value::String(value) => sanitize_log_text(value, MAX_LOG_FIELD_BYTES),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn normalized_key(key: &str) -> std::borrow::Cow<'_, str> {
    if key
        .bytes()
        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    {
        return key.into();
    }
    key.bytes()
        .filter(u8::is_ascii_alphanumeric)
        .map(|byte| byte.to_ascii_lowercase() as char)
        .collect::<String>()
        .into()
}

fn is_sensitive_key(key: &str) -> bool {
    let normalized = normalized_key(key);
    matches!(
        normalized.as_ref(),
        "key" | "passwd" | "credentials" | "webhook"
    ) || normalized.contains("authorization")
        || normalized.ends_with("apikey")
        || normalized.ends_with("token")
        || normalized.ends_with("secret")
        || normalized.ends_with("password")
        || normalized.ends_with("cookie")
        || normalized.ends_with("credential")
        || normalized.ends_with("webhookurl")
}

fn sanitize_log_text(value: &mut String, max_bytes: usize) {
    if let Some(redacted) = redact_labeled_secrets(value) {
        *value = redacted;
    }
    if let Some(redacted) = redact_embedded_urls(value) {
        *value = redacted;
    }
    truncate_utf8(value, max_bytes);
}

fn redact_labeled_secrets(input: &str) -> Option<String> {
    let mut output = String::new();
    let mut cursor = 0;
    // Proxy-Authorization、X-Api-Key 与 Set-Cookie 也包含以下字段名。
    for (start, _) in input.match_indices(['a', 'A', 'c', 'C', 'b', 'B']) {
        if start < cursor {
            continue;
        }
        let rest = &input[start..];
        let Some(label) = ["authorization", "api-key", "cookie", "bearer", "basic"]
            .into_iter()
            .find(|label| {
                rest.as_bytes()
                    .get(..label.len())
                    .is_some_and(|word| word.eq_ignore_ascii_case(label.as_bytes()))
            })
        else {
            continue;
        };
        let suffix = &rest[label.len()..];
        let value = suffix.trim_start_matches([' ', '\t']);
        let (value, end) = if matches!(label, "bearer" | "basic") {
            if suffix.len() == value.len() || value.starts_with(REDACTED_VALUE) {
                continue;
            }
            let end = value.find(|c: char| {
                c.is_whitespace()
                    || matches!(c, ',' | ';' | '"' | '\'' | '<' | '>' | ')' | ']' | '}')
            });
            (value, end)
        } else {
            let Some(value) = value.strip_prefix(':') else {
                continue;
            };
            (value, value.find(['\n', '\r']))
        };
        let begin = input.len() - value.len();
        output.push_str(&input[cursor..begin]);
        output.push_str(REDACTED_VALUE);
        cursor = begin + end.unwrap_or(value.len());
    }
    if cursor == 0 {
        return None;
    }
    output.push_str(&input[cursor..]);
    Some(output)
}

fn redact_embedded_urls(input: &str) -> Option<String> {
    let mut output = String::new();
    let mut cursor = 0;
    // 统一查找协议分隔符，避免一种协议缺席时反复搜索整段余文。
    for (colon, _) in input.match_indices("://") {
        if colon < cursor {
            continue;
        }
        let Some(start) = ["https", "http"].into_iter().find_map(|scheme| {
            let start = colon.checked_sub(scheme.len())?;
            input.as_bytes()[start..colon]
                .eq_ignore_ascii_case(scheme.as_bytes())
                .then_some(start)
        }) else {
            continue;
        };
        let rest = &input[start..];
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '`'))
            .unwrap_or(rest.len());
        let candidate = rest[..end].trim_end_matches([',', ';', '.', ')', ']', '}']);
        if cursor == 0 {
            output.reserve(input.len());
        }
        output.push_str(&input[cursor..start]);
        output.push_str(sanitize_url(candidate).as_deref().unwrap_or(candidate));
        cursor = start + candidate.len();
    }
    if cursor == 0 {
        return None;
    }
    output.push_str(&input[cursor..]);
    Some(output)
}

fn sanitize_url(value: &str) -> Option<String> {
    // 解析失败时无法排除凭据，不能把损坏的原始地址写入日志。
    let Ok(mut url) = reqwest::Url::parse(value) else {
        return Some(REDACTED_VALUE.into());
    };
    let mut changed = false;
    if !url.username().is_empty() || url.password().is_some() {
        let _ = url.set_password(None);
        let _ = url.set_username("");
        changed = true;
    }
    if url.query().is_some() {
        // 沿用 URL 解析器的百分号解码，避免把每个键值对另存为 String。
        let mut clean = url.clone();
        let mut redact = false;
        clean
            .query_pairs_mut()
            .clear()
            .extend_pairs(url.query_pairs().map(|(key, value)| {
                if is_sensitive_query_key(&key) || value.contains("://") {
                    redact = true;
                    (key, std::borrow::Cow::Borrowed("REDACTED"))
                } else {
                    (key, value)
                }
            }));
        if redact {
            url = clean;
            changed = true;
        }
    }
    if url.fragment().is_some() {
        url.set_fragment(Some("REDACTED"));
        changed = true;
    }
    let path = url.path();
    if path.contains("://") {
        url.set_path("/REDACTED");
        changed = true;
    } else if path.len() > 4 && path.as_bytes()[..4].eq_ignore_ascii_case(b"/bot") {
        url.set_path("/botREDACTED");
        changed = true;
    } else if path.len() >= "/hook/".len() {
        let mut end = 0;
        for segment in path.split_inclusive('/') {
            end += segment.len();
            if segment.eq_ignore_ascii_case("hook/") || segment.eq_ignore_ascii_case("webhook/") {
                url.set_path(&format!("{}REDACTED", &path[..end]));
                changed = true;
                break;
            }
        }
    }
    changed.then(|| url.into())
}

fn is_sensitive_query_key(key: &str) -> bool {
    let normalized = normalized_key(key);
    matches!(
        normalized.as_ref(),
        "key" | "passwd" | "auth" | "sig" | "code"
    ) || [
        "token",
        "apikey",
        "secret",
        "password",
        "authorization",
        "signature",
        "credential",
    ]
    .iter()
    .any(|suffix| normalized.ends_with(suffix))
}

fn truncate_utf8(value: &mut String, max_bytes: usize) {
    if value.len() <= max_bytes {
        return;
    }
    const SUFFIX: &str = "…[truncated]";
    let mut end = max_bytes.saturating_sub(SUFFIX.len()).min(value.len());
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    value.truncate(end);
    value.push_str(SUFFIX);
}

fn log_metadata(path: &Path) -> std::io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !crate::fs_util::is_symlink_or_reparse_point(&meta) => {
            Ok(Some(meta))
        }
        Ok(_) => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("错误日志路径不是普通文件，{}", path.display()),
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn clear_if_stale(path: &Path, today: NaiveDate) -> std::io::Result<()> {
    if log_metadata(path)?.is_none() {
        return Ok(());
    }
    with_log_file_lock(path, || {
        if let Some(meta) = log_metadata(path)?
            && log_date(&meta)? != today
        {
            OpenOptions::new().write(true).truncate(true).open(path)?;
        }
        Ok(())
    })
}

fn append_log(path: &Path, today: NaiveDate, line: &str) -> std::io::Result<()> {
    with_log_file_lock(path, || {
        let metadata = log_metadata(path)?;
        let truncate = match metadata.as_ref() {
            Some(meta) => {
                log_date(meta)? != today
                    || meta.len().saturating_add(line.len() as u64 + 1) > MAX_LOG_FILE_BYTES
            }
            None => false,
        };
        let mut options = OpenOptions::new();
        options
            .create(true)
            .read(true)
            .write(true)
            .truncate(truncate);
        #[cfg(unix)]
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        let mut file = options.open(path)?;
        #[cfg(unix)]
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        if !truncate && metadata.is_some() {
            repair_incomplete_tail(&mut file)?;
        }
        file.write_all(line.as_bytes())?;
        file.write_all(b"\n")?;
        file.flush()
    })
}

fn with_log_file_lock<T>(
    log_path: &Path,
    action: impl FnOnce() -> std::io::Result<T>,
) -> std::io::Result<T> {
    if let Some(parent) = log_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let lock_path = log_path.with_extension("lock");
    let mut options = OpenOptions::new();
    options.create(true).read(true).write(true);
    #[cfg(unix)]
    options.mode(0o600);
    log_metadata(&lock_path)?;
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW);
    let lock_file = options.open(lock_path)?;
    lock_file.lock()?;
    let result = action();
    let unlock_result = lock_file.unlock();
    match (result, unlock_result) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), _) => Err(error),
        (Ok(_), Err(error)) => Err(error),
    }
}

/// 返回时游标位于最后一条完整记录之后。正常日志只读取末尾的换行。
fn repair_incomplete_tail(file: &mut fs::File) -> std::io::Result<()> {
    use std::io::{Seek, SeekFrom};
    const TAIL_PROBE_BYTES: u64 = 64 * 1024;
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(());
    }
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0];
    file.read_exact(&mut last)?;
    if last[0] == b'\n' {
        return Ok(());
    }
    let mut probe = TAIL_PROBE_BYTES;
    let (line_start, tail) = loop {
        let start = len.saturating_sub(probe);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::with_capacity(usize::try_from(len - start).unwrap_or_default());
        file.read_to_end(&mut bytes)?;
        if let Some(index) = bytes.iter().rposition(|byte| *byte == b'\n') {
            let line_start = start.saturating_add(index as u64).saturating_add(1);
            break (line_start, bytes.split_off(index.saturating_add(1)));
        }
        if start == 0 {
            break (0, bytes);
        }
        probe = probe.saturating_mul(2);
    };
    if serde_json::from_slice::<Value>(&tail).is_ok() {
        file.seek(SeekFrom::End(0))?;
        file.write_all(b"\n")?;
    } else {
        file.set_len(line_start)?;
        file.seek(SeekFrom::Start(line_start))?;
    }
    Ok(())
}

pub fn initialize() {
    let path = error_log_path();
    let today = beijing_now().date_naive();
    if let Err(error) = clear_if_stale(&path, today) {
        eprintln!("清理过期 Codey 错误日志失败：{error}");
    }
}

pub fn record_failure(
    event: impl Into<String>,
    operation: impl Into<String>,
    error: impl Into<String>,
    context: impl Serialize,
) {
    record_failure_with_metadata(event, operation, error, FailureMetadata::default(), context);
}

pub fn record_failure_with_metadata(
    event: impl Into<String>,
    operation: impl Into<String>,
    error: impl Into<String>,
    metadata: FailureMetadata,
    context: impl Serialize,
) {
    let now = beijing_now();
    let mut record = ErrorRecord {
        timestamp: format_beijing_timestamp(now),
        platform: std::env::consts::OS.to_string(),
        versions: ErrorVersions::current(),
        event: event.into(),
        operation: operation.into(),
        error: error.into(),
        stage: metadata.stage,
        recoverable: metadata.recoverable,
        context: serde_json::to_value(context).unwrap_or_else(
            |error| serde_json::json!({"contextSerializationError": error.to_string()}),
        ),
    };
    sanitize_record_fields(&mut record);
    let FailureDedupDecision::Emit { suppressed } = failure_dedup_decide(FailureDedupKey {
        event: record.event.clone(),
        operation: record.operation.clone(),
        error: record.error.clone(),
    }) else {
        return;
    };
    if suppressed > 0
        && let Some(context) = record.context.as_object_mut()
    {
        context.insert("suppressedRepeats".into(), Value::from(suppressed));
    }
    sanitize_context(&mut record.context);
    if let Err(error) = append_records(&[record], now.date_naive()) {
        eprintln!("写入 Codey 错误日志失败：{error:#}");
    }
}

pub fn record_process_failure(
    event: impl Into<String>,
    operation: impl Into<String>,
    error: impl Into<String>,
    stage: impl Into<String>,
) {
    record_process_failure_with_recoverability(event, operation, error, stage, false);
}

pub fn record_process_failure_with_recoverability(
    event: impl Into<String>,
    operation: impl Into<String>,
    error: impl Into<String>,
    stage: impl Into<String>,
    recoverable: bool,
) {
    record_failure_with_metadata(
        event,
        operation,
        error,
        FailureMetadata {
            stage: Some(stage.into()),
            recoverable: Some(recoverable),
        },
        serde_json::json!({}),
    );
}

pub fn install_panic_hook(component: &'static str, stage: &'static str) {
    PANIC_LOG_HOOK.get_or_init(|| {
        let previous_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic_info| {
            let message = panic_info
                .payload()
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| {
                    panic_info
                        .payload()
                        .downcast_ref::<String>()
                        .map(String::as_str)
                })
                .unwrap_or("unknown panic");
            let location = panic_info
                .location()
                .map(|location| {
                    format!(
                        "{}:{}:{}",
                        location.file(),
                        location.line(),
                        location.column()
                    )
                })
                .unwrap_or_else(|| "unknown".to_string());
            record_failure_with_metadata(
                "process_panicked",
                "uncaught_panic",
                message,
                FailureMetadata {
                    stage: Some(stage.to_string()),
                    recoverable: Some(false),
                },
                serde_json::json!({
                    "component": component,
                    "location": location,
                }),
            );
            previous_hook(panic_info);
        }));
    });
}

pub async fn record_failure_async<C>(
    event: impl Into<String>,
    operation: impl Into<String>,
    error: impl Into<String>,
    context: C,
) where
    C: Serialize + Send + 'static,
{
    record_failure_with_metadata_async(
        event,
        operation,
        error,
        FailureMetadata::default(),
        context,
    )
    .await;
}

pub async fn record_failure_with_metadata_async<C>(
    event: impl Into<String>,
    operation: impl Into<String>,
    error: impl Into<String>,
    metadata: FailureMetadata,
    context: C,
) where
    C: Serialize + Send + 'static,
{
    let event = event.into();
    let operation = operation.into();
    let error = error.into();
    if let Err(join_error) = tokio::task::spawn_blocking(move || {
        record_failure_with_metadata(event, operation, error, metadata, context);
    })
    .await
    {
        eprintln!("Codey 错误日志写入任务异常退出：{join_error}");
    }
}

pub fn run_helper_if_requested() -> anyhow::Result<bool> {
    if std::env::args_os()
        .nth(1)
        .is_none_or(|argument| argument != ERROR_LOG_HELPER_ARGUMENT)
    {
        return Ok(false);
    }

    let mut input = String::new();
    std::io::stdin()
        .take(MAX_HELPER_INPUT_BYTES.saturating_add(1))
        .read_to_string(&mut input)
        .context("读取 Codey 错误日志 helper 输入失败")?;
    anyhow::ensure!(
        u64::try_from(input.len()).unwrap_or(u64::MAX) <= MAX_HELPER_INPUT_BYTES,
        "Codey 错误日志 helper 输入过大"
    );
    let records = parse_helper_records(&input)?;
    append_records(&records, beijing_now().date_naive())
        .context("Codey 错误日志 helper 写入失败")?;
    Ok(true)
}

fn parse_helper_records(input: &str) -> anyhow::Result<Vec<ErrorRecord>> {
    let input: ErrorHelperInput =
        serde_json::from_str(input).context("解析 Codey 错误日志 helper 输入失败")?;
    let mut records = match input {
        ErrorHelperInput::Record(record) => vec![*record],
        ErrorHelperInput::Batch(records) => records,
    };
    anyhow::ensure!(!records.is_empty(), "Codey 错误日志 helper 批次为空");
    anyhow::ensure!(
        records.len() <= MAX_HELPER_RECORDS,
        "Codey 错误日志 helper 批次过大"
    );
    for (index, record) in records.iter_mut().enumerate() {
        anyhow::ensure!(
            !record.event.trim().is_empty()
                && !record.operation.trim().is_empty()
                && !record.error.trim().is_empty(),
            "Codey 错误日志 helper 第 {} 条记录缺少失败信息",
            index + 1
        );
        normalize_record(record);
    }
    Ok(records)
}

fn append_records(records: &[ErrorRecord], today: NaiveDate) -> anyhow::Result<()> {
    let lines = records
        .iter()
        .map(serde_json::to_string)
        .collect::<Result<Vec<_>, _>>()
        .context("序列化 Codey 错误日志失败")?
        .join("\n");
    let path = error_log_path();
    append_log(&path, today, &lines)
        .with_context(|| format!("追加错误日志失败，{}", path.display()))
}

pub fn error_log_path() -> PathBuf {
    codey_runtime_core::paths::default_app_state_dir().join(ERROR_LOG_FILE)
}

pub(crate) fn clear_error_log_at(path: &Path) -> std::io::Result<u64> {
    if log_metadata(path)?.is_none() {
        return Ok(0);
    }
    with_log_file_lock(path, || {
        let Some(metadata) = log_metadata(path)? else {
            return Ok(0);
        };
        let prev_len = metadata.len();
        if prev_len == 0 {
            return Ok(0);
        }
        OpenOptions::new().write(true).truncate(true).open(path)?;
        Ok(prev_len)
    })
}

fn log_date(metadata: &fs::Metadata) -> std::io::Result<NaiveDate> {
    Ok(DateTime::<Utc>::from(metadata.modified()?)
        .with_timezone(&beijing_offset())
        .date_naive())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "测量含大量同协议网址的错误日志脱敏"]
    fn repeated_url_latency() {
        let text = "https://example.test/x?token=hidden ".repeat(4000);
        let mut samples = Vec::new();
        for _ in 0..6 {
            let start = Instant::now();
            let clean = redact_embedded_urls(&text).unwrap();
            samples.push(start.elapsed());
            assert!(!clean.contains("hidden"));
            assert_eq!(clean.matches("REDACTED").count(), 4000);
        }
        samples[1..].sort();
        println!("redact_urls count=4000 median={:?}", samples[3]);
    }

    #[test]
    fn recursive_log_sanitization_removes_credentials_and_url_secrets() {
        let mut context = serde_json::json!({
            "authorization": "Bearer authorization-secret",
            "nested": {
                "apiKey": "api-key-secret",
                "tokenCount": 42,
                "url": "https://user:password@example.com/open-apis/bot/v2/hook/hook-secret?token=query-secret&mode=safe#fragment-secret",
                "message": "request failed with Bearer bearer-secret",
                "webhookUrl": "https://example.com/hook/field-secret"
            }
        });

        sanitize_context(&mut context);
        let serialized = serde_json::to_string(&context).unwrap();

        for secret in [
            "authorization-secret",
            "api-key-secret",
            "user",
            "password",
            "hook-secret",
            "query-secret",
            "fragment-secret",
            "bearer-secret",
            "field-secret",
        ] {
            assert!(!serialized.contains(secret), "secret leaked: {secret}");
        }
        assert_eq!(context["nested"]["tokenCount"], 42);
        assert!(serialized.contains("mode=safe"));
        assert!(serialized.contains("REDACTED"));
    }

    #[test]
    fn log_text_sanitization_handles_headers_and_embedded_urls() {
        let mut message = "Authorization: Bearer header-secret\nrequest https://name:pass@example.com/v1?api_key=url-secret&debug=1 failed"
            .to_string();

        sanitize_log_text(&mut message, MAX_LOG_ERROR_BYTES);

        assert!(!message.contains("header-secret"));
        assert!(!message.contains("name:pass"));
        assert!(!message.contains("url-secret"));
        assert!(message.contains("debug=1"));
    }

    #[test]
    fn credentials_are_removed_even_with_spacing_or_invalid_urls() {
        let mut line = concat!(
            "区分大小写 bEaReR   first-secret, Basic\tsecond-secret\r\n",
            "X-API-Key : third-secret\nProxy-Authorization:\tfourth-secret\n",
            "HTTP://u:pass@[broken?token=fifth-secret https://example.test/a?access_token=sixth-secret&mode=debug. ",
            "https://example.test/b?next=https%3A%2F%2Fexample.test%2F%3Fkey%3Dseventh-secret",
        ).to_string();
        sanitize_log_text(&mut line, MAX_LOG_ERROR_BYTES);
        assert!(!line.contains("secret") && !line.contains("pass"), "{line}");
        assert!(line.contains("mode=debug.") && line.contains("区分大小写"));
        let once = line.clone();
        sanitize_log_text(&mut line, MAX_LOG_ERROR_BYTES);
        assert_eq!(line, once);
    }

    #[test]
    fn temporary_signed_urls_and_nested_redirects_are_safe_for_diagnostics() {
        let mut line = concat!(
            "download https://bucket.test/x?X-Amz-Signature=private-a&X-Amz-Credential=private-b&mode=debug ",
            "callback https://gateway.test/redirect/https://user:private-c@service.test/ ",
            "read https://a.test/x?access%5ftoken=private-d&client_secret=private-e&plain=ok ",
            "post https://a.test/Botprivate-f/hook/private-g https://example.test/WeBHook/private-h"
        ).to_owned();
        sanitize_log_text(&mut line, MAX_LOG_ERROR_BYTES);
        assert!(!line.contains("private-"), "{line}");
        assert!(line.contains("mode=debug") && line.contains("plain=ok"));
    }

    #[cfg(unix)]
    #[test]
    fn log_append_and_rotation_leave_link_targets_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let outside = temp.path().join("unrelated");
        let path = temp.path().join(ERROR_LOG_FILE);
        fs::write(&outside, "kept").unwrap();
        std::os::unix::fs::symlink(&outside, &path).unwrap();
        let today = beijing_now().date_naive();

        assert!(append_log(&path, today, "{}").is_err());
        assert!(clear_if_stale(&path, today.succ_opt().unwrap()).is_err());
        assert_eq!(fs::read_to_string(outside).unwrap(), "kept");
    }

    #[test]
    fn log_fields_and_context_have_bounded_sizes() {
        let mut field = "界".repeat(MAX_LOG_FIELD_BYTES);
        sanitize_log_text(&mut field, MAX_LOG_FIELD_BYTES);
        assert!(field.len() <= MAX_LOG_FIELD_BYTES);
        assert!(field.ends_with("[truncated]"));

        let mut context = serde_json::json!({
            "items": (0..32)
                .map(|_| "x".repeat(MAX_LOG_FIELD_BYTES))
                .collect::<Vec<_>>()
        });
        sanitize_context(&mut context);
        assert_eq!(context["contextTruncated"], true);
        assert!(serde_json::to_vec(&context).unwrap().len() < MAX_LOG_CONTEXT_BYTES);
    }

    #[test]
    fn repeated_failures_are_suppressed_within_the_dedup_window() {
        let mut cache = FailureDedupCache::default();
        let key = || FailureDedupKey {
            event: "injection_health_check_failed".to_string(),
            operation: "check_cdp_bridge_health".to_string(),
            error: "timed out waiting for CDP command".to_string(),
        };
        let start = Instant::now();

        assert_eq!(
            cache.decide(key(), start),
            FailureDedupDecision::Emit { suppressed: 0 }
        );
        for step in 1..=3_u64 {
            assert_eq!(
                cache.decide(key(), start + Duration::from_secs(35 * step)),
                FailureDedupDecision::Suppress
            );
        }
        assert_eq!(
            cache.decide(key(), start + FAILURE_DEDUP_WINDOW + Duration::from_secs(1)),
            FailureDedupDecision::Emit { suppressed: 3 }
        );
        // The counter resets after an emit, so the cadence stays one record
        // per window no matter how long the renderer stays stuck.
        assert_eq!(
            cache.decide(key(), start + FAILURE_DEDUP_WINDOW + Duration::from_secs(2)),
            FailureDedupDecision::Suppress
        );
    }

    #[test]
    fn dedup_cache_evicts_the_oldest_key_when_full() {
        let mut cache = FailureDedupCache::default();
        let start = Instant::now();
        for index in 0..FAILURE_DEDUP_MAX_KEYS {
            let key = FailureDedupKey {
                event: format!("event-{index}"),
                operation: "op".to_string(),
                error: "err".to_string(),
            };
            assert_eq!(
                cache.decide(key, start + Duration::from_secs(index as u64)),
                FailureDedupDecision::Emit { suppressed: 0 }
            );
        }

        let extra = FailureDedupKey {
            event: "extra".to_string(),
            operation: "op".to_string(),
            error: "err".to_string(),
        };
        assert_eq!(
            cache.decide(extra, start + Duration::from_secs(999)),
            FailureDedupDecision::Emit { suppressed: 0 }
        );
        assert_eq!(cache.entries.len(), FAILURE_DEDUP_MAX_KEYS);
        let evicted = FailureDedupKey {
            event: "event-0".to_string(),
            operation: "op".to_string(),
            error: "err".to_string(),
        };
        assert!(!cache.entries.contains_key(&evicted));
    }

    #[test]
    fn path_uses_codey_state_directory() {
        assert_eq!(
            error_log_path(),
            codey_runtime_core::paths::default_app_state_dir().join("codey-errors.log")
        );
        // 单元测试进程已被隔离到临时状态目录，不会写入用户的真实日志。
        assert!(
            !error_log_path().starts_with(
                crate::directories::BaseDirs::new()
                    .unwrap()
                    .home_dir()
                    .join(".codex-session-delete")
            )
        );
    }

    #[test]
    fn current_versions_include_detected_codex_version() {
        let temp = tempfile::tempdir().unwrap();
        let app_dir = temp.path().join("Codex.app");
        let contents = app_dir.join("Contents");
        std::fs::create_dir_all(&contents).unwrap();
        std::fs::write(
            contents.join("Info.plist"),
            "<key>CFBundleShortVersionString</key><string>26.826.1724</string>",
        )
        .unwrap();

        assert_eq!(
            refresh_codex_app_version(Some(&app_dir), None).as_deref(),
            Some("26.826.1724")
        );
        assert_eq!(
            ErrorVersions::current().codex.as_deref(),
            Some("26.826.1724")
        );
    }

    #[test]
    fn record_contains_minimal_diagnostic_fields() {
        let now = beijing_now();
        let record = ErrorRecord {
            timestamp: format_beijing_timestamp(now),
            platform: "windows".to_string(),
            versions: ErrorVersions {
                codey: Some("0.7.3".to_string()),
                electron: Some("151.0.0".to_string()),
                ..ErrorVersions::default()
            },
            event: "injection_failed".to_string(),
            operation: "inject_cdp_bridge".to_string(),
            error: "renderer unavailable".to_string(),
            stage: Some("startup.renderer_injection".to_string()),
            recoverable: Some(false),
            context: serde_json::json!({"debugPort": 9229}),
        };

        let value = serde_json::to_value(record).unwrap();
        assert_eq!(value["event"], "injection_failed");
        assert_eq!(value["operation"], "inject_cdp_bridge");
        assert_eq!(value["error"], "renderer unavailable");
        assert_eq!(value["platform"], "windows");
        assert_eq!(value["versions"]["codey"], "0.7.3");
        assert_eq!(value["versions"]["electron"], "151.0.0");
        assert_eq!(value["stage"], "startup.renderer_injection");
        assert_eq!(value["recoverable"], false);
        assert_eq!(value["context"]["debugPort"], 9229);
        assert_eq!(value["timestamp"].as_str().unwrap().len(), 25);
        assert!(value.get("timestampMs").is_none());
        assert!(value.get("pid").is_none());
        assert!(value.get("durationMs").is_none());
        assert!(value.get("attempts").is_none());
        assert!(value.get("timeoutMs").is_none());
    }

    #[test]
    fn helper_accepts_and_normalizes_a_failure_batch() {
        let records = parse_helper_records(
            &serde_json::json!([
                {
                    "timestamp": "2026-08-18T09:36:53Z",
                    "platform": "windows",
                    "event": "patch_failed",
                    "operation": "renderer_patch:model allowlist",
                    "error": "gate matched 0 times"
                },
                {
                    "timestamp": "2026-08-18T09:36:54Z",
                    "platform": "windows",
                    "event": "patch_failed",
                    "operation": "renderer_patch:model visibility",
                    "error": "gate matched 0 times"
                }
            ])
            .to_string(),
        )
        .unwrap();

        assert_eq!(records.len(), 2);
        assert_eq!(records[0].timestamp, "2026-08-18T17:36:53+08:00");
        assert_eq!(
            records[1].versions.codey.as_deref(),
            Some(env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn helper_rejects_empty_and_oversized_batches() {
        assert!(parse_helper_records("[]").is_err());
        let record = serde_json::json!({
            "timestamp": "2026-08-18T09:36:53Z",
            "platform": "windows",
            "event": "patch_failed",
            "operation": "renderer_patch:test",
            "error": "gate matched 0 times"
        });
        let oversized = Value::Array(vec![record; MAX_HELPER_RECORDS + 1]).to_string();
        assert!(parse_helper_records(&oversized).is_err());
    }

    #[test]
    fn legacy_helper_records_remain_compatible() {
        let mut record = serde_json::from_value::<ErrorRecord>(serde_json::json!({
            "timestamp": "2026-08-02T11:21:24.543+08:00",
            "timestampMs": 1_785_640_884_543_i64,
            "pid": 4255,
            "platform": "macos",
            "event": "patch_failed",
            "operation": "renderer_patch:model visibility",
            "error": "gate matched 0 times",
            "context": {"matchCount": 0}
        }))
        .unwrap();

        normalize_record(&mut record);
        assert_eq!(record.stage, None);
        assert_eq!(record.recoverable, None);
        assert_eq!(record.timestamp, "2026-08-02T11:21:24+08:00");
        assert_eq!(
            record.versions.codey.as_deref(),
            Some(env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(record.context["matchCount"], 0);
    }

    #[test]
    fn legacy_runtime_versions_move_out_of_context() {
        let mut record = serde_json::from_value::<ErrorRecord>(serde_json::json!({
            "timestamp": "2026-08-15T08:28:19.264Z",
            "platform": "windows",
            "event": "patch_failed",
            "operation": "renderer_patch:model visibility",
            "error": "gate matched 0 times",
            "context": {
                "matchCount": 0,
                "electronVersion": "151.0.0",
                "chromeVersion": "151.0.0",
                "nodeVersion": "24.14.0"
            }
        }))
        .unwrap();

        normalize_record(&mut record);

        assert_eq!(record.timestamp, "2026-08-15T16:28:19+08:00");
        assert_eq!(record.versions.electron.as_deref(), Some("151.0.0"));
        assert_eq!(record.versions.chrome.as_deref(), Some("151.0.0"));
        assert_eq!(record.versions.node.as_deref(), Some("24.14.0"));
        assert_eq!(record.context, serde_json::json!({"matchCount": 0}));
    }

    #[test]
    fn same_day_failures_are_appended() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(ERROR_LOG_FILE);
        let today = beijing_now().date_naive();

        append_log(&path, today, r#"{"error":"first"}"#).unwrap();
        append_log(&path, today, r#"{"error":"second"}"#).unwrap();

        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "{\"error\":\"first\"}\n{\"error\":\"second\"}\n"
        );
    }

    #[test]
    fn crossing_into_a_new_day_clears_old_failures() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(ERROR_LOG_FILE);
        let first_day = beijing_now().date_naive();
        let next_day = first_day.succ_opt().unwrap();

        append_log(&path, first_day, r#"{"error":"old"}"#).unwrap();
        append_log(&path, next_day, r#"{"error":"new"}"#).unwrap();

        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "{\"error\":\"new\"}\n"
        );
    }

    #[test]
    fn same_day_log_restarts_when_the_file_size_cap_is_reached() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(ERROR_LOG_FILE);
        std::fs::write(&path, vec![b'x'; MAX_LOG_FILE_BYTES as usize]).unwrap();
        let today = beijing_now().date_naive();

        append_log(&path, today, r#"{"error":"new"}"#).unwrap();

        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "{\"error\":\"new\"}\n"
        );
    }

    #[test]
    fn incomplete_tail_is_repaired_before_the_next_failure() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(ERROR_LOG_FILE);
        std::fs::write(&path, b"{\"error\":\"complete\"}\n{\"error\":").unwrap();
        let today = beijing_now().date_naive();

        append_log(&path, today, r#"{"error":"next"}"#).unwrap();

        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "{\"error\":\"complete\"}\n{\"error\":\"next\"}\n"
        );
    }

    #[test]
    fn concurrent_writers_keep_each_json_line_intact() {
        let temp = tempfile::tempdir().unwrap();
        let path = std::sync::Arc::new(temp.path().join(ERROR_LOG_FILE));
        let today = beijing_now().date_naive();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let threads = (0..8)
            .map(|thread_id| {
                let path = path.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    for entry_id in 0..20 {
                        append_log(
                            &path,
                            today,
                            &serde_json::json!({
                                "thread": thread_id,
                                "entry": entry_id,
                            })
                            .to_string(),
                        )
                        .unwrap();
                    }
                })
            })
            .collect::<Vec<_>>();
        for thread in threads {
            thread.join().unwrap();
        }

        let contents = std::fs::read_to_string(path.as_ref()).unwrap();
        let lines = contents.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), 160);
        for line in lines {
            serde_json::from_str::<Value>(line).unwrap();
        }
    }
}
